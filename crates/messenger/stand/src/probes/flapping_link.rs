// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A measure, not a finding: what a device receives each time a link that
//! keeps dropping comes back.
//!
//! b writes a 200 direct messages and 50 into a group of the two; once a
//! holds them all, a's link is cut ten times: each time the proxy ends its
//! connections, a connects again by itself, and the cycle ends when
//! nothing went either way for fifteen seconds. What came from the relay in
//! each cycle is counted (EVENT frames and their bytes, the same events
//! sent again, Negentropy), and how long the cycle took. Then b writes one
//! more and a must hold it, and every text exactly once.
//!
//! `STAND_FLAP_CUT` is how the link is cut: `dead` (the default) drops the
//! TCP connections with no close frame (`Proxy::cut_all`), a link that
//! drops a connection that worked; `close` closes them with a close frame
//! of 1001 (`Proxy::close_all`), as a relay going away would, after which
//! a climbs the steps of an outage.
//!
//! The probe passes whenever its steps complete; the numbers are its notes
//! and a table on stdout. `STAND_FLAP_DELAY_MS` holds every frame from the
//! relay to a back by that much (the proxy's `delay`; it has no throttle of
//! bandwidth). One relay a device and the loopback: a publish waiting for
//! the slowest of two relays, latency between the relay and the proxy, and
//! a socket that stalls with no FIN or RST are not what this shows.

use crate::probe::{ensure, Log, Outcome, Probe};
use crate::proxy::{Direction, Proxy};
use crate::{Device, Stand, StandRelay};
use async_trait::async_trait;
use messenger_runtime::{DmAction, GroupKind, GroupView};
use messenger_store::{chats, messages};
use nostr::key::Keys;
use nostr_sdk::local_relay::RateLimit;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DMS: usize = 200;
const GROUP_TEXTS: usize = 50;
const CUTS: usize = 10;
/// Nothing either way for this long: the cycle is over. Longer than what
/// the session waits before it catches up after a reconnect (3 s to
/// settle, then 10 s since the last catch-up at the least): a shorter quiet
/// cuts the link again before the catch-up of the reconnect went out.
const QUIET: Duration = Duration::from_secs(15);
/// The most a cycle may take to connect again and fall quiet: the longest
/// step of an outage (60 s, a fifth of jitter) and a catch-up.
const CYCLE_CAP: Duration = Duration::from_secs(180);
const SETUP_WAIT: Duration = Duration::from_secs(240);
const WAIT: Duration = Duration::from_secs(60);
const DM_PREFIX: &str = "flap dm ";
const GROUP_PREFIX: &str = "flap group ";
const LAST: &str = "flap last";
/// The close code the proxy cuts with when the cut is `close` (going away).
const CUT_CODE: u16 = 1001;

/// How the link is cut (`STAND_FLAP_CUT`).
#[derive(Clone, Copy)]
enum Cut {
    /// The TCP connections dropped, no close frame: the link.
    Dead,
    /// A close frame of `CUT_CODE`: the relay.
    Close,
}

impl Cut {
    fn from_env() -> Result<Self, String> {
        match std::env::var("STAND_FLAP_CUT").ok().as_deref().map(str::trim) {
            None | Some("") | Some("dead") => Ok(Cut::Dead),
            Some("close") => Ok(Cut::Close),
            Some(other) => Err(format!("STAND_FLAP_CUT={other}: dead or close")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Cut::Dead => "dead",
            Cut::Close => "close",
        }
    }

    fn apply(self, proxy: &Proxy) -> usize {
        match self {
            Cut::Dead => proxy.cut_all(),
            Cut::Close => proxy.close_all(CUT_CODE),
        }
    }
}

pub struct FlappingLink;

#[async_trait]
impl Probe for FlappingLink {
    fn name(&self) -> &str {
        "flapping_link"
    }

    fn audit_ref(&self) -> &str {
        "bad-network"
    }

    fn about(&self) -> &str {
        "a measure: a's link cut 10 times after 200 DMs and 50 group texts; EVENTs and bytes per reconnect, nothing lost or doubled"
    }

    /// Ten reconnects wait 15 s of quiet each, and a cut with a close frame
    /// climbs the steps of an outage (3, 6, 12, 30, then 60 s each): longer
    /// than the stand's five minutes.
    fn time_limit(&self) -> Duration {
        Duration::from_secs(20 * 60)
    }

    async fn run(&self, stand: &mut Stand, log: &mut Log) -> Outcome {
        body(stand, log).await.into()
    }
}

/// What a's proxy carried, counted by rules that drop nothing but the
/// local relay's `CLOSED ""` after the EOSE of a REQ by ids.
#[derive(Clone, Default)]
struct Tally {
    frames_in: u64,
    bytes_in: u64,
    events: u64,
    event_bytes: u64,
    /// EVENTs of an event a was sent before.
    repeats: u64,
    repeat_bytes: u64,
    neg_msgs: u64,
    neg_bytes: u64,
    closed_dropped: u64,
    frames_out: u64,
    bytes_out: u64,
    reqs: u64,
    neg_opens: u64,
    events_out: u64,
    by_kind: BTreeMap<u64, u64>,
    by_sub: BTreeMap<String, u64>,
}

#[derive(Default)]
struct Seen {
    tally: Tally,
    ids: HashSet<String>,
}

type Shared = Arc<Mutex<Seen>>;

/// The relay's `CLOSED` with an empty reason after a REQ by ids: vrelay and
/// strfry never send it (see sync_burst_lossless).
fn local_closed(t: &str) -> bool {
    t.starts_with("[\"CLOSED\"") && t.ends_with(",\"\"]")
}

fn watch(proxy: &Proxy) -> Shared {
    let seen: Shared = Arc::default();
    let s = seen.clone();
    proxy.drop_frames(
        Direction::ToClient,
        Box::new(move |t| {
            let mut s = s.lock().unwrap();
            if local_closed(t) {
                s.tally.closed_dropped += 1;
                return true;
            }
            let n = t.len() as u64;
            s.tally.frames_in += 1;
            s.tally.bytes_in += n;
            if t.starts_with("[\"NEG-MSG\"") {
                s.tally.neg_msgs += 1;
                s.tally.neg_bytes += n;
            } else if t.starts_with("[\"EVENT\"") {
                s.tally.events += 1;
                s.tally.event_bytes += n;
                if let Ok(Value::Array(parts)) = serde_json::from_str::<Value>(t) {
                    let sub = parts.get(1).and_then(Value::as_str).unwrap_or("?");
                    let sub = if sub.len() > 20 { "<long id>" } else { sub }.to_string();
                    *s.tally.by_sub.entry(sub).or_default() += 1;
                    if let Some(e) = parts.get(2) {
                        let kind = e["kind"].as_u64().unwrap_or(u64::MAX);
                        *s.tally.by_kind.entry(kind).or_default() += 1;
                        let id = e["id"].as_str().unwrap_or_default().to_string();
                        if !s.ids.insert(id) {
                            s.tally.repeats += 1;
                            s.tally.repeat_bytes += n;
                        }
                    }
                }
            }
            false
        }),
    );
    let s = seen.clone();
    proxy.drop_frames(
        Direction::ToRelay,
        Box::new(move |t| {
            let mut s = s.lock().unwrap();
            s.tally.frames_out += 1;
            s.tally.bytes_out += t.len() as u64;
            if t.starts_with("[\"REQ\"") {
                s.tally.reqs += 1;
            } else if t.starts_with("[\"NEG-OPEN\"") {
                s.tally.neg_opens += 1;
            } else if t.starts_with("[\"EVENT\"") {
                s.tally.events_out += 1;
            }
            false
        }),
    );
    seen
}

fn tally(seen: &Shared) -> Tally {
    seen.lock().unwrap().tally.clone()
}

/// One cut and what followed it.
struct Cycle {
    reconnect_ms: u64,
    /// From the cut to the last frame before the quiet.
    busy_ms: u64,
    /// From the cut to the end of the quiet.
    quiet_ms: u64,
    went_quiet: bool,
    events: u64,
    event_bytes: u64,
    repeats: u64,
    neg_msgs: u64,
    neg_bytes: u64,
    bytes_in: u64,
    frames_in: u64,
    reqs: u64,
    neg_opens: u64,
    events_out: u64,
    /// EVENTs of the cycle by kind and by subscription.
    by_kind: BTreeMap<String, u64>,
    by_sub: BTreeMap<String, u64>,
    /// The REQs a sent in the cycle, by subscription id.
    req_ids: BTreeMap<String, u64>,
}

/// What `now` holds beyond `then`, the keys that grew.
fn grown<K: Ord + ToString>(now: &BTreeMap<K, u64>, then: &BTreeMap<K, u64>) -> BTreeMap<String, u64> {
    now.iter()
        .filter_map(|(k, n)| {
            let d = n - then.get(k).copied().unwrap_or(0);
            (d > 0).then(|| (k.to_string(), d))
        })
        .collect()
}

impl Cycle {
    fn json(&self, i: usize) -> Value {
        json!({
            "cycle": i,
            "reconnect_ms": self.reconnect_ms,
            "busy_ms": self.busy_ms,
            "quiet_ms": self.quiet_ms,
            "went_quiet": self.went_quiet,
            "events": self.events,
            "event_bytes": self.event_bytes,
            "repeats": self.repeats,
            "neg_msgs": self.neg_msgs,
            "neg_bytes": self.neg_bytes,
            "frames_in": self.frames_in,
            "bytes_in": self.bytes_in,
            "reqs": self.reqs,
            "neg_opens": self.neg_opens,
            "events_out": self.events_out,
            "by_kind": self.by_kind,
            "by_sub": self.by_sub,
            "req_ids": self.req_ids,
        })
    }
}

async fn body(stand: &mut Stand, log: &mut Log) -> Result<(), String> {
    // 200 DMs, their copies and the receipts go over one connection of b:
    // far past the local relay's 60 events a minute.
    stand.relay = StandRelay::start_with(|b| {
        b.rate_limit(RateLimit {
            max_reqs: 500,
            notes_per_minute: 1_000_000,
        })
    })
    .await;
    let delay = std::env::var("STAND_FLAP_DELAY_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    log.note("delay_ms", delay);
    let how = Cut::from_env()?;
    log.note("cut", how.name());

    log.step("start a and b");
    let mut seen = None;
    let a = stand
        .device_with("a", &Keys::generate(), |p| {
            seen = Some(watch(p));
            p.delay(Duration::from_millis(delay));
        })
        .await?;
    let seen = seen.ok_or("a: the proxy was not watched")?;
    let b = stand
        .device_with("b", &Keys::generate(), |p| {
            p.drop_frames(Direction::ToClient, Box::new(local_closed))
        })
        .await?;
    let (a_hex, b_hex) = (a.pubkey_hex(), b.pubkey_hex());
    let dm_chat = chats::dm_chat_id(&b_hex, None);

    log.step("a writes to b, b accepts");
    a.rt()
        .dm_send_text(&b_hex, "hi", None)
        .await
        .map_err(|e| format!("a: send: {e}"))?;
    b.wait_until("a's text", WAIT, || async {
        b.texts_with(&a_hex).await.iter().any(|t| t == "hi")
    })
    .await?;
    b.rt()
        .dm_act(&a_hex, DmAction::Accept)
        .await
        .map_err(|e| format!("b: accept: {e}"))?;

    log.step("b writes the DMs");
    let started = Instant::now();
    for i in 0..DMS {
        b.rt()
            .dm_send_text(&a_hex, &format!("{DM_PREFIX}{i}"), None)
            .await
            .map_err(|e| format!("b: send {i}: {e}"))?;
    }
    log.note("dms_sent_ms", started.elapsed().as_millis() as u64);

    log.step("a makes a group, b joins and writes");
    let g = a
        .rt()
        .group_create(GroupKind::Public, "Flapping", "", true, None)
        .await
        .map_err(|e| format!("a: create: {e}"))?;
    let (gid, group_chat) = (g.id.clone(), g.chat_id.clone());
    let link = g.link.clone().ok_or("a: the owner got no link")?;
    b.rt()
        .group_open_link(
            &super::heal_journal_latch::link_for(&link, b.proxy().url()),
            "",
        )
        .await
        .map_err(|e| format!("b: open the link: {e}"))?;
    b.wait_until("joined", WAIT, || async {
        view(&b, &gid)
            .await
            .is_some_and(|v| v.membership == "joined" && v.members.len() >= 2)
    })
    .await?;
    a.wait_until("b a member", WAIT, || async {
        view(&a, &gid).await.is_some_and(|v| v.members.len() >= 2)
    })
    .await?;
    for i in 0..GROUP_TEXTS {
        b.rt()
            .group_send_text(&gid, &format!("{GROUP_PREFIX}{i}"), None)
            .await
            .map_err(|e| format!("b: group send {i}: {e}"))?;
    }

    log.step("a holds everything");
    let started = Instant::now();
    a.wait_until(
        &format!("{DMS} DMs and {GROUP_TEXTS} group texts"),
        SETUP_WAIT,
        || async {
            texts_from(&a, &dm_chat, &b_hex, DM_PREFIX).await.len() >= DMS
                && texts_from(&a, &group_chat, &b_hex, GROUP_PREFIX)
                    .await
                    .len()
                    >= GROUP_TEXTS
        },
    )
    .await
    .map_err(|e| {
        format!("{e} (setup: the stand did not deliver; not a measure of the reconnects)")
    })?;
    log.note("delivered_ms", started.elapsed().as_millis() as u64);
    let settled = quiet(&a, CYCLE_CAP).await;
    log.note("setup_quiet", settled.is_some());
    let base_dm_rows = count(&a, &dm_chat).await;
    let base_group_rows = count(&a, &group_chat).await;
    let setup = tally(&seen);
    log.note(
        "setup",
        json!({
            "events": setup.events, "event_bytes": setup.event_bytes,
            "repeats": setup.repeats, "bytes_in": setup.bytes_in,
            "dm_rows": base_dm_rows, "group_rows": base_group_rows,
        }),
    );

    log.step("the link drops ten times");
    let mut cycles = Vec::new();
    for i in 1..=CUTS {
        let (t0, conns0) = (tally(&seen), a.proxy().counters().connections);
        let subs0 = a.proxy().subscriptions().len();
        let cut = Instant::now();
        how.apply(a.proxy());
        a.wait_until(&format!("cycle {i}: connected again"), CYCLE_CAP, || async {
            a.proxy().counters().connections > conns0
                && a.proxy().open_connections() > 0
                && connected(&a).await
        })
        .await?;
        let reconnect_ms = cut.elapsed().as_millis() as u64;
        let left = CYCLE_CAP.saturating_sub(cut.elapsed());
        let q = quiet(&a, left).await;
        let quiet_ms = cut.elapsed().as_millis() as u64;
        let t1 = tally(&seen);
        let c = Cycle {
            reconnect_ms,
            busy_ms: q.map_or(quiet_ms, |last| last.duration_since(cut).as_millis() as u64),
            quiet_ms,
            went_quiet: q.is_some(),
            events: t1.events - t0.events,
            event_bytes: t1.event_bytes - t0.event_bytes,
            repeats: t1.repeats - t0.repeats,
            neg_msgs: t1.neg_msgs - t0.neg_msgs,
            neg_bytes: t1.neg_bytes - t0.neg_bytes,
            frames_in: t1.frames_in - t0.frames_in,
            bytes_in: t1.bytes_in - t0.bytes_in,
            reqs: t1.reqs - t0.reqs,
            neg_opens: t1.neg_opens - t0.neg_opens,
            events_out: t1.events_out - t0.events_out,
            by_kind: grown(&t1.by_kind, &t0.by_kind),
            by_sub: grown(&t1.by_sub, &t0.by_sub),
            req_ids: a.proxy().subscriptions().iter().skip(subs0).fold(
                BTreeMap::new(),
                |mut m, s| {
                    let id = if s.id.len() > 20 { "<long id>" } else { s.id.as_str() };
                    *m.entry(id.to_string()).or_default() += 1;
                    m
                },
            ),
        };
        println!(
            "flapping_link cycle {i:>2}: reconnect {:>6} ms, quiet at {:>6} ms{}, EVENT {:>5} ({:>8} B, {:>5} again), NEG-MSG {:>3} ({:>7} B), in {:>8} B, REQ {:>3}, NEG-OPEN {:>2}, EVENTs by sub {:?}, REQs {:?}",
            c.reconnect_ms,
            c.quiet_ms,
            if c.went_quiet { "" } else { " (NEVER QUIET)" },
            c.events,
            c.event_bytes,
            c.repeats,
            c.neg_msgs,
            c.neg_bytes,
            c.bytes_in,
            c.reqs,
            c.neg_opens,
            c.by_sub,
            c.req_ids,
        );
        cycles.push(c);
    }
    log.note(
        "cycles",
        Value::Array(
            cycles
                .iter()
                .enumerate()
                .map(|(i, c)| c.json(i + 1))
                .collect(),
        ),
    );
    let stat = |f: fn(&Cycle) -> u64| {
        let mut v: Vec<u64> = cycles.iter().map(f).collect();
        v.sort_unstable();
        json!({
            "min": v.first().copied().unwrap_or(0),
            "median": median(&v),
            "max": v.last().copied().unwrap_or(0),
            "total": v.iter().sum::<u64>(),
        })
    };
    log.note("per_cycle_events", stat(|c| c.events));
    log.note("per_cycle_event_bytes", stat(|c| c.event_bytes));
    log.note("per_cycle_repeats", stat(|c| c.repeats));
    log.note("per_cycle_bytes_in", stat(|c| c.bytes_in));
    log.note("per_cycle_quiet_ms", stat(|c| c.quiet_ms));
    log.note("per_cycle_reconnect_ms", stat(|c| c.reconnect_ms));
    log.note(
        "cycles_never_quiet",
        cycles.iter().filter(|c| !c.went_quiet).count(),
    );

    log.step("b writes once more");
    let sent = Instant::now();
    b.rt()
        .dm_send_text(&a_hex, LAST, None)
        .await
        .map_err(|e| format!("b: send the last: {e}"))?;
    a.wait_until("the last text", CYCLE_CAP, || async {
        texts_from(&a, &dm_chat, &b_hex, LAST).await.len() == 1
    })
    .await?;
    let last_ms = sent.elapsed().as_millis() as u64;
    log.note("last_message_ms", last_ms);
    let end_quiet = quiet(&a, WAIT).await.is_some();
    log.note("end_quiet", end_quiet);

    log.step("what a holds");
    let all = tally(&seen);
    let mut by_sub: Vec<(String, u64)> = all.by_sub.clone().into_iter().collect();
    by_sub.sort_by_key(|x| std::cmp::Reverse(x.1));
    by_sub.truncate(12);
    log.note(
        "whole_run",
        json!({
            "events": all.events, "event_bytes": all.event_bytes,
            "repeats": all.repeats, "repeat_bytes": all.repeat_bytes,
            "bytes_in": all.bytes_in, "neg_bytes": all.neg_bytes,
            "closed_dropped": all.closed_dropped,
            "reqs": all.reqs, "neg_opens": all.neg_opens, "events_out": all.events_out,
            "by_kind": all.by_kind.iter().map(|(k, n)| (k.to_string(), json!(n))).collect::<serde_json::Map<_, _>>(),
            "by_sub": by_sub.iter().map(|(k, n)| (k.clone(), json!(n))).collect::<serde_json::Map<_, _>>(),
        }),
    );
    let dms = texts_from(&a, &dm_chat, &b_hex, DM_PREFIX).await;
    let group = texts_from(&a, &group_chat, &b_hex, GROUP_PREFIX).await;
    let last = texts_from(&a, &dm_chat, &b_hex, LAST).await;
    let distinct = |v: &[String]| v.iter().collect::<HashSet<_>>().len();
    let (dm_rows, group_rows) = (count(&a, &dm_chat).await, count(&a, &group_chat).await);
    let stored = dms.len() + last.len() + group.len();
    log.note("stored", stored);
    log.note(
        "stored_detail",
        json!({
            "dms": dms.len(), "dms_distinct": distinct(&dms),
            "last": last.len(),
            "group": group.len(), "group_distinct": distinct(&group),
            "dm_rows": dm_rows, "dm_rows_before_cuts": base_dm_rows,
            "group_rows": group_rows, "group_rows_before_cuts": base_group_rows,
        }),
    );
    let c = |f: fn(&Cycle) -> u64| {
        let mut v: Vec<u64> = cycles.iter().map(f).collect();
        v.sort_unstable();
        (
            v.first().copied().unwrap_or(0),
            median(&v),
            v.last().copied().unwrap_or(0),
            v.iter().sum::<u64>(),
        )
    };
    let (e, eb, q, r) = (
        c(|c| c.events),
        c(|c| c.event_bytes),
        c(|c| c.quiet_ms),
        c(|c| c.reconnect_ms),
    );
    println!(
        "flapping_link summary (cut {}, delay {delay} ms): EVENT per cycle {}/{}/{} (total {}), bytes {}/{}/{} (total {}), cycle ms {}/{}/{}, reconnect ms {}/{}/{}, last {} ms, stored {} of {}",
        how.name(), e.0, e.1, e.2, e.3, eb.0, eb.1, eb.2, eb.3, q.0, q.1, q.2, r.0, r.1, r.2, last_ms, stored, DMS + 1 + GROUP_TEXTS
    );
    ensure(
        dms.len() == DMS
            && distinct(&dms) == DMS
            && last.len() == 1
            && group.len() == GROUP_TEXTS
            && distinct(&group) == GROUP_TEXTS,
        format!(
            "a holds {} DMs of b ({} distinct, {DMS} sent), {} last, {} group texts ({} distinct, {GROUP_TEXTS} sent)",
            dms.len(),
            distinct(&dms),
            last.len(),
            group.len(),
            distinct(&group)
        ),
    )
}

fn median(sorted: &[u64]) -> u64 {
    match sorted.len() {
        0 => 0,
        n if n % 2 == 1 => sorted[n / 2],
        n => (sorted[n / 2 - 1] + sorted[n / 2]) / 2,
    }
}

/// Waits until no frame went either way through a's proxy for `QUIET`, at
/// most `cap`. The moment of the last frame before the quiet, or `None`
/// when it never fell quiet.
async fn quiet(a: &Device, cap: Duration) -> Option<Instant> {
    let frames = || {
        let c = a.proxy().counters();
        c.frames_to_client + c.frames_to_relay
    };
    let start = Instant::now();
    let (mut last, mut moved) = (frames(), Instant::now());
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let now = frames();
        if now != last {
            (last, moved) = (now, Instant::now());
        } else if moved.elapsed() >= QUIET {
            return Some(moved);
        }
        if start.elapsed() >= cap {
            return None;
        }
    }
}

async fn connected(d: &Device) -> bool {
    d.rt()
        .status()
        .await
        .is_ok_and(|s| s.session_active && s.relays_connected > 0)
}

/// The texts `from` wrote in `chat` that start with `prefix`, as a holds
/// them (one per row).
async fn texts_from(d: &Device, chat: &str, from: &str, prefix: &str) -> Vec<String> {
    messages::ok_rows_since(d.store(), chat, 0)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.sender_pubkey == from)
        .filter_map(|m| m.text)
        .filter(|t| t.starts_with(prefix))
        .collect()
}

async fn count(d: &Device, chat: &str) -> i64 {
    messages::count_in_chat(d.store(), chat).await.unwrap_or(-1)
}

async fn view(d: &Device, gid: &str) -> Option<GroupView> {
    d.rt().group_get(gid).await.ok()
}
