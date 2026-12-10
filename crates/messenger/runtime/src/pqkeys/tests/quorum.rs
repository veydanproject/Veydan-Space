// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The home relays that do not answer about the record of my account (the
//! second re-review of the branch, 3): a partial answer is no answer and
//! waits its growing gap; the loop never spins on what it fetched itself;
//! a relay silent three questions running over the bound is counted out
//! for the session, the record published to those that answered and to it
//! once it answers; turning the protection on and a reset refuse, naming
//! it.

use super::*;
use crate::pqaccount::{code, code_of, RESET_WORD};
use std::sync::atomic::AtomicBool;

/// Holds every question for key records while `mute` is on: no end of
/// the stored events and no refusal; let go when it is turned off.
#[derive(Debug)]
pub(super) struct Mute(pub(super) Arc<AtomicBool>);
impl nostr_sdk::local_relay::QueryPolicy for Mute {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let pq = filter.kinds.as_ref().is_some_and(|k| k.contains(&Kind::from(KIND_PQ_KEY)));
        Box::pin(async move {
            while pq && self.0.load(SeqCst) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            nostr_sdk::local_relay::QueryPolicyResult::Accept
        })
    }
}

/// Refuses every question for key records at once (`CLOSED blocked:`)
/// while `refusing` is on.
#[derive(Debug)]
pub(super) struct Refusing(pub(super) Arc<AtomicBool>);
impl nostr_sdk::local_relay::QueryPolicy for Refusing {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let refuse = filter.kinds.as_ref().is_some_and(|k| k.contains(&Kind::from(KIND_PQ_KEY))) && self.0.load(SeqCst);
        Box::pin(async move {
            if refuse {
                nostr_sdk::local_relay::QueryPolicyResult::Reject { prefix: nostr::message::MachineReadablePrefix::Blocked, message: "kind not served".into() }
            } else {
                nostr_sdk::local_relay::QueryPolicyResult::Accept
            }
        })
    }
}

/// A plain relay and one with `policy` behind `flag` (off).
pub(super) async fn two_relays<P: nostr_sdk::local_relay::QueryPolicy + 'static>(
    policy: impl Fn(Arc<AtomicBool>) -> P + Send + Sync + 'static,
) -> (nostr_sdk::local_relay::LocalRelay, String, nostr_sdk::local_relay::LocalRelay, String, Arc<AtomicBool>) {
    let plain = messenger_testkit::local_relay().await;
    let plain_url = plain.url().await.as_str_without_trailing_slash().to_string();
    let flag = Arc::new(AtomicBool::new(false));
    let f = flag.clone();
    let odd = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(policy(f.clone()))).await;
    let odd_url = odd.url().await.as_str_without_trailing_slash().to_string();
    (plain, plain_url, odd, odd_url, flag)
}

/// A device of `y` on the home relays `urls`, its session running; with
/// `quick`, the gaps and the bound of the silent relays short.
async fn on(urls: &[&str], y: &Keys, quick: bool) -> (tempfile::TempDir, MessengerRuntime) {
    on_with(urls, y, quick, false).await
}

/// [`on`], with a secret of generation 1 restored before the session
/// starts when `secret` (so no question of the form is asked first).
pub(super) async fn on_with(urls: &[&str], y: &Keys, quick: bool, secret: bool) -> (tempfile::TempDir, MessengerRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    if quick {
        rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    }
    for url in urls {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    if secret {
        rt.identity().pq_install([9u8; 32], 1).await.unwrap();
    }
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    (dir, rt)
}

/// The name a relay goes by in what the device says of it.
fn name_of(url: &str) -> String {
    url.trim_end_matches('/').to_ascii_lowercase()
}

/// (a) One home relay connected that never ends the question: what the
/// loop asks before it publishes waits its gap after a partial answer, it
/// is not put again at every look.
#[tokio::test]
async fn a_relay_that_never_answers_is_not_asked_at_every_look() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&a_url, &m_url], &y, false, true).await;
    until("a question was put", || async { rt.pq.questions.load(SeqCst) > 0 }).await;
    looked(&rt, 2).await;
    let before = rt.pq.questions.load(SeqCst);
    looked(&rt, 8).await;
    let made = rt.pq.questions.load(SeqCst) - before;
    assert!(made <= 1, "{made} questions over eight looks");
    mute.store(false, SeqCst);
    rt.shutdown().await;
}

/// (b) After a reset, one home relay refusing the question at once and
/// the other bringing the record of before: the record the loop fetched
/// itself does not wake it again, and the partial answer waits its gap.
#[tokio::test]
async fn the_loop_does_not_spin_on_the_record_it_fetched_itself() {
    let (_a, a_url, _r, r_url, refusing) = two_relays(Refusing).await;
    let y = Keys::generate();
    let (_dir, rt) = on(&[&a_url, &r_url], &y, false).await;
    assert_eq!(rt.pq_enable().await.unwrap().state, PqState::Ready);
    refusing.store(true, SeqCst);
    rt.identity().pq_reset().await.unwrap();
    rt.pq.wake();
    looked(&rt, 3).await;
    let (questions, looks) = (rt.pq.questions.load(SeqCst), rt.pq.looks());
    looked(&rt, 10).await;
    let made = rt.pq.questions.load(SeqCst) - questions;
    assert!(made <= 2, "{made} questions over {} looks", rt.pq.looks() - looks);
    rt.shutdown().await;
}

/// The exit: a home relay silent three questions running over the bound
/// while the other answered is counted out for the session; the record
/// goes to the one that answered, and to the silent one once it answers.
#[tokio::test]
async fn a_relay_silent_past_the_bound_is_counted_out_and_written_once_it_answers() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&a_url, &m_url], &y, true, true).await;
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that answered", || async { records_on(&a_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    mute.store(false, SeqCst);
    until("the record on the relay once it answers", || async { records_on(&m_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    rt.shutdown().await;
}

/// Turning the protection on and a reset refuse while a home relay does
/// not answer, naming it; nothing is made.
#[tokio::test]
async fn turning_on_and_a_reset_refuse_naming_the_silent_relay() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    let y = Keys::generate();
    let (_dir, rt) = on(&[&a_url, &m_url], &y, false).await;
    mute.store(true, SeqCst);
    let e = rt.pq_enable().await.unwrap_err();
    assert_eq!(code_of(&e), Some(code::RELAY_SILENT), "{e}");
    assert!(e.to_string().contains(&name_of(&m_url)), "{e}");
    assert!(rt.identity().pq().await.unwrap().is_none(), "no secret made");
    // With the protection on, a reset is not decided on one relay either:
    // the other may hold a newer generation. Turned on once the relay
    // answers again: on a condition, not within one patience (a loaded
    // machine may let the first question after the mute run out).
    mute.store(false, SeqCst);
    until("turned on once the relay answers", || async { rt.pq_enable().await.is_ok_and(|e| e.state == PqState::Ready) }).await;
    mute.store(true, SeqCst);
    let e = rt.pq_reset_account(RESET_WORD).await.unwrap_err();
    assert_eq!(code_of(&e), Some(code::RELAY_SILENT), "{e}");
    assert_eq!(rt.identity().pq().await.unwrap().unwrap().generation, 1, "no new generation");
    mute.store(false, SeqCst);
    rt.shutdown().await;
}

/// The second re-review of the branch, 4: a key record of my account the
/// relays hold that does not read is a record all the same: the fact is
/// «seen», and the device never takes the classical form on it.
#[tokio::test]
async fn an_unreadable_record_of_my_account_is_seen_not_none() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    put(&url, &record(&y, "not a key record", nostr::types::Timestamp::now().as_secs() - 60)).await;
    let (_dir, rt) = on(&[&url], &y, false).await;
    until("the relays answered", || async { rt.pq.own_fact(&pk(&y)).await != crate::pqkeys::OwnFact::Unknown }).await;
    assert_eq!(rt.pq.own_fact(&pk(&y)).await, crate::pqkeys::OwnFact::Seen);
    assert!(!rt.pq.own_classical(&pk(&y)).await);
    rt.shutdown().await;
}

/// Refuses every key record written to it (`restricted:`).
#[derive(Debug)]
struct NoRecords;
impl nostr_sdk::local_relay::WritePolicy for NoRecords {
    fn admit_event<'a>(
        &'a self,
        event: &'a Event,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::WritePolicyResult> + Send + 'a>> {
        let refused = event.kind.as_u16() == KIND_PQ_KEY;
        Box::pin(async move {
            if refused {
                nostr_sdk::local_relay::WritePolicyResult::reject(nostr::message::MachineReadablePrefix::Restricted, "no key records here")
            } else {
                nostr_sdk::local_relay::WritePolicyResult::Accept
            }
        })
    }
}

/// A device of `y` with a secret of generation 1 on the home relays
/// `urls`, the gaps short, in `dir` with `secrets`; nothing waited for.
async fn start_in(dir: &std::path::Path, secrets: &Arc<MemorySecretStore>, urls: &[&str], y: &Keys, first: bool) -> MessengerRuntime {
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.join("messenger")), secrets.clone()).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    if first {
        for url in urls {
            rt.relays().add_user(url, None).await.unwrap();
        }
        rt.servers_use_own().await.unwrap();
        rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
        rt.identity().pq_install([9u8; 32], 1).await.unwrap();
        assert!(rt.refresh_signer().await.unwrap());
    }
    rt
}

/// The third re-review of the branch, 1 and 8: a home relay out of reach
/// (a door shut before it) is «not connected yet» only until its first
/// try ended. Then it is a relay that does not answer: counted out as a
/// silent one is, and the record of a device with the secret goes to the
/// relay that answered; a reset names it.
#[tokio::test]
async fn a_home_relay_out_of_reach_is_counted_out_and_the_record_goes_to_the_other() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let b = messenger_testkit::local_relay().await;
    let b_url = b.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&b_url).await;
    door.set_open(false);
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let rt = start_in(dir.path(), &secrets, &[&a_url, &door.url], &y, true).await;
    let (_, k) = my_key(&rt).await;
    let gone = name_of(&door.url);
    until("the relay out of reach is counted out", || async { rt.pq.standings.lock().unwrap().get(&gone).is_some_and(|s| s.out) }).await;
    until("the record on the relay that answered", || async { records_on(&a_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    let e = rt.pq_reset_account(RESET_WORD).await.unwrap_err();
    assert_eq!(code_of(&e), Some(code::RELAY_SILENT), "{e}");
    assert!(e.to_string().contains(&gone), "{e}");
    rt.shutdown().await;
}

/// The third re-review of the branch, 2: a relay counted out and then
/// turned off by the person is no home relay any more: turning the
/// protection on goes through.
#[tokio::test]
async fn a_counted_out_relay_turned_off_no_longer_blocks_turning_on() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, rt) = on(&[&a_url, &m_url], &y, true).await;
    until("the silent relay is counted out", || async { rt.pq.standings.lock().unwrap().values().any(|s| s.out) }).await;
    let e = rt.pq_enable().await.unwrap_err();
    assert_eq!(code_of(&e), Some(code::RELAY_SILENT), "{e}");
    let port = m_url.rsplit(':').next().unwrap().to_string();
    let row = rt.relays().list().await.unwrap().into_iter().find(|r| r.url.contains(&port)).expect("the row of the mute relay");
    rt.relays().set_enabled(&row.url, false).await.unwrap();
    until("the relay left the pool, the other connected", || async {
        let relays = rt.relays().pool().await.status().await.relays;
        relays.len() == 1 && relays.iter().all(|r| r.state == RelayState::Connected)
    })
    .await;
    // Turning on goes through. Tried on a condition: a question the
    // loaded machine let run out is tried again, but never one that names
    // the relay turned off.
    let gone = name_of(&m_url);
    until("turned on without the relay turned off", || async {
        match rt.pq_enable().await {
            Ok(e) => e.state == PqState::Ready,
            Err(e) => {
                assert!(!e.to_string().contains(&gone), "the relay turned off still counts: {e}");
                false
            }
        }
    })
    .await;
    mute.store(false, SeqCst);
    rt.shutdown().await;
}

/// The third re-review of the branch, 3: the record written only to the
/// relays that answered, and refused there, waits its gap: the loop does
/// not ask again at every look.
#[tokio::test]
async fn a_record_refused_where_it_was_written_alone_waits_its_gap() {
    let asked = Arc::new(std::sync::Mutex::new(HashMap::new()));
    let counter = asked.clone();
    let a = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().write_policy(NoRecords).query_policy(Asked(counter.clone()))
    })
    .await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let flag = Arc::new(AtomicBool::new(true));
    let f = flag.clone();
    let m = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Mute(f.clone()))).await;
    let m_url = m.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&a_url, &m_url], &y, true, true).await;
    until("the silent relay is counted out", || async { rt.pq.standings.lock().unwrap().values().any(|s| s.out) }).await;
    // From now on a gap after a question without an answer is long.
    rt.pq.set_gaps(Duration::from_secs(60), Duration::from_secs(60), Duration::from_millis(900));
    looked(&rt, 3).await;
    let of = |m: &HashMap<String, usize>| m.get(&y.public_key().to_hex()).copied().unwrap_or(0);
    let before = of(&asked.lock().unwrap());
    looked(&rt, 10).await;
    let made = of(&asked.lock().unwrap()) - before;
    assert!(made <= 1, "{made} questions to the relay that refuses the record over ten looks");
    flag.store(false, SeqCst);
    rt.shutdown().await;
}

/// The third re-review of the branch, 4: a relay counted out gets the
/// record when it answers in a later session too: what it is owed is
/// kept.
#[tokio::test]
async fn a_relay_counted_out_gets_the_record_in_the_next_session() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let rt = start_in(dir.path(), &secrets, &[&a_url, &m_url], &y, true).await;
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that answered", || async { records_on(&a_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    until("the record is held here", || async { state_is(&rt, PqState::Ready).await }).await;
    rt.shutdown().await;
    drop(rt);
    mute.store(false, SeqCst);
    let rt = start_in(dir.path(), &secrets, &[], &y, false).await;
    until("the record on the relay that was counted out", || async { records_on(&m_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    rt.shutdown().await;
}

/// The third re-review of the branch, 5: one question without an answer
/// makes the gap grow once, also the question that reaches the bound of
/// the questions of the session.
#[tokio::test]
async fn one_question_without_an_answer_doubles_the_gap_once() {
    let (_a, _a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, rt) = on(&[&m_url], &y, false).await;
    rt.pq.set_gaps(Duration::from_millis(100), Duration::from_secs(60), Duration::from_secs(120));
    let me = pk(&y);
    until("two questions went without an answer", || async {
        rt.pq.own_misses.lock().unwrap().as_ref().is_some_and(|(who, n, _)| who == &me && *n >= 2)
    })
    .await;
    let gap = rt.pq.own_unanswered.lock().unwrap().as_ref().map(|(_, _, _, wait)| *wait);
    assert_eq!(gap, Some(Duration::from_millis(200)), "the second question doubles the first gap, once");
    mute.store(false, SeqCst);
    rt.shutdown().await;
}

/// Counts the key records written to it and refuses them while `refusing`.
#[derive(Debug)]
struct CountWrites {
    refusing: bool,
    written: Arc<std::sync::atomic::AtomicUsize>,
}
impl nostr_sdk::local_relay::WritePolicy for CountWrites {
    fn admit_event<'a>(
        &'a self,
        event: &'a Event,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::WritePolicyResult> + Send + 'a>> {
        let record = event.kind.as_u16() == KIND_PQ_KEY;
        if record {
            self.written.fetch_add(1, SeqCst);
        }
        let refuse = record && self.refusing;
        Box::pin(async move {
            if refuse {
                nostr_sdk::local_relay::WritePolicyResult::reject(nostr::message::MachineReadablePrefix::Restricted, "no key records here")
            } else {
                nostr_sdk::local_relay::WritePolicyResult::Accept
            }
        })
    }
}

/// The relays owed my record, as the mark keeps them.
async fn owed_of(rt: &MessengerRuntime) -> Vec<String> {
    let v: serde_json::Value = settings::get(rt.store(), KEY_OWED).await.unwrap().map(|v| serde_json::from_str(&v).unwrap()).unwrap_or_default();
    v["relays"].as_array().map(|a| a.iter().map(|u| u.as_str().unwrap().to_string()).collect()).unwrap_or_default()
}

/// The fourth re-review of the branch, F1: an owed relay that answers
/// with a newer record of the account (the device is to be confirmed now)
/// holds what it is owed: the debt goes, and it is not asked at every
/// look.
#[tokio::test]
async fn an_owed_relay_holding_a_newer_record_is_not_asked_at_every_look() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let rt = start_in(dir.path(), &secrets, &[&a_url, &m_url], &y, true).await;
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that answered", || async { records_on(&a_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    until("the record is held here", || async { state_is(&rt, PqState::Ready).await }).await;
    assert_eq!(owed_of(&rt).await, vec![name_of(&m_url)]);
    // Another device's generation 2 lives on the relay that was counted out.
    put(&m_url, &record(&y, &content(&fresh_key(), 2), nostr::types::Timestamp::now().as_secs() + 5)).await;
    rt.pq.set_gaps(Duration::from_secs(60), Duration::from_secs(60), Duration::from_millis(900));
    mute.store(false, SeqCst);
    until("to be confirmed", || async { matches!(rt.pq_state().await.unwrap(), PqState::NeedsConfirm { .. }) }).await;
    looked(&rt, 3).await;
    let q = rt.pq.questions.load(SeqCst);
    looked(&rt, 20).await;
    let made = rt.pq.questions.load(SeqCst) - q;
    assert!(made <= 1, "{made} questions over twenty looks");
    assert!(owed_of(&rt).await.is_empty(), "the relay holds a newer record: it is owed nothing");
    rt.shutdown().await;
}

/// The fourth re-review of the branch, F3 and F8: a relay counted out
/// while out of reach and in reach again is asked at the next look of the
/// loop, not at its own turn.
#[tokio::test]
async fn a_counted_out_relay_in_reach_again_is_asked_at_the_next_look() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let b = messenger_testkit::local_relay().await;
    let b_url = b.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&b_url).await;
    door.set_open(false);
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    for url in [&a_url, &door.url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let gone = name_of(&door.url);
    until("the relay out of reach is counted out", || async { rt.pq.standings.lock().unwrap().get(&gone).is_some_and(|s| s.out) }).await;
    // Its own turn far away.
    rt.pq.set_gaps(Duration::from_secs(600), Duration::from_secs(600), Duration::from_millis(900));
    if let Some(s) = rt.pq.standings.lock().unwrap().get_mut(&gone) {
        s.gap = Duration::from_secs(600);
        s.next = std::time::Instant::now() + Duration::from_secs(600);
    }
    door.set_open(true);
    // In reach again when the transport's backoff lets it: waited for on
    // that condition; then it is asked at the next look.
    let pool = rt.relays().pool().await;
    until_within(120, "the relay is in reach again", || async { pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected) }).await;
    until("asked once in reach, long before its turn", || async { !rt.pq.standings.lock().unwrap().contains_key(&gone) }).await;
    assert_eq!(rt.pq_enable().await.unwrap().state, PqState::Ready);
    rt.shutdown().await;
}

/// The fourth re-review of the branch, F3, through `pq_ask_mine` (the
/// fifth, 3): a relay counted out for its silence that answers again,
/// its turn far away and nothing for the loop to ask it for, is asked by
/// turning the protection on itself, which goes through.
#[tokio::test]
async fn turning_on_asks_a_counted_out_relay_first() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, rt) = on(&[&a_url, &m_url], &y, true).await;
    let silent = name_of(&m_url);
    until("the silent relay is counted out", || async { rt.pq.standings.lock().unwrap().get(&silent).is_some_and(|s| s.out) }).await;
    rt.pq.set_gaps(Duration::from_secs(600), Duration::from_secs(600), Duration::from_millis(900));
    if let Some(s) = rt.pq.standings.lock().unwrap().get_mut(&silent) {
        s.gap = Duration::from_secs(600);
        s.next = std::time::Instant::now() + Duration::from_secs(600);
        s.down = false;
    }
    mute.store(false, SeqCst);
    looked(&rt, 5).await;
    assert!(rt.pq.standings.lock().unwrap().get(&silent).is_some_and(|s| s.out), "the loop leaves it to its turn");
    assert_eq!(rt.pq_enable().await.unwrap().state, PqState::Ready);
    assert!(!rt.pq.standings.lock().unwrap().contains_key(&silent), "asked by turning on");
    rt.shutdown().await;
}

/// The fourth re-review of the branch, F8: a counted-out relay that is
/// out of reach is not asked, so its gap does not grow while it is.
#[tokio::test]
async fn the_gap_of_a_relay_out_of_reach_does_not_grow() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let b = messenger_testkit::local_relay().await;
    let b_url = b.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&b_url).await;
    door.set_open(false);
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_secs(60), Duration::from_millis(900));
    for url in [&a_url, &door.url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let gone = name_of(&door.url);
    until("the relay out of reach is counted out", || async { rt.pq.standings.lock().unwrap().get(&gone).is_some_and(|s| s.out) }).await;
    looked(&rt, 10).await;
    let gap = rt.pq.standings.lock().unwrap().get(&gone).map(|s| s.gap);
    assert_eq!(gap, Some(Duration::from_millis(300)), "not asked while out of reach");
    rt.shutdown().await;
}

/// The fourth re-review of the branch, F5 and F7: a record refused by
/// one of the relays that answered leaves that relay owed it; refused by
/// all of them, it is tried three times and no more in the session.
#[tokio::test]
async fn a_record_refused_by_the_relays_that_answered_is_tried_three_times() {
    let written = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w = written.clone();
    let r = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().write_policy(CountWrites { refusing: true, written: w.clone() })).await;
    let r_url = r.url().await.as_str_without_trailing_slash().to_string();
    let flag = Arc::new(AtomicBool::new(true));
    let f = flag.clone();
    let m = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Mute(f.clone()))).await;
    let m_url = m.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&r_url, &m_url], &y, true, true).await;
    until("the silent relay is counted out", || async { rt.pq.standings.lock().unwrap().values().any(|s| s.out) }).await;
    until("the record was refused three times", || async { written.load(SeqCst) >= 3 }).await;
    looked(&rt, 20).await;
    assert_eq!(written.load(SeqCst), 3, "given up after three refusals");
    flag.store(false, SeqCst);
    rt.shutdown().await;
}

/// The fourth re-review of the branch, F7: the relays that refused the
/// record written to those that answered stay owed it.
#[tokio::test]
async fn a_relay_that_refused_the_record_stays_owed_it() {
    let written = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w = written.clone();
    let r = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().write_policy(CountWrites { refusing: true, written: w.clone() })).await;
    let r_url = r.url().await.as_str_without_trailing_slash().to_string();
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&a_url, &r_url, &m_url], &y, true, true).await;
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that took it", || async { records_on(&a_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    until("the debt is kept", || async { !owed_of(&rt).await.is_empty() }).await;
    let owed = owed_of(&rt).await;
    assert!(owed.contains(&name_of(&r_url)), "{owed:?}");
    assert!(owed.contains(&name_of(&m_url)), "{owed:?}");
    mute.store(false, SeqCst);
    rt.shutdown().await;
}

/// The probe C of the fourth re-review, asserting: a home relay that
/// refuses every connection and a port that takes none are «down» from
/// the end of their first try, question after question — never «still
/// connecting» (which would hold every decision) nor «silent» — and the
/// relay in reach answers each time.
#[tokio::test]
async fn relays_out_of_reach_stay_down_question_after_question() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let b = messenger_testkit::local_relay().await;
    let b_url = b.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&b_url).await;
    door.set_open(false);
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("ws://127.0.0.1:{}", l.local_addr().unwrap().port())
    };
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    for url in [a_url.as_str(), door.url.as_str(), closed.as_str()] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let pool = rt.relays().pool().await;
    let me = pk(&y);
    let ask = || async { pool.fetch_answered_by(&filters::pq_key_of(&me), &Scope::Own, Duration::from_secs(1), messenger_transport::Pick::All).await.unwrap() };
    let mut out = vec![name_of(&door.url), name_of(&closed)];
    out.sort();
    let down_now = |a: &messenger_transport::Answered| {
        let mut d = a.down.clone();
        d.sort();
        d == out
    };
    let (ask, down_now) = (&ask, &down_now);
    until("both are down once their first try ended", || async move { down_now(&ask().await) }).await;
    for i in 0..20 {
        let a = ask().await;
        assert!(down_now(&a) && a.pending.is_empty() && a.silent.is_empty(), "question {i}: {a:?}");
        assert_eq!(a.answered, vec![name_of(&a_url)], "question {i}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    rt.shutdown().await;
}

/// The probe D of the fourth re-review, asserting, with the gaps of
/// production in proportion (`OUT_AFTER` twice the first gap): a home
/// relay out of reach from the start is counted out on its third
/// unanswered question — the bound has passed by the second, the count
/// has not — and only then the record goes to the relay that answers,
/// the other owed it (the wire text of F6: about 3 min, not 2).
#[tokio::test]
async fn a_dead_home_relay_is_counted_out_on_its_third_question() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let b = messenger_testkit::local_relay().await;
    let b_url = b.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&b_url).await;
    door.set_open(false);
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    let first = Duration::from_millis(400);
    rt.pq.set_gaps(first, first * 64, first * 2);
    for url in [&a_url, &door.url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    rt.identity().pq_install([9u8; 32], 1).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let (gone, me) = (name_of(&door.url), pk(&y));
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(WAIT_SECS);
    loop {
        let s = rt.pq.standings.lock().unwrap().get(&gone).map(|s| (s.misses, s.out));
        if seen.last() != Some(&s) {
            seen.push(s);
        }
        if !records_on(&a_url, &me).await.is_empty() {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the record on the relay that answered: {seen:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let s = rt.pq.standings.lock().unwrap().get(&gone).map(|s| (s.misses, s.out));
    assert_eq!(s, Some((3, true)), "counted out on the third question: {seen:?}");
    assert!(!seen.contains(&Some((2, true))) && !seen.contains(&Some((1, true))), "never before the third: {seen:?}");
    // A record on the relay is not yet a record held here: the device is
    // `Ready` once its live subscription brought its own record back
    // through the ingress (`PqKeys::apply_record`), and the debt is written
    // when the relay's acknowledgement came. Under load the question above
    // sees the record first (Unpublished at that moment in 10 of 40 runs
    // side by side, Ready one look later in every one): each is waited for.
    until("ready: my record came back from the relay that answered", || async { state_is(&rt, PqState::Ready).await }).await;
    until("the relay counted out is owed the record", || async { !owed_of(&rt).await.is_empty() }).await;
    assert_eq!(owed_of(&rt).await, vec![gone]);
    rt.shutdown().await;
}

/// The fifth re-review of the branch, 1: a home relay that may not be
/// written to (read only) is owed nothing — the record cannot reach it —
/// and leaves a debt it was in.
#[tokio::test]
async fn a_relay_that_may_not_be_written_to_is_owed_nothing() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let r = messenger_testkit::local_relay().await;
    let r_url = r.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    for url in [&a_url, &r_url, &m_url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    sqlx::query("UPDATE msg_relays SET write = 0 WHERE url LIKE ?").bind(format!("{r_url}%")).execute(rt.store().pool()).await.unwrap();
    rt.relays().reload().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    rt.identity().pq_install([9u8; 32], 1).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that answered", || async { records_on(&a_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    until("the debt is kept", || async { !owed_of(&rt).await.is_empty() }).await;
    assert_eq!(owed_of(&rt).await, vec![name_of(&m_url)]);
    // A debt kept from before names it: it leaves.
    let fp: serde_json::Value = serde_json::from_str(&settings::get(rt.store(), KEY_OWED).await.unwrap().unwrap()).unwrap();
    let both = serde_json::json!({ "fp": fp["fp"], "relays": [name_of(&m_url), name_of(&r_url)] }).to_string();
    settings::set(rt.store(), KEY_OWED, &both).await.unwrap();
    looked(&rt, 3).await;
    assert_eq!(owed_of(&rt).await, vec![name_of(&m_url)]);
    mute.store(false, SeqCst);
    rt.shutdown().await;
}

/// The fifth re-review of the branch, 2: a record that the relays that
/// answered refused three times is given up for the session, yet the
/// relay counted out is owed it and gets it once it answers.
#[tokio::test]
async fn a_record_given_up_reaches_the_counted_out_relay_once_it_answers() {
    let written = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w = written.clone();
    let r = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().write_policy(CountWrites { refusing: true, written: w.clone() })).await;
    let r_url = r.url().await.as_str_without_trailing_slash().to_string();
    let flag = Arc::new(AtomicBool::new(true));
    let f = flag.clone();
    let m = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Mute(f.clone()))).await;
    let m_url = m.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&r_url, &m_url], &y, true, true).await;
    let (_, k) = my_key(&rt).await;
    until("the record was refused three times", || async { written.load(SeqCst) >= 3 }).await;
    looked(&rt, 3).await;
    flag.store(false, SeqCst);
    until("the relay counted out gets the record", || async { records_on(&m_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    rt.shutdown().await;
}

/// The fifth re-review of the branch, 4: an owed relay that answers
/// without the record while this device is to be confirmed (nothing may
/// be written) waits its turn, it is not asked at every look.
#[tokio::test]
async fn an_owed_relay_without_the_record_is_not_asked_at_every_look_while_to_be_confirmed() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let rt = start_in(dir.path(), &secrets, &[&a_url, &m_url], &y, true).await;
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that answered", || async { records_on(&a_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    until("the debt is kept", || async { owed_of(&rt).await == vec![name_of(&m_url)] }).await;
    // Another device's generation 2 on the relay that answered.
    put(&a_url, &record(&y, &content(&fresh_key(), 2), nostr::types::Timestamp::now().as_secs() + 5)).await;
    until("to be confirmed", || async { matches!(rt.pq_state().await.unwrap(), PqState::NeedsConfirm { .. }) }).await;
    rt.pq.set_gaps(Duration::from_secs(60), Duration::from_secs(60), Duration::from_millis(900));
    rt.pq.owed_turns.lock().unwrap().insert(name_of(&m_url), (std::time::Instant::now(), Duration::from_secs(30), false));
    mute.store(false, SeqCst);
    looked(&rt, 3).await;
    let q = rt.pq.questions.load(SeqCst);
    looked(&rt, 20).await;
    let made = rt.pq.questions.load(SeqCst) - q;
    assert!(made <= 1, "{made} questions over twenty looks");
    assert_eq!(owed_of(&rt).await, vec![name_of(&m_url)], "still owed: nothing was written");
    rt.shutdown().await;
}

/// The fifth re-review of the branch, 6: a device restored from an old
/// backup signed generation 1 after the account moved to 2, and one home
/// relay keeps that as the newest record of the account. The check of the
/// day of the device of generation 2 sees it relay by relay and writes
/// its record there again, signed after it.
#[tokio::test]
async fn a_relay_whose_newest_record_is_an_older_generation_gets_mine_again() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let b = messenger_testkit::local_relay().await;
    let b_url = b.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    for url in [&a_url, &b_url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    rt.identity().pq_install([9u8; 32], 2).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let me = pk(&y);
    let (g, k) = my_key(&rt).await;
    assert_eq!(g, 2);
    for url in [&a_url, &b_url] {
        until("the record on both relays", || async { records_on(url, &me).await == vec![(2, k.clone())] }).await;
    }
    until("ready", || async { state_is(&rt, PqState::Ready).await }).await;
    let old = fresh_key();
    put(&b_url, &record(&y, &content(&old, 1), nostr::types::Timestamp::now().as_secs() + 5)).await;
    assert_eq!(records_on(&b_url, &me).await, vec![(1, old)]);
    // The check of the day is due.
    day_passed(&rt).await;
    until("mine again on the relay that kept the old one", || async { records_on(&b_url, &me).await == vec![(2, k.clone())] }).await;
    assert_eq!(records_on(&a_url, &me).await, vec![(2, k.clone())]);
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Ready);
    rt.shutdown().await;
}

/// The fifth re-review of the branch, 7: the relays counted out that
/// answer again are asked together before a decision of the person, one
/// question for them all.
#[tokio::test]
async fn the_relays_counted_out_are_asked_together() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let flag = Arc::new(AtomicBool::new(true));
    let (f1, f2) = (flag.clone(), flag.clone());
    let m1 = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Mute(f1.clone()))).await;
    let m1_url = m1.url().await.as_str_without_trailing_slash().to_string();
    let m2 = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Mute(f2.clone()))).await;
    let m2_url = m2.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let (_dir, rt) = on(&[&a_url, &m1_url, &m2_url], &y, true).await;
    let silent = [name_of(&m1_url), name_of(&m2_url)];
    until("both silent relays are counted out", || async {
        let s = rt.pq.standings.lock().unwrap();
        silent.iter().all(|u| s.get(u).is_some_and(|s| s.out))
    })
    .await;
    rt.pq.set_gaps(Duration::from_secs(600), Duration::from_secs(600), Duration::from_millis(900));
    for s in rt.pq.standings.lock().unwrap().values_mut() {
        s.gap = Duration::from_secs(600);
        s.next = std::time::Instant::now() + Duration::from_secs(600);
        s.down = false;
    }
    flag.store(false, SeqCst);
    let keys = rt.session_keys().await.unwrap();
    let q = rt.pq.questions.load(SeqCst);
    rt.pq.ask_counted_out(&keys, &pk(&y), true).await;
    assert_eq!(rt.pq.questions.load(SeqCst) - q, 1, "one question for both");
    let back = silent.iter().all(|u| !rt.pq.standings.lock().unwrap().contains_key(u));
    assert!(back, "both answered");
    rt.shutdown().await;
}

/// The sixth re-review of the branch, 1: with a read-only home relay
/// (it never holds the record), two checks of the day sign no second
/// record and queue nothing: the record is held where it can be.
#[tokio::test]
async fn two_daily_checks_with_a_read_only_relay_sign_no_second_record() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let r = messenger_testkit::local_relay().await;
    let r_url = r.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    for url in [&a_url, &r_url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    sqlx::query("UPDATE msg_relays SET write = 0 WHERE url LIKE ?").bind(format!("{r_url}%")).execute(rt.store().pool()).await.unwrap();
    rt.relays().reload().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    rt.identity().pq_install([9u8; 32], 1).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let me = pk(&y);
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that takes it", || async { records_on(&a_url, &me).await == vec![(1, k.clone())] }).await;
    until("ready", || async { state_is(&rt, PqState::Ready).await }).await;
    let signed = settings::get(rt.store(), KEY_RECORD).await.unwrap();
    for day in 1..=2 {
        day_passed(&rt).await;
        until("the check of the day ran", || async { settings::get(rt.store(), KEY_CHECKED).await.unwrap().is_some() }).await;
        looked(&rt, 5).await;
        assert_eq!(settings::get(rt.store(), KEY_RECORD).await.unwrap(), signed, "day {day}: no record signed anew");
    }
    rt.shutdown().await;
}

/// The sixth re-review of the branch, 2: a home relay that answers and
/// refuses the kind of the record by its policy (`OK false restricted:`)
/// is owed it no more after three outright refusals, and is not written
/// to again in the session.
#[tokio::test]
async fn a_relay_that_refuses_the_record_outright_leaves_the_debt() {
    let written = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w = written.clone();
    let r = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().write_policy(CountWrites { refusing: true, written: w.clone() })).await;
    let r_url = r.url().await.as_str_without_trailing_slash().to_string();
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&a_url, &r_url, &m_url], &y, true, true).await;
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that took it", || async { records_on(&a_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    until("the refusing relay is owed the record", || async { owed_of(&rt).await.contains(&name_of(&r_url)) }).await;
    until("it leaves the debt after its refusals", || async { !owed_of(&rt).await.contains(&name_of(&r_url)) }).await;
    assert_eq!(written.load(SeqCst), 3, "three refusals");
    assert!(owed_of(&rt).await.contains(&name_of(&m_url)), "the silent one stays owed");
    looked(&rt, 10).await;
    assert_eq!(written.load(SeqCst), 3, "not written to again");
    mute.store(false, SeqCst);
    rt.shutdown().await;
}

/// The sixth re-review of the branch, 3: one rule of «holds my record»
/// for the daily check and the relays asked apart.
#[test]
fn a_relay_holds_my_record_when_its_newest_is_mine_or_newer() {
    let y = Keys::generate();
    let key = fresh_key();
    let mine = Mine { generation: 2, key: key.clone() };
    let at = nostr::types::Timestamp::now().as_secs();
    let current = record(&y, &content(&key, 2), at);
    let stale = record(&y, &content(&fresh_key(), 1), at + 5);
    let newer = record(&y, &content(&fresh_key(), 3), at - 5);
    let events = vec![current.clone(), stale.clone(), newer.clone()];
    let by = |ids: &[&Event]| HashMap::from([("ws://r".to_string(), ids.iter().map(|e| e.id.to_hex()).collect::<Vec<_>>())]);
    assert!(holds(&events, &by(&[&current]), "ws://r", &mine), "mine");
    assert!(!holds(&events, &by(&[&current, &stale]), "ws://r", &mine), "an older generation dated later");
    assert!(holds(&events, &by(&[&newer]), "ws://r", &mine), "a newer generation");
    assert!(!holds(&events, &by(&[]), "ws://r", &mine), "none");
    assert!(!holds(&events, &by(&[&current]), "ws://other", &mine), "another relay");
}

/// The sixth re-review of the branch, 5, and the seventh, 4.2: an event
/// of my record a build before left stuck on its way out (an older one,
/// the same fingerprint) does not keep the record signed after a restored
/// device's older generation from being written: the relay gets mine
/// again, relay by relay, and the stuck one is given up for it.
#[tokio::test]
async fn a_stuck_older_event_of_my_record_does_not_hold_back_the_one_signed_later() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let b = messenger_testkit::local_relay().await;
    let b_url = b.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    for url in [&a_url, &b_url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    rt.identity().pq_install([9u8; 32], 2).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let me = pk(&y);
    let (_, k) = my_key(&rt).await;
    for url in [&a_url, &b_url] {
        until("the record on both relays", || async { records_on(url, &me).await == vec![(2, k.clone())] }).await;
    }
    until("ready", || async { state_is(&rt, PqState::Ready).await }).await;
    // The event of the record stuck in the outbox: failed, its next try
    // far away.
    let stored: serde_json::Value = serde_json::from_str(&settings::get(rt.store(), KEY_RECORD).await.unwrap().unwrap()).unwrap();
    let fp = stored["fp"].as_str().unwrap().to_string();
    let event: WireEvent = serde_json::from_value(stored["event"].clone()).unwrap();
    messenger_store::outbox::enqueue(rt.store(), "stuck-record", &Outbound::PublishOwn { event }, now(), None).await.unwrap();
    messenger_store::outbox::mark_failed(rt.store(), "stuck-record", "stuck", now() + 86_400, false).await.unwrap();
    settings::set(rt.store(), KEY_PUBLISHED, &format!("{fp}|stuck-record")).await.unwrap();
    // A restored device's generation 1, dated later, on one relay.
    let old = fresh_key();
    put(&b_url, &record(&y, &content(&old, 1), nostr::types::Timestamp::now().as_secs() + 5)).await;
    assert_eq!(records_on(&b_url, &me).await, vec![(1, old)]);
    day_passed(&rt).await;
    until("mine again on the relay that kept the old one", || async { records_on(&b_url, &me).await == vec![(2, k.clone())] }).await;
    let stuck = messenger_store::outbox::get(rt.store(), "stuck-record").await.unwrap().unwrap();
    assert_eq!(stuck.state, "abandoned", "the stuck one given up for it");
    rt.shutdown().await;
}

/// The sixth re-review of the branch, 6: a question about my record
/// that ends without an answer after a later one got the whole answer is
/// late: it does not make the next question wait a gap.
#[tokio::test]
async fn a_late_unanswered_question_does_not_undo_a_whole_answer() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let (_dir, rt) = on(&[&a_url], &y, true).await;
    let me = pk(&y);
    let before = rt.pq.questions.load(SeqCst);
    assert!(rt.pq.ask_home(&me).await.unwrap().whole);
    rt.pq.unanswered(&me, Some(before));
    assert!(!rt.pq.unanswered_lately(&me), "the late miss is let go");
    // A miss of a question put after the whole answer counts.
    rt.pq.unanswered(&me, Some(rt.pq.questions.load(SeqCst)));
    assert!(rt.pq.unanswered_lately(&me));
    rt.shutdown().await;
}

/// Refuses the key records written to it while `on`, counting them, in
/// the words of `prefix` and `message`; takes them after.
#[derive(Debug)]
struct Refuses {
    on: Arc<AtomicBool>,
    prefix: &'static str,
    message: &'static str,
    written: Arc<std::sync::atomic::AtomicUsize>,
}
impl nostr_sdk::local_relay::WritePolicy for Refuses {
    fn admit_event<'a>(
        &'a self,
        event: &'a Event,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::WritePolicyResult> + Send + 'a>> {
        let record = event.kind.as_u16() == KIND_PQ_KEY;
        if record {
            self.written.fetch_add(1, SeqCst);
        }
        let refuse = record && self.on.load(SeqCst);
        Box::pin(async move {
            if refuse {
                let prefix = nostr::message::MachineReadablePrefix::parse(&format!("{}: ", self.prefix)).unwrap();
                nostr_sdk::local_relay::WritePolicyResult::reject(prefix, self.message)
            } else {
                nostr_sdk::local_relay::WritePolicyResult::Accept
            }
        })
    }
}

/// A relay with [`Refuses`] on, and the switch and the count.
async fn refusing_relay(prefix: &'static str, message: &'static str) -> (nostr_sdk::local_relay::LocalRelay, String, Arc<AtomicBool>, Arc<std::sync::atomic::AtomicUsize>) {
    let on = Arc::new(AtomicBool::new(true));
    let written = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (o, w) = (on.clone(), written.clone());
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().write_policy(Refuses { on: o.clone(), prefix, message, written: w.clone() })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    (relay, url, on, written)
}

/// The seventh re-review of the branch, 2.1: the only home relay that
/// answered may not be written to, the one that can take the record is
/// counted out: the record is not «held by all» of nobody — the relay
/// counted out is owed it and gets it once it answers.
#[tokio::test]
async fn a_counted_out_relay_is_owed_the_record_when_none_that_answered_can_take_it() {
    let r = messenger_testkit::local_relay().await;
    let r_url = r.url().await.as_str_without_trailing_slash().to_string();
    let flag = Arc::new(AtomicBool::new(true));
    let f = flag.clone();
    let w = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Mute(f.clone()))).await;
    let w_url = w.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    for url in [&r_url, &w_url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    sqlx::query("UPDATE msg_relays SET write = 0 WHERE url LIKE ?").bind(format!("{r_url}%")).execute(rt.store().pool()).await.unwrap();
    rt.relays().reload().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    rt.identity().pq_install([9u8; 32], 1).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let (_, k) = my_key(&rt).await;
    until("the relay that can take it is counted out", || async { rt.pq.standings.lock().unwrap().get(&name_of(&w_url)).is_some_and(|s| s.out) }).await;
    until("it is owed the record", || async { owed_of(&rt).await == vec![name_of(&w_url)] }).await;
    flag.store(false, SeqCst);
    until("it gets the record once it answers", || async { records_on(&w_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    rt.shutdown().await;
}

/// The seventh re-review of the branch, 4.2: both home relays answer and
/// one does not take the record (busy now): it is owed it, rather than
/// the debt wiped by the other's acceptance, and gets it later.
#[tokio::test]
async fn a_relay_that_answered_and_did_not_take_the_record_is_owed_it() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let (_d, d_url, busy, _) = refusing_relay("error", "busy now").await;
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&a_url, &d_url], &y, true, true).await;
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that took it", || async { records_on(&a_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    until("the busy one is owed it", || async { owed_of(&rt).await == vec![name_of(&d_url)] }).await;
    busy.store(false, SeqCst);
    until("it gets the record", || async { records_on(&d_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    until("and is owed it no more", || async { owed_of(&rt).await.is_empty() }).await;
    rt.shutdown().await;
}

/// The seventh re-review of the branch, 1.1: `invalid:` (`created_at too
/// late`, as vrelay says while the clocks differ) is no refusal for good:
/// the relay stays owed the record past three of them.
#[tokio::test]
async fn a_relay_that_finds_the_record_too_late_stays_owed_it() {
    let (_i, i_url, _, written) = refusing_relay("invalid", "created_at too late").await;
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&a_url, &i_url, &m_url], &y, true, true).await;
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that took it", || async { records_on(&a_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    until("written four times", || async { written.load(SeqCst) >= 4 }).await;
    assert!(owed_of(&rt).await.contains(&name_of(&i_url)), "still owed");
    mute.store(false, SeqCst);
    rt.shutdown().await;
}

/// The seventh re-review of the branch, 2.2: a relay owed the record and
/// turned off by the person stays owed it; turned on again, it gets it.
#[tokio::test]
async fn a_relay_turned_off_while_owed_gets_the_record_once_on_again() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&a_url, &m_url], &y, true, true).await;
    let (_, k) = my_key(&rt).await;
    until("the silent relay is owed the record", || async { owed_of(&rt).await == vec![name_of(&m_url)] }).await;
    let port = m_url.rsplit(':').next().unwrap().to_string();
    let row = rt.relays().list().await.unwrap().into_iter().find(|r| r.url.contains(&port)).expect("the row of the mute relay");
    rt.relays().set_enabled(&row.url, false).await.unwrap();
    until("the relay left the pool", || async { rt.relays().pool().await.status().await.relays.len() == 1 }).await;
    looked(&rt, 5).await;
    assert_eq!(owed_of(&rt).await, vec![name_of(&m_url)], "still owed while off");
    mute.store(false, SeqCst);
    rt.relays().set_enabled(&row.url, true).await.unwrap();
    until("it gets the record once on again", || async { records_on(&m_url, &pk(&y)).await == vec![(1, k.clone())] }).await;
    rt.shutdown().await;
}

/// The seventh re-review of the branch, 2.3: a relay that refused one
/// record outright three times is judged and owed the record made anew
/// after a reset: its refusals were of the other one.
#[tokio::test]
async fn a_relay_that_refused_one_record_is_owed_the_record_made_anew() {
    let (_r, r_url, _, written) = refusing_relay("restricted", "no key records here").await;
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, rt) = on_with(&[&a_url, &r_url, &m_url], &y, true, true).await;
    until("the refusing relay is owed the record", || async { owed_of(&rt).await.contains(&name_of(&r_url)) }).await;
    until("it leaves the debt after its refusals", || async { !owed_of(&rt).await.contains(&name_of(&r_url)) }).await;
    assert_eq!(written.load(SeqCst), 3);
    rt.identity().pq_reset().await.unwrap();
    rt.pq.wake();
    let (g, k2) = my_key(&rt).await;
    assert_eq!(g, 2);
    until("the record made anew on the relay that takes it", || async { records_on(&a_url, &pk(&y)).await == vec![(2, k2.clone())] }).await;
    until("the refusing relay is owed the new one", || async { owed_of(&rt).await.contains(&name_of(&r_url)) }).await;
    assert!(written.load(SeqCst) > 3, "written the new one");
    mute.store(false, SeqCst);
    rt.shutdown().await;
}

/// The seventh re-review of the branch, 4.4: a relay that refused my
/// record outright three times is not written to again by the check of
/// the day, which writes it again to the relay that lacks it.
#[tokio::test]
async fn the_check_of_the_day_does_not_write_to_a_relay_that_refuses_the_record() {
    let (_r, r_url, _, written) = refusing_relay("restricted", "no key records here").await;
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    for url in [&a_url, &r_url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    rt.identity().pq_install([9u8; 32], 2).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let me = pk(&y);
    let (_, k) = my_key(&rt).await;
    until("the record on the relay that takes it", || async { records_on(&a_url, &me).await == vec![(2, k.clone())] }).await;
    until("the refusing relay leaves the debt", || async { written.load(SeqCst) >= 3 && owed_of(&rt).await.is_empty() }).await;
    assert_eq!(written.load(SeqCst), 3);
    // A restored device's generation 1, dated later, on the relay that
    // takes it; the check of the day is due.
    put(&a_url, &record(&y, &content(&fresh_key(), 1), nostr::types::Timestamp::now().as_secs() + 5)).await;
    day_passed(&rt).await;
    until("mine again on the relay that takes it", || async { records_on(&a_url, &me).await == vec![(2, k.clone())] }).await;
    looked(&rt, 5).await;
    assert_eq!(written.load(SeqCst), 3, "not written to the relay that refuses it");
    rt.shutdown().await;
}

/// The seventh re-review of the branch, 4.1: the check of the day comes
/// by a mark of its own, though the record is confirmed all the time (the
/// live subscription to it): a home relay added later gets the record.
#[tokio::test]
async fn the_check_of_the_day_comes_though_the_record_is_confirmed_all_the_time() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let b = messenger_testkit::local_relay().await;
    let b_url = b.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let me = pk(&y);
    let (_dir, rt) = on_with(&[&a_url], &y, true, true).await;
    let (_, k) = my_key(&rt).await;
    until("the record on the relay", || async { records_on(&a_url, &me).await == vec![(1, k.clone())] }).await;
    until("ready", || async { state_is(&rt, PqState::Ready).await }).await;
    rt.relays().add_user(&b_url, None).await.unwrap();
    until("both connected", || async { rt.relays().pool().await.connected_in(&Scope::Own).await == 2 }).await;
    looked(&rt, 5).await;
    assert!(records_on(&b_url, &me).await.is_empty(), "not before the check of the day");
    let row = pq_keys::get(rt.store(), me.as_hex()).await.unwrap().unwrap();
    assert!(row.confirmed_at >= now() - FRESH_SECS, "confirmed lately");
    day_passed(&rt).await;
    until("the relay added gets the record", || async { records_on(&b_url, &me).await == vec![(1, k.clone())] }).await;
    rt.shutdown().await;
}

/// The seventh re-review of the branch, 3.6: a record of mine signed
/// long ago (the relays kept it a year and more) is signed again with
/// today's date before it goes to a relay new to the home set, which may
/// refuse one so old.
#[tokio::test]
async fn a_record_signed_long_ago_is_signed_again_for_a_new_relay() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let n = messenger_testkit::local_relay().await;
    let n_url = n.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let me = pk(&y);
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    for url in [&a_url, &n_url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    rt.identity().pq_install([9u8; 32], 1).await.unwrap();
    let (_, k) = my_key(&rt).await;
    let long_ago = nostr::types::Timestamp::now().as_secs() - 400 * 24 * 3600;
    put(&a_url, &record(&y, &content(&k, 1), long_ago)).await;
    assert!(rt.refresh_signer().await.unwrap());
    until("the record on the new relay", || async { records_on(&n_url, &me).await == vec![(1, k.clone())] }).await;
    let pool = pool_on(&n_url).await;
    let found = pool.fetch(&filters::pq_keys(std::slice::from_ref(&me)), &Scope::Own, Duration::from_secs(3)).await.unwrap();
    pool.shutdown().await;
    let at = found[0]["created_at"].as_i64().unwrap();
    assert!(at >= now() - FRESH_SECS, "signed again with today's date, not {at}");
    rt.shutdown().await;
}

/// Answers a key record older than the one it holds of the account as
/// vrelay does (`OK false replaced: have newer event`;
/// services/relay/crates/vrelay-policy/src/words.rs), not with the
/// `error:` of the local relay.
#[derive(Debug, Default)]
struct Newest(std::sync::Mutex<HashMap<String, u64>>);
impl nostr_sdk::local_relay::WritePolicy for Newest {
    fn admit_event<'a>(
        &'a self,
        event: &'a Event,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::WritePolicyResult> + Send + 'a>> {
        let older = event.kind.as_u16() == KIND_PQ_KEY && {
            let mut newest = self.0.lock().unwrap();
            let at = event.created_at.as_secs();
            let held = newest.entry(event.pubkey.to_hex()).or_insert(0);
            let older = at < *held;
            if !older {
                *held = at;
            }
            older
        };
        Box::pin(async move {
            if older {
                let prefix = nostr::message::MachineReadablePrefix::parse("replaced: ").unwrap();
                nostr_sdk::local_relay::WritePolicyResult::reject(prefix, "have newer event")
            } else {
                nostr_sdk::local_relay::WritePolicyResult::Accept
            }
        })
    }
}

/// The seventh re-review of the branch, 4.3: through a relay that
/// answers `replaced:` as vrelay does, the record of generation 2 goes
/// out, and over a restored device's generation 1 dated later it is
/// written again, signed after it — never an older date the relay
/// refuses.
#[tokio::test]
async fn a_relay_that_answers_replaced_gets_mine_signed_after_its_newest() {
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let b = messenger_testkit::local_relay_with(|| nostr_sdk::local_relay::LocalRelay::builder().write_policy(Newest::default())).await;
    let b_url = b.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    for url in [&a_url, &b_url] {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    rt.identity().pq_install([9u8; 32], 2).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let me = pk(&y);
    let (_, k) = my_key(&rt).await;
    for url in [&a_url, &b_url] {
        until("the record on both relays", || async { records_on(url, &me).await == vec![(2, k.clone())] }).await;
    }
    until("ready", || async { state_is(&rt, PqState::Ready).await }).await;
    put(&b_url, &record(&y, &content(&fresh_key(), 1), nostr::types::Timestamp::now().as_secs() + 5)).await;
    day_passed(&rt).await;
    until("mine again on the relay that answers replaced", || async { records_on(&b_url, &me).await == vec![(2, k.clone())] }).await;
    until("owed nothing", || async { owed_of(&rt).await.is_empty() }).await;
    rt.shutdown().await;
}

/// Task 5б on the rules of the home relays (the merge with presence): the
/// form of a share of a Recovery Key (`peer_note_hybrid` with the wait)
/// says «no record» only when every home relay answered to its end. One
/// home relay silent is a transport error, never «NIP-44» — the share is
/// `trustee_key_unknown` and does not leave; a record the other relay
/// brings is taken all the same.
#[tokio::test]
async fn a_persons_record_is_none_only_when_every_home_relay_answered() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    let (y, boris, cid) = (Keys::generate(), Keys::generate(), Keys::generate());
    put(&a_url, &record(&boris, &content(&fresh_key(), 1), 1_000)).await;
    let (_dir, rt) = on(&[&a_url, &m_url], &y, false).await;
    mute.store(true, SeqCst);
    let silent = rt.peer_note_hybrid(&pk(&cid), true).await;
    assert!(matches!(silent, Err(MessengerError::Transport(_))), "{silent:?}");
    assert!(rt.peer_note_hybrid(&pk(&boris), true).await.unwrap(), "a record brought is taken");
    mute.store(false, SeqCst);
    until("«no record» once every home relay answers", || async { matches!(rt.peer_note_hybrid(&pk(&cid), true).await, Ok(false)) }).await;
    rt.shutdown().await;
}
