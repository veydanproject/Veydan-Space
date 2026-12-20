// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The history of the groups after a reconnect, through the whole runtime
//! on a local relay that writes down what it is asked:
//! a group held up to its server's cursor is asked from the cursor,
//! a group without a log all of its history; the live subscription goes
//! out before the history on the same socket; one run at a time, the asks
//! of a run under way folded into one run after it; a run no relay
//! answered leaves the cursor, and the next asks the same window.

use crate::MessengerRuntime;
use messenger_core::traits::{RelayState, SystemClock};
use messenger_core::{Clock, EventSource, MessengerConfig, PubKey, Transport};
use messenger_groups::GroupKind;
use messenger_ingress::filters;
use messenger_store::{cursors, events_raw};
use messenger_testkit::MemorySecretStore;
use nostr::key::Keys;
use nostr::prelude::ToBech32;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What a test waits for at most: far beyond what the thing takes (a run
/// no relay answers ends by the pool's timeouts, 24 to 25 s).
const WAIT: Duration = Duration::from_secs(90);
/// How old the cursor of the home set is made: a by-cursor `since` is
/// then told from the live subscription's (now less the margin).
const OLD: i64 = 86_400;

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !done().await {
        assert!(tokio::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A filter of group events (kind 9 with `#h`) the relay was asked, by a
/// REQ or a NEG-OPEN: the groups and the `since`.
type Asked = (Vec<String>, Option<i64>);

/// Writes down every filter of group events, in the order the connection
/// carried them (the relay reads one connection in order): those of a
/// history (`asked`), and those of the live subscription (`limit: 0`,
/// `live`, each with the count of the history's asked before it). Holds
/// the history's from further back than an hour while `hold` is on: a
/// history by an old cursor that no relay answers, the live subscription
/// untouched. Refuses the history's while `refuse` is on (a relay that is
/// connected and does not answer a catch-up), counting the requests
/// (`refused`), and holds the one past `hold_from` while `hold_refused`
/// is on.
#[derive(Debug, Clone, Default)]
struct Recorder {
    asked: Arc<Mutex<Vec<Asked>>>,
    live: Arc<Mutex<Vec<(usize, Asked)>>>,
    hold: Arc<AtomicBool>,
    refuse: Arc<AtomicBool>,
    refused: Arc<AtomicUsize>,
    hold_refused: Arc<AtomicBool>,
    hold_from: Arc<AtomicUsize>,
}

impl nostr_sdk::local_relay::QueryPolicy for Recorder {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut nostr::prelude::Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let json = serde_json::to_value(&*filter).unwrap_or_default();
        let of_groups = json["kinds"].as_array().is_some_and(|k| k.contains(&serde_json::json!(9))) && json.get("#h").is_some();
        let live = of_groups && json["limit"].as_u64() == Some(0);
        let since = json["since"].as_i64();
        let old = since.is_some_and(|s| s < SystemClock.now().secs() - 3_600);
        if of_groups {
            let mut groups: Vec<String> = json["#h"].as_array().into_iter().flatten().filter_map(|g| g.as_str().map(str::to_string)).collect();
            groups.sort();
            let mut asked = self.asked.lock().unwrap();
            if live {
                self.live.lock().unwrap().push((asked.len(), (groups, since)));
            } else {
                asked.push((groups, since));
            }
        }
        let history = of_groups && !live;
        let n = if history && self.refuse.load(SeqCst) { self.refused.fetch_add(1, SeqCst) + 1 } else { 0 };
        Box::pin(async move {
            while history && old && self.hold.load(SeqCst) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            while n > 0 && self.hold_refused.load(SeqCst) && n > self.hold_from.load(SeqCst) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            if n > 0 && self.refuse.load(SeqCst) {
                nostr_sdk::local_relay::QueryPolicyResult::Reject { prefix: nostr::prelude::MachineReadablePrefix::Error, message: "not now".into() }
            } else {
                nostr_sdk::local_relay::QueryPolicyResult::Accept
            }
        })
    }
}

impl Recorder {
    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }

    /// The live subscriptions asked, each with the count of the history's
    /// asked before it.
    fn live(&self) -> Vec<(usize, Asked)> {
        self.live.lock().unwrap().clone()
    }

    fn refused(&self) -> usize {
        self.refused.load(SeqCst)
    }

    fn clear(&self) {
        let mut asked = self.asked.lock().unwrap();
        asked.clear();
        self.live.lock().unwrap().clear();
    }
}

/// A device of a new account on the relay `url`, its session running, and
/// the box of its secrets (to start it again).
async fn device(url: &str, dir: &tempfile::TempDir, secrets: &Arc<MemorySecretStore>) -> (MessengerRuntime, PubKey) {
    device_on(&[url], dir, secrets).await
}

/// The same on the home relays `urls`.
async fn device_on(urls: &[&str], dir: &tempfile::TempDir, secrets: &Arc<MemorySecretStore>) -> (MessengerRuntime, PubKey) {
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), secrets.clone()).await.unwrap();
    for url in urls {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&Keys::generate().secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    reached(&rt).await;
    let me = rt.session_pubkey().await.unwrap();
    (rt, me)
}

async fn reached(rt: &MessengerRuntime) {
    let pool = rt.relays().pool().await;
    until("the local relay is reached", async || pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected)).await;
}

/// No run of the history under way and none wanted.
async fn idle(rt: &MessengerRuntime) {
    until("the history is idle", async || {
        let h = rt.group_driver.histories.lock().unwrap();
        !h.running && h.wanted.is_empty()
    })
    .await;
}

/// What each run of the history asked, in order, and how many ran at once
/// at most.
fn runs(rt: &MessengerRuntime) -> (Vec<super::HistoryPlan>, usize) {
    let h = rt.group_driver.histories.lock().unwrap();
    (h.runs.clone(), h.peak)
}

async fn cursor(rt: &MessengerRuntime) -> Option<i64> {
    cursors::get(rt.store(), filters::CURSOR_GROUPS, cursors::of_server(None)).await.unwrap()
}

/// The cursor of the home set made `OLD` seconds old; what it is.
async fn old_cursor(rt: &MessengerRuntime) -> i64 {
    let at = SystemClock.now().secs() - OLD;
    cursors::reset(rt.store(), filters::CURSOR_GROUPS).await.unwrap();
    cursors::advance(rt.store(), filters::CURSOR_GROUPS, cursors::of_server(None), at).await.unwrap();
    at
}

/// A group made here (it has a log) whose first history a relay answered,
/// and a group this device is getting into, its journal not come (no log).
async fn two_groups(rt: &MessengerRuntime, me: &PubKey) -> (String, String) {
    let made = rt.group_create(GroupKind::Private, "Made", "", true, None).await.unwrap().id;
    let waiting = format!("{:064x}", 0xfeed_u64);
    let outcome = rt.group_driver.groups.await_journal(me, &waiting, "", vec![], None, None).await.unwrap();
    rt.group_driver.apply(outcome).await.unwrap();
    rt.group_driver.resubscribe().await;
    until("both histories answered", async || {
        let covered = rt.group_driver.covered.lock().await;
        covered.contains(&made) && covered.contains(&waiting)
    })
    .await;
    idle(rt).await;
    (made, waiting)
}

/// After a reconnect (the beat's `resync`) and at the start of a session,
/// a group held up to the cursor is asked from the cursor less the margin
/// and a group without a log all of it, never the whole history of the
/// first: on the wire (what the relay was asked) and in the run. The live
/// subscription is asked before the history on the connection; the cursor
/// moves to the start of the run the relay answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_reconnect_a_group_with_a_log_is_asked_from_its_cursor_and_the_subscription_goes_first() {
    let rec = Recorder::default();
    let r = rec.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(r.clone())).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (dir, secrets) = (tempfile::tempdir().unwrap(), Arc::new(MemorySecretStore::unlocked()));
    let (rt, me) = device(&url, &dir, &secrets).await;
    let (made, waiting) = two_groups(&rt, &me).await;
    let first = rec.asked();
    assert!(first.iter().any(|(g, since)| g.contains(&made) && since.is_none()), "a group joined in the session gets all its history: {first:?}");

    let at = old_cursor(&rt).await;
    let since = super::group_since(at);
    let before = runs(&rt).0.len();
    rec.clear();
    let asked_at = SystemClock.now().secs();
    rt.group_driver.resync().await;
    until("the run of the reconnect is answered", async || cursor(&rt).await.is_some_and(|c| c >= asked_at)).await;
    let (all, peak) = runs(&rt);
    assert_eq!(all[before], vec![(None, None, vec![waiting.clone()]), (None, Some(since), vec![made.clone()])], "by the cursor, the group without a log all of it");
    assert_eq!(peak, 1);
    let wire = rec.asked();
    let mut both = vec![made.clone(), waiting.clone()];
    both.sort();
    let live_since = |from: i64| from - filters::GROUP_LIVE_MARGIN_SECS - filters::LATE_SECS - 60;
    let live = rec.live().into_iter().find(|(_, (g, s))| g == &both && s.is_some_and(|s| s >= live_since(asked_at))).expect("the live subscription").0;
    let by_cursor = wire.iter().position(|a| a == &(vec![made.clone()], Some(since))).expect("the history by the cursor");
    assert!(wire.contains(&(vec![waiting.clone()], None)), "the group without a log: everything: {wire:?}");
    assert!(live <= by_cursor, "the subscription before the history: {wire:?}");
    assert!(!wire.iter().any(|(g, s)| g.contains(&made) && s.is_none()), "never the whole history of the group with a log: {wire:?}");

    // The start of the next session: the same rule, the same order.
    idle(&rt).await;
    let at = old_cursor(&rt).await;
    let since = super::group_since(at);
    rt.shutdown().await;
    drop(rt);
    rec.clear();
    let started_at = SystemClock.now().secs();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), secrets.clone()).await.unwrap();
    reached(&rt).await;
    until("the run of the start is answered", async || cursor(&rt).await.is_some_and(|c| c >= started_at)).await;
    let (all, _) = runs(&rt);
    assert_eq!(all[0], vec![(None, None, vec![waiting.clone()]), (None, Some(since), vec![made.clone()])]);
    let wire = rec.asked();
    let live = rec.live().into_iter().find(|(_, (g, s))| g == &both && s.is_some_and(|s| s >= live_since(started_at))).expect("the live subscription").0;
    let by_cursor = wire.iter().position(|a| a == &(vec![made.clone()], Some(since))).expect("the history by the cursor");
    assert!(live <= by_cursor, "the subscription before the history at the start too: {wire:?}");
    assert!(!wire.iter().any(|(g, s)| g.contains(&made) && s.is_none()), "{wire:?}");
    rt.shutdown().await;
}

/// Ten reconnects and a new group while a run of the history hangs at a
/// relay that does not answer: never two runs at once; the run that hung
/// leaves the cursor where it was; the one run after it takes every ask
/// made meanwhile, the group with a log from the same window again and
/// the new group all of its history, and the relay is asked so once it
/// answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asks_during_a_run_fold_into_one_run_after_it_and_a_run_no_relay_answered_leaves_the_cursor() {
    let rec = Recorder::default();
    let r = rec.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(r.clone())).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (dir, secrets) = (tempfile::tempdir().unwrap(), Arc::new(MemorySecretStore::unlocked()));
    let (rt, me) = device(&url, &dir, &secrets).await;
    let (made, waiting) = two_groups(&rt, &me).await;
    let at = old_cursor(&rt).await;
    let since = super::group_since(at);
    let before = runs(&rt).0.len();

    rec.hold.store(true, SeqCst);
    rt.group_driver.resync().await;
    until("the run hangs at the relay", async || rec.asked().contains(&(vec![made.clone()], Some(since)))).await;
    for _ in 0..10 {
        rt.group_driver.resync().await;
    }
    let late = rt.group_create(GroupKind::Private, "Late", "", true, None).await.unwrap().id;
    until("the run after the one that hung", async || runs(&rt).0.len() >= before + 2).await;
    assert_eq!(cursor(&rt).await, Some(at), "nobody answered: the cursor stays");
    let (all, _) = runs(&rt);
    assert_eq!(all[before], vec![(None, None, vec![waiting.clone()]), (None, Some(since), vec![made.clone()])], "the run that hung");
    let mut fresh = vec![late.clone(), waiting.clone()];
    fresh.sort();
    assert_eq!(all[before + 1], vec![(None, None, fresh), (None, Some(since), vec![made.clone()])], "one run for all the asks, the same window");

    rec.hold.store(false, SeqCst);
    until("the run after is answered", async || cursor(&rt).await.is_some_and(|c| c > at)).await;
    until("the new group is asked all of its history", async || rec.asked().iter().any(|(g, s)| g.contains(&late) && s.is_none())).await;
    let by_cursor = rec.asked().iter().filter(|a| *a == &(vec![made.clone()], Some(since))).count();
    assert!(by_cursor >= 2, "the same window asked again");
    idle(&rt).await;
    assert_eq!(runs(&rt).1, 1, "never two runs at once");
    rt.shutdown().await;
}

/// The source of the group event `id` as this device keeps it, once kept.
async fn kept_as(rt: &MessengerRuntime, id: &str) -> Option<EventSource> {
    let held = events_raw::items_since_with_source(rt.store(), 9, 0).await.unwrap();
    held.into_iter().find(|(e, _, _)| e.as_hex() == id).map(|(_, _, source)| source.expect("a source"))
}

/// An event of `group` (kind 9, its `h`) of a key of its own, dated `ago`
/// seconds back: what the outbox of a sender delivers late under the time
/// of its first try.
fn group_event(group: &str, ago: u64) -> nostr::event::Event {
    use nostr::event::FinalizeEvent;
    let at = nostr::types::Timestamp::from_secs(nostr::types::Timestamp::now().as_secs() - ago);
    nostr_sdk::prelude::EventBuilder::new(nostr_sdk::prelude::Kind::from(9u16), "sealed")
        .tag(nostr_sdk::prelude::Tag::parse(["h", group]).unwrap())
        .custom_created_at(at)
        .finalize(&Keys::generate())
        .unwrap()
}

/// `ev` stored on the relay at `url`, by a client of its own.
async fn deliver(url: &str, ev: &nostr::event::Event) {
    let writer = nostr_sdk::prelude::Client::default();
    writer.add_relay(url).await.unwrap();
    writer.connect().and_wait(WAIT).await;
    let out = writer.send_event(ev).await.unwrap();
    assert!(!out.success.is_empty(), "the relay took it: {out:?}");
    writer.shutdown().await;
}

/// A group event its sender delivered late — dated half an hour back, past
/// the margin of the clocks of the live subscription — comes live while
/// the subscription is up: the subscription reaches `LATE_SECS` further
/// back. Through the whole runtime and a local relay; kept as it came live
/// (by the relay, not by a catch-up).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_event_delivered_late_comes_live() {
    let rec = Recorder::default();
    let r = rec.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(r.clone())).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (dir, secrets) = (tempfile::tempdir().unwrap(), Arc::new(MemorySecretStore::unlocked()));
    let (rt, me) = device(&url, &dir, &secrets).await;
    let (made, _) = two_groups(&rt, &me).await;

    let late = group_event(&made, 1_800);
    deliver(&url, &late).await;
    let id = late.id.to_hex();
    until("the late event came", async || kept_as(&rt, &id).await.is_some()).await;
    assert!(matches!(kept_as(&rt, &id).await, Some(EventSource::Relay { .. })), "live, not by a catch-up");
    rt.shutdown().await;
}

/// A group event its sender delivered late — dated two hours back — that
/// reached the relay while this device was between two sockets, its group
/// held up to the cursor and the cursor past that time, is brought by the
/// next run of the history: the window behind the cursor reaches
/// `LATE_SECS` further back. Through the whole runtime, a local relay and a
/// way to it that is shut.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_event_delivered_late_between_sockets_is_brought_by_the_next_history() {
    let rec = Recorder::default();
    let r = rec.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(r.clone())).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&url).await;
    let (dir, secrets) = (tempfile::tempdir().unwrap(), Arc::new(MemorySecretStore::unlocked()));
    let (rt, me) = device(&door.url, &dir, &secrets).await;
    let (made, _) = two_groups(&rt, &me).await;
    let at = cursor(&rt).await.expect("a cursor");
    assert!(rt.group_driver.covered.lock().await.contains(&made), "held up to the cursor");

    // Between two sockets.
    let pool = rt.relays().pool().await;
    door.set_open(false);
    door.cut();
    until("the link fell", async || pool.connected_in(&messenger_core::Scope::Own).await == 0).await;
    let late = group_event(&made, 7_200);
    assert!((late.created_at.as_secs() as i64) < at - filters::GROUP_LIVE_MARGIN_SECS, "past the margin behind the cursor");
    deliver(&url, &late).await;
    door.set_open(true);
    reached(&rt).await;
    rt.group_driver.resync().await;
    // Stored while no socket was up, and the live subscription asks for
    // nothing stored: only the history brings it. (Which copy is kept
    // first, the catch-up's or the relay's copy of the same answer, is not
    // fixed.)
    let id = late.id.to_hex();
    until("the next history brought it", async || kept_as(&rt, &id).await.is_some()).await;
    drop(pool);
    rt.shutdown().await;
}

/// A way to the relay `target` that reads what the relay sends: the
/// WebSocket messages of text, as JSON, in order (the frames of a server
/// are not masked). What the relay sends on a connection.
struct Tap {
    url: String,
    heard: Arc<Mutex<Vec<serde_json::Value>>>,
}

impl Tap {
    async fn to(target: &str) -> Tap {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let to = target.trim_start_matches("ws://").to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let heard: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        let into = heard.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let Ok(relay) = tokio::net::TcpStream::connect(&to).await else { continue };
                let (mut cr, mut cw) = client.into_split();
                let (mut rr, mut rw) = relay.into_split();
                tokio::spawn(async move { tokio::io::copy(&mut cr, &mut rw).await });
                let into = into.clone();
                tokio::spawn(async move {
                    let (mut buf, mut pending, mut upgraded) = (vec![0u8; 16 * 1024], Vec::new(), false);
                    while let Ok(n) = rr.read(&mut buf).await {
                        if n == 0 || cw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                        pending.extend_from_slice(&buf[..n]);
                        if !upgraded {
                            let Some(end) = pending.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                            pending.drain(..end + 4);
                            upgraded = true;
                        }
                        while let Some((text, used)) = ws_text(&pending) {
                            if let Some(text) = text {
                                into.lock().unwrap().push(serde_json::from_slice(&text).unwrap_or_default());
                            }
                            pending.drain(..used);
                        }
                    }
                });
            }
        });
        Tap { url, heard }
    }

    fn heard(&self) -> Vec<serde_json::Value> {
        self.heard.lock().unwrap().clone()
    }
}

/// The first whole frame of `bytes`, a server's: its payload when it is a
/// message of text, and how many bytes it took; `None` while it is not all
/// there.
fn ws_text(bytes: &[u8]) -> Option<(Option<Vec<u8>>, usize)> {
    let (b0, b1) = (*bytes.first()?, *bytes.get(1)?);
    let (len, head) = match b1 & 0x7f {
        126 => (u16::from_be_bytes([*bytes.get(2)?, *bytes.get(3)?]) as usize, 4),
        127 => (u64::from_be_bytes(bytes.get(2..10)?.try_into().ok()?) as usize, 10),
        n => (n as usize, 2),
    };
    let payload = bytes.get(head..head + len)?;
    Some(((b0 & 0x0f == 1).then(|| payload.to_vec()), head + len))
}

/// A reconnect of the groups (`resync`: the live subscription sent anew)
/// brings nothing the relay holds on the live subscription: what this
/// device holds of its groups is not sent again; what comes on it after is
/// what came after. Through the whole runtime and a local relay, the
/// relay's own words read on the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_of_the_groups_replays_nothing_stored() {
    let rec = Recorder::default();
    let r = rec.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(r.clone())).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let tap = Tap::to(&url).await;
    let (dir, secrets) = (tempfile::tempdir().unwrap(), Arc::new(MemorySecretStore::unlocked()));
    let (rt, me) = device(&tap.url, &dir, &secrets).await;
    let (made, _) = two_groups(&rt, &me).await;
    let mut held: std::collections::HashSet<String> = std::collections::HashSet::new();
    for kind in [9u16, messenger_core::envelope::KIND_GROUP_JOURNAL] {
        held.extend(events_raw::items_since(rt.store(), kind, 0).await.unwrap().into_iter().map(|(id, _)| id.as_hex().to_string()));
    }
    assert!(!held.is_empty(), "the groups have events on the relay");

    let from = tap.heard().len();
    rt.group_driver.resync().await;
    // What a relay holds for a REQ comes before its EOSE: the EOSE of the
    // live subscription sent anew fences it.
    let eose = |m: &serde_json::Value| m[0] == "EOSE" && m[1] == filters::SUB_GROUPS;
    until("the live subscription sent anew was answered", async || tap.heard()[from..].iter().any(eose)).await;
    let heard = tap.heard();
    let upto = from + heard[from..].iter().position(eose).unwrap();
    let on_live = |m: &serde_json::Value| m[0] == "EVENT" && m[1] == filters::SUB_GROUPS;
    let replayed: Vec<&serde_json::Value> = heard[from..upto].iter().filter(|m| on_live(m) && m[2]["id"].as_str().is_some_and(|id| held.contains(id))).collect();
    assert_eq!(replayed.len(), 0, "nothing held sent again on the live subscription: {replayed:?}");

    // And what comes after comes on it.
    let marker = group_event(&made, 0);
    deliver(&url, &marker).await;
    let marker_id = marker.id.to_hex();
    until("a new event came live", async || tap.heard()[upto..].iter().any(|m| on_live(m) && m[2]["id"] == marker_id.as_str())).await;
    rt.shutdown().await;
}

/// A run of the history that one relay answered and the other, connected,
/// was asked and did not, is not done: the cursor stays and the groups are
/// asked again after a pause; once the relay answers, the cursor moves. A
/// relay that never answers is asked `PARTIAL_TRIES` times in a row, the
/// last taken as done, and then no more. Never two runs at once. Through
/// the whole runtime and two local relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_history_a_relay_did_not_answer_is_asked_again_and_the_cursor_waits() {
    let healthy = messenger_testkit::local_relay().await;
    let rec = Recorder::default();
    let r = rec.clone();
    let silent = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(r.clone())).await;
    let (healthy_url, silent_url) = (
        healthy.url().await.as_str_without_trailing_slash().to_string(),
        silent.url().await.as_str_without_trailing_slash().to_string(),
    );
    let (dir, secrets) = (tempfile::tempdir().unwrap(), Arc::new(MemorySecretStore::unlocked()));
    let (rt, me) = device_on(&[&healthy_url, &silent_url], &dir, &secrets).await;
    two_groups(&rt, &me).await;
    let tries = crate::session::PARTIAL_TRIES;
    // Each try of a run: two requests (the group by the cursor, the one
    // without a log), each the reconciliation refused and the REQ in its
    // stead.
    let per_try = 4;

    // Two tries refused, the third held at the relay: the cursor has not
    // moved. Then the relay answers, and the cursor moves.
    let at = old_cursor(&rt).await;
    rec.hold_from.store(2 * per_try, SeqCst);
    rec.hold_refused.store(true, SeqCst);
    rec.refuse.store(true, SeqCst);
    rt.group_driver.resync().await;
    until("the third try reached the relay", async || rec.refused() > 2 * per_try).await;
    assert_eq!(cursor(&rt).await, Some(at), "two tries a relay did not answer: the cursor stays");
    rec.refuse.store(false, SeqCst);
    rec.hold_refused.store(false, SeqCst);
    until("the relay answered, and the cursor moved", async || cursor(&rt).await.is_some_and(|c| c > at)).await;
    idle(&rt).await;

    // A relay that never answers: five tries, the last taken as done, then
    // no more.
    let at = old_cursor(&rt).await;
    let from = rec.refused();
    rec.refuse.store(true, SeqCst);
    rt.group_driver.resync().await;
    until("taken as done", async || cursor(&rt).await.is_some_and(|c| c > at)).await;
    until("every try made", async || rec.refused() - from >= per_try * tries).await;
    let more = tokio::time::timeout(Duration::from_secs(3), until("asked again", async || rec.refused() - from > per_try * tries)).await;
    assert!(more.is_err(), "no more tries after the last: {}", rec.refused() - from);
    idle(&rt).await;
    assert_eq!(runs(&rt).1, 1, "never two runs at once");
    rt.shutdown().await;
}
