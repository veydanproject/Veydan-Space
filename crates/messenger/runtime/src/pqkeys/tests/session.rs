// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The form of this device through a real session on the local relay of
//! the testkit (the second review of task 5б of internal/pq-plan.md): what
//! a device does in its first seconds, before and after its relays said
//! whether its account has a key record.

use super::*;

/// The form of `rt`'s device, looked at every 5 ms for `for_how_long`,
/// one entry for each change.
async fn forms_seen(rt: &MessengerRuntime, for_how_long: Duration) -> Vec<&'static str> {
    let mut seen: Vec<&'static str> = Vec::new();
    let end = tokio::time::Instant::now() + for_how_long;
    while tokio::time::Instant::now() < end {
        let now = rt.presence().own_form_slot().get().map_or("none", |f| f.word());
        if seen.last() != Some(&now) {
            seen.push(now);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    seen
}

/// Whether a form seen was classical.
fn ever_classical(seen: &[&str]) -> bool {
    seen.contains(&"classical")
}

/// A protected account `y` on the relay `url`: a device of it turned the
/// protection on and its record is there.
async fn protected_on(url: &str) -> (Keys, tempfile::TempDir, MessengerRuntime) {
    let y = Keys::generate();
    let (dir, holder) = device(url, &y.secret_key().to_bech32().unwrap()).await;
    assert_eq!(holder.pq_enable().await.unwrap().state, PqState::Ready);
    for _ in 0..50 {
        if !records_on(url, &pk(&y)).await.is_empty() {
            return (y, dir, holder);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the record of the protected account never reached the relay");
}

/// The second review, finding 3: what the relays told of the record of
/// one identity is not what they told of the next one signed in to the
/// same process. X, without the protection, hears «no record»; Y, whose
/// account is protected, is then imported without a restart: its device
/// asks anew and is never classical, and ends «waits» (to be confirmed).
#[tokio::test]
async fn a_second_identity_in_one_process_asks_anew() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (y, _holder_dir, holder) = protected_on(&url).await;

    let x = Keys::generate();
    let (_dir, rt) = device(&url, &x.secret_key().to_bech32().unwrap()).await;
    let mut classical = false;
    for _ in 0..100 {
        if rt.presence().own_form_slot().get().is_some_and(|f| f.word() == "classical") {
            classical = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(classical, "X: the relays answered «no record»");

    rt.identity().delete().await.unwrap();
    rt.refresh_signer().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    // The relays stay; whose servers to use is chosen again after the wipe.
    let _ = rt.relays().add_user(&url, None).await;
    rt.servers_use_own().await.unwrap();
    rt.refresh_signer().await.unwrap();
    assert_eq!(rt.session_pubkey().await, Some(pk(&y)));
    let seen = forms_seen(&rt, Duration::from_secs(4)).await;
    assert!(!ever_classical(&seen), "Y was never classical here: {seen:?}");
    assert_eq!(rt.presence().own_form_slot().get().unwrap().word(), "waits", "{seen:?}");
    for rt in [&rt, &holder] {
        rt.shutdown().await;
    }
}

/// A relay that takes `DELAY` over every question for key records (a
/// lookup of one, a subscription) once `slow` is on, past the patience of
/// a question; everything else it answers at once.
#[derive(Debug)]
struct SlowLookups(Arc<std::sync::atomic::AtomicBool>);
const DELAY: Duration = Duration::from_secs(3);
impl nostr_sdk::local_relay::QueryPolicy for SlowLookups {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let pq = filter.kinds.as_ref().is_some_and(|k| k.contains(&Kind::from(KIND_PQ_KEY)));
        let slow = pq && self.0.load(SeqCst);
        Box::pin(async move {
            if slow {
                tokio::time::sleep(DELAY).await;
            }
            nostr_sdk::local_relay::QueryPolicyResult::Accept
        })
    }
}

/// The second review, findings 4 and A: a fresh device of a protected
/// account whose ingress is busy at the start (held here, as a catch-up
/// holds it). The live subscription of key records brings the record onto
/// the lane, where it waits, and the end of the stored events is noted
/// when it arrives; the direct question for the record goes unanswered
/// (the relay is slow with it). «Answered» is never «no record» for my own
/// account: the device is never classical while the record waits, and
/// «waits» once the ingress took it.
#[tokio::test]
async fn a_fresh_device_of_a_protected_account_is_never_classical() {
    let slow = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let policy = slow.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(SlowLookups(policy.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (y, _holder_dir, holder) = protected_on(&url).await;
    slow.store(true, SeqCst);
    let me = pk(&y);
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.relays().add_user(&url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let ingress = rt.archive.session_ingress().expect("the ingress of the session");
    let held = ingress.hold().await;
    until("the subscription that names my account was answered", || rt.pq.answered(&me, None)).await;
    assert!(pq_keys::get(&rt.pq.store, me.as_hex()).await.unwrap().is_none(), "the record waits on the lane");
    let seen = forms_seen(&rt, Duration::from_secs(1)).await;
    assert!(!ever_classical(&seen), "never classical while the record waits: {seen:?}");
    assert!(!rt.pq.own_classical(&me).await, "answered is no «none» for my own account");
    drop(held);
    until("the record was taken", || async { pq_keys::get(&rt.pq.store, me.as_hex()).await.unwrap().is_some() }).await;
    until("the device waits to be confirmed", || async { rt.presence().own_form_slot().get().is_some_and(|f| f.word() == "waits") }).await;
    for rt in [&rt, &holder] {
        rt.shutdown().await;
    }
}

/// The second review, H: what a relay told of the record of one account
/// counts for that account alone. A straggler of the session of X (a
/// record of X applied, a question for X answered after the switch)
/// leaves Y's device asking.
#[tokio::test]
async fn what_was_told_of_one_account_is_not_told_of_another() {
    let (_dir, rt) = offline().await;
    let x = Keys::generate();
    let y = Keys::generate();
    let e = record(&x, &content(&fresh_key(), 1), 1_000);
    rt.pq.apply_record(&pk(&x), &e.id.to_hex(), 1_000, &e.content, &pk(&x)).await.unwrap();
    assert!(rt.pq.answered_now(&pk(&x)));
    assert_eq!(rt.pq.own_fact(&pk(&x)).await, OwnFact::Seen);
    assert!(!rt.pq.answered_now(&pk(&y)), "told of X, not of Y");
    assert_eq!(rt.pq.own_fact(&pk(&y)).await, OwnFact::Unknown, "told of X, not of Y");
}

/// The second review, B: a fresh device of a protected account on two
/// home relays, one of which lacks the record and answers at once while
/// the other holds it and is slow. An empty answer of one relay is no
/// «no record» while another connected home relay has not answered: the
/// device is never classical, and «waits» once the slow one brought the
/// record.
#[tokio::test]
async fn an_empty_answer_of_one_relay_is_not_the_answer_of_the_home_set() {
    let empty = messenger_testkit::local_relay().await;
    let empty_url = empty.url().await.as_str_without_trailing_slash().to_string();
    let slow = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let policy = slow.clone();
    let holding = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(SlowLookups(policy.clone()))).await;
    let holding_url = holding.url().await.as_str_without_trailing_slash().to_string();
    let (y, _holder_dir, holder) = protected_on(&holding_url).await;
    assert!(records_on(&empty_url, &pk(&y)).await.is_empty());
    slow.store(true, SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.relays().add_user(&empty_url, None).await.unwrap();
    rt.relays().add_user(&holding_url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let seen = forms_seen(&rt, DELAY + Duration::from_secs(2)).await;
    assert!(!ever_classical(&seen), "never classical: {seen:?}");
    until("the device waits to be confirmed", || async { rt.presence().own_form_slot().get().is_some_and(|f| f.word() == "waits") }).await;
    for rt in [&rt, &holder] {
        rt.shutdown().await;
    }
}

/// A relay that refuses every question for key records (a kind it does
/// not serve, `CLOSED blocked:`) once `refusing` is on.
#[derive(Debug)]
struct Refusing(Arc<std::sync::atomic::AtomicBool>);
impl nostr_sdk::local_relay::QueryPolicy for Refusing {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let pq = filter.kinds.as_ref().is_some_and(|k| k.contains(&Kind::from(KIND_PQ_KEY)));
        let refuse = pq && self.0.load(SeqCst);
        Box::pin(async move {
            if refuse {
                nostr_sdk::local_relay::QueryPolicyResult::Reject {
                    prefix: nostr::message::MachineReadablePrefix::Blocked,
                    message: "kind not served".into(),
                }
            } else {
                nostr_sdk::local_relay::QueryPolicyResult::Accept
            }
        })
    }
}

/// The second review, C: an account without the protection whose home
/// relay refuses every question for key records. A fresh device asks,
/// and after the bound (two questions refused) goes classical, as an
/// account without the protection always was.
#[tokio::test]
async fn a_fresh_device_behind_a_relay_that_refuses_the_question_goes_classical() {
    let refusing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let policy = refusing.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Refusing(policy.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let x = Keys::generate();
    let (_dir, rt) = device(&url, &x.secret_key().to_bech32().unwrap()).await;
    until("the device went classical", || async { rt.presence().own_form_slot().get().is_some_and(|f| f.word() == "classical") }).await;
    assert_eq!(rt.pq_status().await.unwrap().own_sync, "classical");
    rt.shutdown().await;
}

/// The second review, C: a device that heard «no record» of its account
/// in a session of before starts classical at once in the next one, even
/// behind a relay that now refuses the question, and goes «waits» when a
/// record of the account comes.
#[tokio::test]
async fn a_device_that_heard_no_record_before_starts_classical() {
    let refusing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let policy = refusing.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Refusing(policy.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let x = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let config = || MessengerConfig::new(dir.path().join("messenger"));
    let rt = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    rt.relays().add_user(&url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&x.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    until("the relay said «no record»", || async { rt.presence().own_form_slot().get().is_some_and(|f| f.word() == "classical") }).await;
    rt.shutdown().await;
    drop(rt);

    refusing.store(true, SeqCst);
    // The session of the account starts with the runtime.
    let rt = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    rt.refresh_signer().await.unwrap();
    assert_eq!(rt.session_pubkey().await, Some(pk(&x)));
    let seen = forms_seen(&rt, Duration::from_millis(600)).await;
    assert_eq!(seen, vec!["classical"], "classical from the start: {seen:?}");
    // A record of the account comes (the protection turned on elsewhere).
    let e = record(&x, &content(&fresh_key(), 1), now() as u64);
    rt.pq.apply_record(&pk(&x), &e.id.to_hex(), e.created_at.as_secs() as i64, &e.content, &pk(&x)).await.unwrap();
    until("the device waits to be confirmed", || async { rt.presence().own_form_slot().get().is_some_and(|f| f.word() == "waits") }).await;
    rt.shutdown().await;
}

/// Two home relays: a fast one without any record of `y`, and a slow one
/// (every question for key records past the patience) that holds the
/// account's record of generation 2. The device of `y` on both, its
/// session not started; `slow` is on.
async fn fast_empty_and_slow_with_generation_2() -> (Keys, Arc<std::sync::atomic::AtomicBool>, String, String, nostr_sdk::local_relay::LocalRelay, nostr_sdk::local_relay::LocalRelay, tempfile::TempDir, MessengerRuntime) {
    let fast = messenger_testkit::local_relay().await;
    let fast_url = fast.url().await.as_str_without_trailing_slash().to_string();
    let slow = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let policy = slow.clone();
    let holding = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(SlowLookups(policy.clone()))).await;
    let holding_url = holding.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let at = nostr::types::Timestamp::now().as_secs() - 60;
    put(&holding_url, &record(&y, &content(&fresh_key(), 2), at)).await;
    slow.store(true, SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.relays().add_user(&fast_url, None).await.unwrap();
    rt.relays().add_user(&holding_url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    (y, slow, fast_url, holding_url, fast, holding, dir, rt)
}

/// The review of the branch, F3: a secret of generation 1 restored on a
/// device offline, its home relays a fast one without the record and a
/// slow one with the account's record of generation 2. The empty answer
/// of the fast one is not the home set's: nothing of generation 1 is
/// published over the record of generation 2.
#[tokio::test]
async fn a_secret_restored_offline_is_not_published_over_a_newer_record_of_a_slow_relay() {
    let (y, slow, fast_url, holding_url, _fast, _holding, _dir, rt) = fast_empty_and_slow_with_generation_2().await;
    rt.identity().pq_install([9u8; 32], 1).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let me = pk(&y);
    until("the record of generation 2 came", || async { pq_keys::get(&rt.pq.store, me.as_hex()).await.unwrap().is_some_and(|r| r.generation == 2) }).await;
    looked(&rt, 3).await;
    slow.store(false, SeqCst);
    assert!(records_on(&fast_url, &me).await.is_empty(), "nothing published to the fast relay");
    assert_eq!(records_on(&holding_url, &me).await.iter().map(|(g, _)| *g).collect::<Vec<_>>(), vec![2], "generation 2 stands");
    rt.shutdown().await;
}

/// The review of the branch, F3: the same relays, and the protection
/// turned on: the empty answer of the fast relay is no «the account has
/// no record», and nothing is made on it.
#[tokio::test]
async fn the_protection_is_not_turned_on_on_one_relay_s_empty_answer() {
    let (y, slow, fast_url, _holding_url, _fast, _holding, _dir, rt) = fast_empty_and_slow_with_generation_2().await;
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    assert!(rt.pq_enable().await.is_err(), "not decided on one relay's empty answer");
    assert!(rt.identity().pq().await.unwrap().is_none(), "no secret made");
    slow.store(false, SeqCst);
    assert!(records_on(&fast_url, &pk(&y)).await.is_empty());
    rt.shutdown().await;
}

/// The second re-review of the branch, 2: the same with the servers of
/// Veydan, whose relays are the home relays: the session asked them, one
/// answered empty and the other not within the patience, and no pool of
/// one question opened on the relays of the project (where the fast one
/// connects first) decides it instead.
#[tokio::test]
async fn the_protection_is_not_turned_on_on_one_relay_s_empty_answer_with_the_servers_of_veydan() {
    let fast = messenger_testkit::local_relay().await;
    let fast_url = fast.url().await.as_str_without_trailing_slash().to_string();
    let slow = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let policy = slow.clone();
    let holding = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(SlowLookups(policy.clone()))).await;
    let holding_url = holding.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&holding_url).await;
    let y = Keys::generate();
    let at = nostr::types::Timestamp::now().as_secs() - 60;
    put(&holding_url, &record(&y, &content(&fresh_key(), 2), at)).await;
    slow.store(true, SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    crate::servers::use_veydan_on(&rt, &[&fast_url, &door.url]).await;
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    // A pool opened now reaches the holding relay later than the fast one.
    door.set_hold(Duration::from_millis(1_500));
    assert!(rt.pq_enable().await.is_err(), "not decided on one relay's empty answer");
    assert!(rt.identity().pq().await.unwrap().is_none(), "no secret made");
    slow.store(false, SeqCst);
    assert!(records_on(&fast_url, &pk(&y)).await.is_empty());
    rt.shutdown().await;
}

/// The review of the branch, F4: a fresh device of a protected account
/// that holds a classical epoch of its presence already (an old
/// `own.presence` of another device opened, presence turned off and on)
/// is no device that heard «no record»: it asks, and is never classical
/// while the relays have not answered.
#[tokio::test]
async fn a_classical_epoch_of_presence_is_no_answer_about_the_record() {
    let slow = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let policy = slow.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(SlowLookups(policy.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (y, _holder_dir, holder) = protected_on(&url).await;
    slow.store(true, SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.relays().add_user(&url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    settings::set(&rt.pq.store, messenger_dm::own::KEY_PRESENCE_EPOCH, "3").await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let seen = forms_seen(&rt, Duration::from_secs(1)).await;
    assert!(!ever_classical(&seen), "never classical: {seen:?}");
    until("the device waits to be confirmed", || async { rt.presence().own_form_slot().get().is_some_and(|f| f.word() == "waits") }).await;
    for rt in [&rt, &holder] {
        rt.shutdown().await;
    }
}

/// The review of the branch, F2: an account without the protection whose
/// home relay refuses the question. Its device fell back to classical in
/// one session; the next session starts classical at once (and asks
/// behind), not after the bound again.
#[tokio::test]
async fn a_fallback_is_kept_for_the_next_session() {
    let refusing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let policy = refusing.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Refusing(policy.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let x = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let config = || MessengerConfig::new(dir.path().join("messenger"));
    let rt = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    rt.relays().add_user(&url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&x.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    until("the device fell back", || async { rt.presence().own_form_slot().get().is_some_and(|f| f.word() == "classical") }).await;
    rt.shutdown().await;
    drop(rt);

    let rt = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    rt.refresh_signer().await.unwrap();
    assert_eq!(rt.session_pubkey().await, Some(pk(&x)));
    let seen = forms_seen(&rt, Duration::from_millis(600)).await;
    assert_eq!(seen, vec!["classical"], "classical from the start: {seen:?}");
    rt.shutdown().await;
}

/// The review of the branch, F11: before a session read the form of this
/// device, its slot is empty, and an empty slot asks: no presence of
/// mine is beaten, no focus key is made.
#[tokio::test]
async fn an_empty_form_slot_asks() {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    assert!(rt.presence().own_form_slot().get().is_none());
    assert!(rt.presence().presence_form().await.unwrap().is_none(), "no presence of mine before the form is known");
    rt.shutdown().await;
}

/// The second re-review of the branch, 9: the form of a session is not
/// the next one's: the slot is empty once the session stopped (and asks,
/// F11) until the next session read its own.
#[tokio::test]
async fn the_form_of_a_session_goes_with_it() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let x = Keys::generate();
    let (_dir, rt) = device(&url, &x.secret_key().to_bech32().unwrap()).await;
    until("the session read its form", || async { rt.presence().own_form_slot().get().is_some() }).await;
    rt.identity().delete().await.unwrap();
    rt.refresh_signer().await.unwrap();
    assert!(rt.session_pubkey().await.is_none(), "no session");
    assert!(rt.presence().own_form_slot().get().is_none(), "the form went with the session");
    rt.shutdown().await;
}
