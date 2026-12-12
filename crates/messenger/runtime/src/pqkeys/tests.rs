// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The key record: read through the ingress, kept by the ratchet, mine
//! published by the loop of the session, and the state of a device, on
//! local relays where the relays matter.

use super::*;
use crate::MessengerRuntime;
use messenger_core::traits::RelayState;
use messenger_core::{EventSource, MessengerConfig, RawEvent, RelayUrl, Scope, Timestamp};
use messenger_testkit::MemorySecretStore;
use messenger_transport::{RelayConfig, RelayPool};
use nostr::prelude::{Filter, ToBech32};
use messenger_core::Transport;
use std::collections::BTreeSet;
use std::sync::atomic::Ordering::SeqCst;
use veydan_pq::AccountSecret;

const WAIT_SECS: u64 = 20;

pub(crate) fn pk(k: &Keys) -> PubKey {
    PubKey::parse(&k.public_key().to_hex()).unwrap()
}

fn fresh_key() -> KemPublicKey {
    AccountSecret::generate().unwrap().kem().public_key().clone()
}

/// Two keys, the one that stands under one generation first
/// (`pq_keys::outranks`).
fn two_keys() -> (KemPublicKey, KemPublicKey) {
    let (a, b) = (fresh_key(), fresh_key());
    if pq_keys::outranks(a.as_bytes(), b.as_bytes()) {
        (a, b)
    } else {
        (b, a)
    }
}

/// The content of a record of `key` under `generation`.
fn content(key: &KemPublicKey, generation: u32) -> String {
    KeyRecord { kem: key.clone(), generation }.to_content()
}

/// A key record of `who` with `content`, signed, at `at`.
fn record(who: &Keys, content: &str, at: u64) -> Event {
    EventBuilder::new(Kind::from(KIND_PQ_KEY), content).custom_created_at(nostr::types::Timestamp::from_secs(at)).finalize(who).unwrap()
}

fn raw_of(e: &Event) -> RawEvent {
    RawEvent {
        id: EventId::parse(&e.id.to_hex()).unwrap(),
        kind: e.kind.as_u16(),
        pubkey: PubKey::parse(&e.pubkey.to_hex()).unwrap(),
        created_at: Timestamp(e.created_at.as_secs() as i64),
        json: serde_json::to_value(e).unwrap(),
        source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
    }
}

/// `e` as the ingress hands it to the handler: what the handler emits.
async fn heard(rt: &MessengerRuntime, e: &Event) -> Vec<Effect> {
    let me = rt.session_pubkey().await.unwrap();
    let ctx = Context { my_pubkey: me, session_started_at: Timestamp(0), clock: Arc::new(SystemClock) };
    let inbound = messenger_ingress::classify(&raw_of(e), None, None);
    let messenger_core::Inbound::Meta(meta) = inbound else { panic!("not a meta event: {inbound:?}") };
    PqKeysHandler::new(rt.pq.clone()).handle(meta, &ctx).await.unwrap()
}

/// A runtime with a session, kept off the network.
async fn offline() -> (tempfile::TempDir, MessengerRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.relays().set_silent(true).await.unwrap();
    crate::servers::use_veydan_offline(&rt).await;
    crate::testing::log_in(&rt).await;
    assert!(rt.refresh_signer().await.unwrap());
    (dir, rt)
}

/// Until every relay of `pool` is connected: an upper bound on the
/// setup of a test (a loaded host takes long over the first link), not
/// an assertion on timing; it returns as soon as they are.
pub(crate) async fn connected(pool: &RelayPool) {
    for _ in 0..300 {
        if pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the local relay was not reached");
}

/// A device of the key `nsec` on the relay `url`, its session running.
async fn device(url: &str, nsec: &str) -> (tempfile::TempDir, MessengerRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.relays().add_user(url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(nsec).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    (dir, rt)
}

/// A pool of its own on the relay `url`.
async fn pool_on(url: &str) -> RelayPool {
    let pool = RelayPool::new(None);
    pool.set_relays(vec![RelayConfig { url: RelayUrl::parse(url).unwrap(), read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
    connected(&pool).await;
    pool
}

/// The key records of `author` the relay `url` holds, as (generation, key).
pub(crate) async fn records_on(url: &str, author: &PubKey) -> Vec<(u32, KemPublicKey)> {
    let pool = pool_on(url).await;
    let found = pool.fetch(&filters::pq_keys(std::slice::from_ref(author)), &Scope::Own, Duration::from_secs(3)).await.unwrap();
    pool.shutdown().await;
    found.iter().filter_map(|j| KeyRecord::parse(j["content"].as_str()?).ok()).map(|r| (r.generation, r.kem)).collect()
}

/// `e` put on the relay `url` by a pool of its own.
async fn put(url: &str, e: &Event) {
    let pool = pool_on(url).await;
    let event = WireEvent { id: EventId::parse(&e.id.to_hex()).unwrap(), json: serde_json::to_value(e).unwrap() };
    assert!(pool.send(Outbound::PublishOwn { event }).await.unwrap().is_delivered());
    pool.shutdown().await;
}

/// A day went by since the home relays were asked of my record: the
/// check of the day is due ([`KEY_CHECKED`]; what the real code reads,
/// not the date the record was last confirmed).
async fn day_passed(rt: &MessengerRuntime) {
    settings::delete(rt.store(), KEY_CHECKED).await.unwrap();
}

/// Waits until `check` holds, or panics after `WAIT_SECS` with `what`.
pub(crate) async fn until<F, Fut>(what: &str, check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    until_within(WAIT_SECS, what, check).await
}

/// [`until`] with a bound of `secs`: for what waits on the transport's
/// own backoff (a relay connected again after an outage), which may take
/// longer than `WAIT_SECS` under load. A bound, never an assertion of time.
async fn until_within<F, Fut>(secs: u64, what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while !check().await {
        assert!(tokio::time::Instant::now() < deadline, "not within {secs} s: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Counts the questions for key records of one author.
#[derive(Debug)]
struct Asked(Arc<std::sync::Mutex<HashMap<String, usize>>>);
impl nostr_sdk::local_relay::QueryPolicy for Asked {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let pq = filter.kinds.as_ref().is_some_and(|k| k.contains(&Kind::from(KIND_PQ_KEY)));
        if pq && filter.limit == Some(1) {
            for a in filter.authors.iter().flatten() {
                *self.0.lock().unwrap().entry(a.to_hex()).or_default() += 1;
            }
        }
        Box::pin(async { nostr_sdk::local_relay::QueryPolicyResult::Accept })
    }
}

/// A relay that takes `delay` over a lookup of one key record (`limit 1`,
/// `filters::pq_key_of`) and counts it by author; with `every`, over a
/// subscription of key records as well. Everything else it answers at
/// once.
#[derive(Debug)]
struct Slow {
    asked: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    delay: Duration,
    every: bool,
}
impl nostr_sdk::local_relay::QueryPolicy for Slow {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let pq = filter.kinds.as_ref().is_some_and(|k| k.contains(&Kind::from(KIND_PQ_KEY)));
        let lookup = pq && filter.limit == Some(1);
        if lookup {
            for a in filter.authors.iter().flatten() {
                *self.asked.lock().unwrap().entry(a.to_hex()).or_default() += 1;
            }
        }
        let (delay, slow) = (self.delay, lookup || (pq && self.every));
        Box::pin(async move {
            if slow {
                tokio::time::sleep(delay).await;
            }
            nostr_sdk::local_relay::QueryPolicyResult::Accept
        })
    }
}

/// Until the loop of `rt`'s session looked `n` more times: what a test
/// waits for when it means «and nothing else happened since».
async fn looked(rt: &MessengerRuntime, n: u64) {
    let from = rt.pq.looks();
    until("the loop of the session looked again", || async { rt.pq.looks() >= from + n }).await;
}

/// The states told to the page, in order, until `last` is told.
async fn told_until(ui: &mut tokio::sync::broadcast::Receiver<UiEvent>, last: &str) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(WAIT_SECS);
    let mut states = Vec::new();
    loop {
        let ev = match tokio::time::timeout_at(deadline, ui.recv()).await {
            Ok(Ok(ev)) => ev,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(n))) => panic!("{n} events of the page were lost"),
            Ok(Err(e)) => panic!("the events of the page ended: {e}"),
            Err(_) => panic!("not within {WAIT_SECS} s: the state {last} told; told: {states:?}"),
        };
        if ev.name == UI_EVENT_PQ_STATE {
            let state = ev.payload["state"].as_str().unwrap().to_string();
            let done = state == last;
            states.push(state);
            if done {
                return states;
            }
        }
    }
}

async fn state_is(rt: &MessengerRuntime, want: PqState) -> bool {
    rt.pq_state().await.unwrap() == want
}

/// The key of my secret.
async fn my_key(rt: &MessengerRuntime) -> (u32, KemPublicKey) {
    let pq = rt.identity().pq().await.unwrap().unwrap();
    (pq.generation, pq.secret.kem().public_key().clone())
}

fn row(generation: u32, key: &KemPublicKey, conflict: Option<u32>) -> PqKeyRow {
    PqKeyRow {
        pubkey: "p".into(),
        generation,
        kem_key: key.as_bytes().to_vec(),
        event_id: "e".into(),
        event_created_at: 1,
        first_seen_at: 1,
        confirmed_at: 1,
        conflict_generation: conflict,
    }
}

#[test]
fn the_state_of_a_device_against_the_record_of_its_account() {
    // `b` stands over `a` under one generation, `a` over `c`.
    let (b, a) = two_keys();
    let c = std::iter::repeat_with(fresh_key).find(|c| pq_keys::outranks(a.as_bytes(), c.as_bytes())).unwrap();
    let mine = |generation| Mine { generation, key: a.clone() };
    assert_eq!(state_of(None, None), PqState::Off);
    assert_eq!(state_of(None, Some(&row(2, &b, None))), PqState::NeedsConfirm { record_gen: 2 }, "no secret here");
    assert_eq!(state_of(Some(&mine(1)), None), PqState::Unpublished);
    assert_eq!(state_of(Some(&mine(2)), Some(&row(2, &a, None))), PqState::Ready);
    assert_eq!(state_of(Some(&mine(2)), Some(&row(1, &b, None))), PqState::Unpublished, "my reset, not back yet");
    assert_eq!(state_of(Some(&mine(1)), Some(&row(2, &b, None))), PqState::NeedsConfirm { record_gen: 2 }, "another device reset it");
    assert_eq!(
        state_of(Some(&mine(1)), Some(&row(1, &b, None))),
        PqState::NeedsConfirm { record_gen: 1 },
        "another device turned it on, and its key stands"
    );
    // Two devices made a secret each under one generation: the one whose
    // key stands is the holder, whatever came to it and in which order.
    assert_eq!(state_of(Some(&mine(1)), Some(&row(1, &c, None))), PqState::Unpublished, "mine stands: written over the other");
    assert_eq!(state_of(Some(&mine(1)), Some(&row(1, &c, Some(1)))), PqState::Unpublished);
    assert_eq!(state_of(Some(&mine(1)), Some(&row(1, &a, Some(1)))), PqState::Ready, "mine kept, the other came after and was refused");
    assert_eq!(state_of(Some(&mine(1)), Some(&row(1, &b, Some(1)))), PqState::NeedsConfirm { record_gen: 1 });
    assert_eq!(against(&mine(1), &row(1, &c, None)), Against::Stands);
    assert_eq!(against(&mine(1), &row(1, &b, None)), Against::Yields);
    assert_eq!(against(&mine(1), &row(1, &a, None)), Against::Same);
    assert_eq!(state_of(Some(&mine(2)), Some(&row(1, &a, Some(1)))), PqState::Unpublished, "a conflict of an older generation");
    let ready = serde_json::to_value(PqState::Ready).unwrap();
    assert_eq!(ready, serde_json::json!({ "state": "ready" }));
    let confirm = serde_json::to_value(PqState::NeedsConfirm { record_gen: 3 }).unwrap();
    assert_eq!(confirm, serde_json::json!({ "state": "needs_confirm", "record_gen": 3 }));
}

/// A record as the runtime would sign it reads back through the ingress;
/// one that is no record of version 1 is dropped without a word.
#[tokio::test]
async fn a_record_round_trips_and_garbage_or_another_version_is_dropped() {
    let (_dir, rt) = offline().await;
    let anna = Keys::generate();
    let key = fresh_key();
    // A first key is no change of the key: no line in the chat, but the
    // page reads the person again (№5 of the review of 2026-12-12).
    let told = heard(&rt, &record(&anna, &content(&key, 1), 100)).await;
    let [Effect::Emit(ev)] = told.as_slice() else { panic!("{told:?}") };
    assert_eq!((ev.name.as_str(), &ev.payload), (UI_EVENT_PQ_PEER_KEY, &serde_json::json!({ "peer": pk(&anna).as_hex(), "key": true })));
    assert_eq!(rt.pq_key_of(&pk(&anna)).await.unwrap(), Some((key.clone(), 1)));

    let bob = Keys::generate();
    let good = content(&fresh_key(), 1);
    for bad in [
        "".to_string(),
        "garbage".to_string(),
        "{}".to_string(),
        good.replace("\"v\":1", "\"v\":2"),
        good.replace("ml-kem-768", "ml-kem-1024"),
        good.replace("\"gen\":1", "\"gen\":-1"),
        good.replacen("\"key\":\"", "\"key\":\"AAAA", 1),
    ] {
        assert!(heard(&rt, &record(&bob, &bad, 100)).await.is_empty());
    }
    assert_eq!(rt.pq_key_of(&pk(&bob)).await.unwrap(), None, "nothing of bob is kept");
    assert!(pq_keys::get(rt.store(), pk(&bob).as_hex()).await.unwrap().is_none());
    rt.shutdown().await;
}

/// Each row of the ratchet, as the relays bring records of somebody.
#[tokio::test]
async fn the_cache_is_a_ratchet() {
    let (_dir, rt) = offline().await;
    let anna = Keys::generate();
    let who = pk(&anna);
    // `k1` stands over `k2` under one generation.
    let ((k1, k2), k3, k4) = (two_keys(), fresh_key(), fresh_key());

    // Nothing kept: stored.
    heard(&rt, &record(&anna, &content(&k1, 1), 100)).await;
    let first = pq_keys::get(rt.store(), who.as_hex()).await.unwrap().unwrap();
    assert_eq!(rt.pq_key_of(&who).await.unwrap(), Some((k1.clone(), 1)));

    // The same key again: the timestamps move, nothing else.
    sqlx::query("UPDATE msg_pq_keys SET confirmed_at = 5 WHERE pubkey = ?").bind(who.as_hex()).execute(rt.store().pool()).await.unwrap();
    assert!(heard(&rt, &record(&anna, &content(&k1, 1), 100)).await.is_empty());
    let again = pq_keys::get(rt.store(), who.as_hex()).await.unwrap().unwrap();
    assert!(again.confirmed_at >= first.confirmed_at, "confirmed again");
    assert_eq!((again.first_seen_at, again.kem_key.as_slice()), (first.first_seen_at, k1.as_bytes().as_slice()));

    // Another key under the same generation, which the kept one
    // outranks: refused.
    assert!(heard(&rt, &record(&anna, &content(&k2, 1), 200)).await.is_empty());
    assert_eq!(rt.pq_key_of(&who).await.unwrap(), Some((k1.clone(), 1)), "the key that stands stays");

    // A greater generation: replaces, and the change is told and kept.
    let told = heard(&rt, &record(&anna, &content(&k3, 3), 300)).await;
    let [Effect::Emit(ev)] = told.as_slice() else { panic!("{told:?}") };
    assert_eq!(ev.name, UI_EVENT_PQ_KEY_CHANGED);
    assert_eq!((ev.payload["pubkey"].as_str(), ev.payload["from_gen"].as_u64(), ev.payload["to_gen"].as_u64()), (Some(who.as_hex()), Some(1), Some(3)));
    assert_eq!(rt.pq_key_of(&who).await.unwrap(), Some((k3.clone(), 3)));
    let changes = rt.pq_key_changes(&who).await.unwrap();
    assert_eq!(changes.iter().map(|c| (c.from_generation, c.to_generation)).collect::<Vec<_>>(), vec![(1, 3)]);

    // A smaller generation, even newer: ignored.
    assert!(heard(&rt, &record(&anna, &content(&k4, 2), 400)).await.is_empty());
    assert_eq!(rt.pq_key_of(&who).await.unwrap(), Some((k3.clone(), 3)));

    // The record deleted by its author (kind 5): nothing of the key goes.
    let deletion = EventBuilder::new(Kind::from(5u16), "").tag(nostr::prelude::Tag::parse(["k", "10390"]).unwrap()).finalize(&anna).unwrap();
    let inbound = messenger_ingress::classify(&raw_of(&deletion), None, None);
    assert!(matches!(inbound, messenger_core::Inbound::Ignored { .. }), "{inbound:?}");
    assert_eq!(rt.pq_key_of(&who).await.unwrap(), Some((k3, 3)));
    assert_eq!(rt.pq_key_changes(&who).await.unwrap().len(), 1);
    rt.shutdown().await;
}

/// Two devices of anna made a secret each under one generation: every peer
/// ends on the same one of the two keys, in whichever order their records
/// came. A peer that saw the other one first follows without a word while
/// the generation is new to it, and is told «the key changed» when it had
/// kept the other one for longer than the settling.
#[tokio::test]
async fn peers_agree_on_one_of_two_keys_under_a_generation_in_either_order() {
    let anna = Keys::generate();
    let who = pk(&anna);
    let (stands, other) = two_keys();
    let (of_stands, of_other) = (record(&anna, &content(&stands, 1), 100), record(&anna, &content(&other, 1), 101));

    // The first key of anna on a device is told as such, never as a change
    // (`pq.peer_key`, №5 of the review of 2026-12-12).
    let first_key = |told: Vec<Effect>| {
        let [Effect::Emit(ev)] = told.as_slice() else { panic!("{told:?}") };
        assert_eq!((ev.name.as_str(), &ev.payload), (UI_EVENT_PQ_PEER_KEY, &serde_json::json!({ "peer": who.as_hex(), "key": true })));
    };
    // The one that stands first, then the other: refused.
    let (_d1, first) = offline().await;
    first_key(heard(&first, &of_stands).await);
    assert!(heard(&first, &of_other).await.is_empty());
    // The other first: the one that stands takes its place, quietly.
    let (_d2, second) = offline().await;
    first_key(heard(&second, &of_other).await);
    assert_eq!(second.pq_key_of(&who).await.unwrap(), Some((other.clone(), 1)));
    // No «key changed» while the two devices settle; the page alone is
    // told to read the safety code again, which is of the key of now
    // (`pq.verified`, internal/pq-plan.md 7а).
    let told = heard(&second, &of_stands).await;
    let [Effect::Emit(ev)] = told.as_slice() else { panic!("{told:?}") };
    assert_eq!((ev.name.as_str(), &ev.payload), (crate::pqsafety::UI_EVENT_PQ_VERIFIED, &serde_json::json!({ "peer": who.as_hex() })));
    assert!(heard(&second, &of_other).await.is_empty(), "and the other one again changes nothing");
    for rt in [&first, &second] {
        assert_eq!(rt.pq_key_of(&who).await.unwrap(), Some((stands.clone(), 1)));
        assert!(rt.pq_key_changes(&who).await.unwrap().is_empty());
    }

    // A peer that kept the other one for long: it follows too, and that
    // is a change of the key it is told of.
    let (_d3, late) = offline().await;
    heard(&late, &of_other).await;
    sqlx::query("UPDATE msg_pq_keys SET first_seen_at = first_seen_at - ? WHERE pubkey = ?")
        .bind(pq_keys::SETTLE_SECS + 60)
        .bind(who.as_hex())
        .execute(late.store().pool())
        .await
        .unwrap();
    let told = heard(&late, &of_stands).await;
    let [Effect::Emit(ev)] = told.as_slice() else { panic!("{told:?}") };
    assert_eq!(ev.name, UI_EVENT_PQ_KEY_CHANGED);
    assert_eq!((ev.payload["from_gen"].as_u64(), ev.payload["to_gen"].as_u64()), (Some(1), Some(1)));
    assert_eq!(late.pq_key_of(&who).await.unwrap(), Some((stands, 1)));
    assert_eq!(late.pq_key_changes(&who).await.unwrap().iter().map(|c| (c.from_generation, c.to_generation)).collect::<Vec<_>>(), vec![(1, 1)]);
    for rt in [first, second, late] {
        rt.shutdown().await;
    }
}

/// Without the secret nothing is published; with it, my record reaches the
/// relay and comes back (`ready`); a reset publishes the new generation.
#[tokio::test]
async fn my_record_is_published_when_the_secret_appears_and_again_after_a_reset() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let (_dir, rt) = device(&url, &nsec).await;
    let mut ui = rt.ui_events();
    let me = rt.session_pubkey().await.unwrap();

    looked(&rt, 5).await;
    assert!(records_on(&url, &me).await.is_empty(), "no secret, no record");
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Off);
    assert_eq!(rt.pq_key_of(&me).await.unwrap(), None);

    rt.identity().pq_create().await.unwrap();
    let (g1, k1) = my_key(&rt).await;
    assert_eq!(g1, 1);
    until("the record of generation 1 on the relay", || async { records_on(&url, &me).await == vec![(1, k1.clone())] }).await;
    until("ready", || state_is(&rt, PqState::Ready)).await;
    assert_eq!(rt.pq_key_of(&me).await.unwrap(), Some((k1.clone(), 1)));
    // The state is told by the look that runs beside the test: what is
    // told is waited for, not read at once.
    let states = told_until(&mut ui, "ready").await;
    assert!(states.ends_with(&["ready".to_string()]), "{states:?}");
    assert!(states.contains(&"unpublished".to_string()), "{states:?}");

    rt.identity().pq_reset().await.unwrap();
    let (g2, k2) = my_key(&rt).await;
    assert_eq!(g2, 2);
    until("the record of generation 2 on the relay", || async { records_on(&url, &me).await == vec![(2, k2.clone())] }).await;
    until("ready again", || state_is(&rt, PqState::Ready)).await;
    assert!(rt.pq_key_changes(&me).await.unwrap().iter().all(|c| c.to_generation == 2));
    rt.shutdown().await;
}

/// Three devices of one account on one relay: one turns the protection
/// on, one without the secret must be confirmed, takes the secret and
/// makes it anew; the first then must be confirmed and does not put its
/// older key back, nor does a third that turned the protection on by
/// itself after the record was out.
#[tokio::test]
async fn a_device_whose_account_has_a_newer_record_publishes_nothing_over_it() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let (_a_dir, a) = device(&url, &nsec).await;
    let me = a.session_pubkey().await.unwrap();
    a.identity().pq_create().await.unwrap();
    until("A ready", || state_is(&a, PqState::Ready)).await;
    let (_, k1) = my_key(&a).await;

    let (_b_dir, b) = device(&url, &nsec).await;
    until("B to be confirmed", || state_is(&b, PqState::NeedsConfirm { record_gen: 1 })).await;
    assert_eq!(b.pq_key_of(&me).await.unwrap(), Some((k1.clone(), 1)), "B seals to the published key");
    let secret = a.identity().pq().await.unwrap().unwrap().secret.to_bytes();
    b.identity().pq_install(*secret, 1).await.unwrap();
    until("B ready once confirmed", || state_is(&b, PqState::Ready)).await;

    b.identity().pq_reset().await.unwrap();
    let (_, k2) = my_key(&b).await;
    until("the record of B's reset on the relay", || async { records_on(&url, &me).await == vec![(2, k2.clone())] }).await;
    until("A to be confirmed", || state_is(&a, PqState::NeedsConfirm { record_gen: 2 })).await;

    let (_c_dir, c) = device(&url, &nsec).await;
    until("C sees the record", || state_is(&c, PqState::NeedsConfirm { record_gen: 2 })).await;
    c.identity().pq_create().await.unwrap();
    // Several ticks of A's and C's loops.
    looked(&a, 5).await;
    looked(&c, 5).await;
    assert_eq!(c.pq_state().await.unwrap(), PqState::NeedsConfirm { record_gen: 2 });
    assert_eq!(a.pq_state().await.unwrap(), PqState::NeedsConfirm { record_gen: 2 });
    assert_eq!(records_on(&url, &me).await, vec![(2, k2)], "the newer record stays");
    let signed = |rt: &MessengerRuntime| {
        let store = rt.store().clone();
        async move {
            let v: Option<serde_json::Value> = settings::get(&store, KEY_RECORD).await.unwrap().map(|v| serde_json::from_str(&v).unwrap());
            v.map(|v| KeyRecord::parse(v["event"]["json"]["content"].as_str().unwrap()).unwrap().generation)
        }
    };
    assert_eq!(signed(&a).await, Some(1), "A signed its generation 1, before the reset, and nothing after");
    assert_eq!(signed(&c).await, None, "C signed nothing");
    for rt in [a, b, c] {
        rt.shutdown().await;
    }
}

/// A relay that refuses kind 10390 (`restricted:`, as a channel server
/// refuses a guest): the record is written to it and refused, tried
/// again after its gap and no more than three times in the session, the
/// device stays `unpublished`, and everything else goes on.
#[tokio::test]
async fn a_relay_that_refuses_the_record_leaves_the_runtime_healthy() {
    #[derive(Debug)]
    struct NoKeys(Arc<std::sync::atomic::AtomicUsize>);
    impl nostr_sdk::local_relay::WritePolicy for NoKeys {
        fn admit_event<'a>(
            &'a self,
            event: &'a Event,
            _: &'a std::net::SocketAddr,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::WritePolicyResult> + Send + 'a>> {
            use nostr_sdk::local_relay::WritePolicyResult;
            let refused = event.kind.as_u16() == KIND_PQ_KEY;
            if refused {
                self.0.fetch_add(1, SeqCst);
            }
            Box::pin(async move {
                if refused {
                    WritePolicyResult::reject(nostr::message::MachineReadablePrefix::Restricted, "a guest writes its own profile and relay lists only")
                } else {
                    WritePolicyResult::Accept
                }
            })
        }
    }
    let tried = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let t = tried.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().write_policy(NoKeys(t.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let (_dir, rt) = device(&url, &nsec).await;
    let me = rt.session_pubkey().await.unwrap();
    rt.identity().pq_create().await.unwrap();

    until("the record refused once", || async { tried.load(SeqCst) >= 1 }).await;
    // A profile goes out as before.
    let input = messenger_contacts::ProfileInput { name: Some("anna".into()), ..Default::default() };
    rt.publish_own_profile(&input).await.unwrap();
    until("the profile on the relay", || async {
        let pool = pool_on(&url).await;
        let found = pool.fetch(&filters::profile_of(&me), &Scope::Own, Duration::from_secs(3)).await.unwrap();
        pool.shutdown().await;
        !found.is_empty()
    })
    .await;
    // Many ticks of the loop: tried again only after its gap.
    looked(&rt, 10).await;
    assert_eq!(tried.load(SeqCst), 1, "not tried again at every look");
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Unpublished);
    assert!(records_on(&url, &me).await.is_empty());
    assert!(rt.status().await.unwrap().session_active);
    rt.shutdown().await;
}

/// A key asked on demand: once while nothing fresh is kept, then not
/// within the hour, whether the relay had one or none; a key confirmed
/// within the day is not asked; and a record gone from the relay keeps
/// the key.
#[tokio::test]
async fn a_lookup_on_demand_asks_the_relays_once_and_keeps_what_it_found() {
    let asked: Arc<std::sync::Mutex<HashMap<String, usize>>> = Arc::default();
    let counter = asked.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Asked(counter.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let count = |who: &PubKey| asked.lock().unwrap().get(who.as_hex()).copied().unwrap_or(0);

    let (anna, nobody) = (Keys::generate(), Keys::generate());
    let key = fresh_key();
    put(&url, &record(&anna, &content(&key, 1), 1_000)).await;
    let nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let (_dir, rt) = device(&url, &nsec).await;

    assert_eq!(rt.pq_key_of(&pk(&anna)).await.unwrap(), None, "the cache alone asks nobody");
    assert_eq!(count(&pk(&anna)), 0);
    assert_eq!(rt.pq_key_ensure(&pk(&anna), None).await.unwrap(), Some((key.clone(), 1)));
    assert_eq!(count(&pk(&anna)), 1);
    assert_eq!(rt.pq_key_ensure(&pk(&anna), None).await.unwrap(), Some((key.clone(), 1)));
    assert_eq!(count(&pk(&anna)), 1, "fresh: not asked again");

    assert_eq!(rt.pq_key_ensure(&pk(&nobody), None).await.unwrap(), None);
    assert_eq!(rt.pq_key_ensure(&pk(&nobody), None).await.unwrap(), None);
    assert_eq!(count(&pk(&nobody)), 1, "none: asked once in the hour");

    // Older than a day, but asked within the hour: not asked.
    sqlx::query("UPDATE msg_pq_keys SET confirmed_at = 0").execute(rt.store().pool()).await.unwrap();
    assert_eq!(rt.pq_key_ensure(&pk(&anna), None).await.unwrap(), Some((key.clone(), 1)));
    assert_eq!(count(&pk(&anna)), 1);

    // The hour gone, the record gone from the relay (a relay of its own
    // that never had it stands for one that lost it): asked, and kept.
    rt.pq.asked.lock().unwrap().clear();
    let (_other_relay, other) = {
        let r = messenger_testkit::local_relay().await;
        let u = r.url().await.as_str_without_trailing_slash().to_string();
        (r, u)
    };
    let (_dir2, rt2) = device(&other, &nsec).await;
    heard(&rt2, &record(&anna, &content(&key, 1), 1_000)).await;
    sqlx::query("UPDATE msg_pq_keys SET confirmed_at = 0").execute(rt2.store().pool()).await.unwrap();
    assert_eq!(rt2.pq_key_ensure(&pk(&anna), None).await.unwrap(), Some((key.clone(), 1)), "a relay that answers none hides nothing");
    // A copy of the first answer the ingress took late confirms the key
    // as well: made stale again just before.
    sqlx::query("UPDATE msg_pq_keys SET confirmed_at = 0").execute(rt.store().pool()).await.unwrap();
    assert_eq!(rt.pq_key_ensure(&pk(&anna), None).await.unwrap(), Some((key, 1)));
    assert_eq!(count(&pk(&anna)), 2, "stale and the hour gone: asked again");
    rt.shutdown().await;
    rt2.shutdown().await;
}

/// The records of many peers are asked by filters of their own, 500
/// authors at most each (what a relay answers to one filter, and under
/// the product an older relay allows), and a shorter list closes the rest.
///
/// The session asks for the record of its own account by a filter of the
/// same kind (`MetaFollow::resubscribe`, `peers` hold me), sent when the
/// session starts and put on the wire once the relay is reached: it may
/// come to the relay after the device is connected, so it is told apart
/// by its author, not by the moment it came (the flake of 2026-12-09,
/// `[1, 1, 500, 500]` under load). A filter sent again with the same
/// authors (the transport sends what it holds again on a connection) is
/// one filter.
#[tokio::test]
async fn the_records_of_many_peers_are_asked_in_filters_of_500_authors() {
    /// The authors of each filter of key records alone.
    #[derive(Debug)]
    struct Authors(Arc<std::sync::Mutex<Vec<BTreeSet<String>>>>);
    impl nostr_sdk::local_relay::QueryPolicy for Authors {
        fn admit_query<'a>(
            &'a self,
            filter: &'a mut Filter,
            _: &'a std::net::SocketAddr,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
            if filter.kinds.as_ref().is_some_and(|k| k.len() == 1 && k.contains(&Kind::from(KIND_PQ_KEY))) && filter.limit.is_none() {
                let authors = filter.authors.iter().flatten().map(|a| a.to_hex()).collect();
                self.0.lock().unwrap().push(authors);
            }
            Box::pin(async { nostr_sdk::local_relay::QueryPolicyResult::Accept })
        }
    }
    let asked: Arc<std::sync::Mutex<Vec<BTreeSet<String>>>> = Arc::default();
    let seen = asked.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Authors(seen.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let keys = Keys::generate();
    let me: BTreeSet<String> = BTreeSet::from([keys.public_key().to_hex()]);
    let (_dir, rt) = device(&url, &keys.secret_key().to_bech32().unwrap()).await;
    let many: Vec<PubKey> = (0..1_001).map(|_| pk(&Keys::generate())).collect();
    asked.lock().unwrap().clear();
    // The distinct filters asked since, the one of my own record aside.
    let theirs = || {
        let mut filters: Vec<BTreeSet<String>> = asked.lock().unwrap().iter().filter(|a| **a != me).cloned().collect();
        filters.sort();
        filters.dedup();
        filters
    };
    let pool = rt.relays().pool().await;
    rt.meta.subscribe_pq_keys(&pool, &many, None).await.unwrap();
    until("three filters asked", || async { theirs().len() >= 3 }).await;
    let filters = theirs();
    let mut sizes: Vec<usize> = filters.iter().map(BTreeSet::len).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, vec![1, 500, 500]);
    let named: BTreeSet<String> = filters.into_iter().flatten().collect();
    assert_eq!(named, many.iter().map(|p| p.as_hex().to_string()).collect::<BTreeSet<_>>(), "each peer in one filter");
    assert_eq!(rt.meta.pq_chunks(None), 3);
    rt.meta.subscribe_pq_keys(&pool, &many[..10], None).await.unwrap();
    assert_eq!(rt.meta.pq_chunks(None), 1, "the two others closed");
    rt.shutdown().await;
}

// ── The hybrid seal of the gift wraps (task 2г) ─────────────────────────

/// The secret of the account on this device, as the opener of a wrap.
pub(crate) async fn my_secret(rt: &MessengerRuntime) -> veydan_pq::KemSecret {
    rt.identity().pq().await.unwrap().unwrap().secret.kem()
}

/// The gift wraps the relay `url` holds for `whom`.
pub(crate) async fn wraps_on(url: &str, whom: &PubKey) -> Vec<Event> {
    let pool = pool_on(url).await;
    let filter = messenger_core::outbound::Filter(serde_json::json!({ "kinds": [1059], "#p": [whom.as_hex()] }));
    let found = pool.fetch(&filter, &Scope::Own, Duration::from_secs(3)).await.unwrap();
    pool.shutdown().await;
    found.into_iter().map(|j| serde_json::from_value::<Event>(j).unwrap()).collect()
}

/// The texts of the chat with `peer`, oldest first.
async fn texts(rt: &MessengerRuntime, peer: &PubKey) -> Vec<String> {
    let chat = messenger_store::chats::dm_chat_id(peer.as_hex(), None);
    let mut all = rt.dm().messages(&chat, None, 100).await.unwrap();
    all.sort_by_key(|m| m.created_at);
    all.into_iter().filter(|m| m.content_type == "text").filter_map(|m| m.text).collect()
}

/// What the wrap `e` says once opened with `keys` and `kem`: the text of
/// a message, or the type of anything else.
fn said(keys: &Keys, kem: Option<&veydan_pq::KemSecret>, e: &Event) -> Option<String> {
    let opened = messenger_giftwrap::open(keys, kem, e).ok()?;
    let body: serde_json::Value = serde_json::from_str(&opened.rumor.content).ok()?;
    Some(body["text"].as_str().or(body["t"].as_str()).unwrap_or("?").to_string())
}

/// `text` from `who` to `to`, each copy sealed as `seal` says, the copy
/// of the receiver put on the relay `url`.
async fn wrote(url: &str, who: &Keys, to: &PubKey, text: &str, seal: &messenger_dm::SealTo) -> EventId {
    let now = SystemClock.now().secs();
    let w = messenger_dm::wrap::wrap_as_to(who, to, &messenger_core::Envelope::text(text).encode(), now, None, messenger_dm::wrap::Wake::Peer, seal).unwrap();
    let pool = pool_on(url).await;
    assert!(pool.send(Outbound::PublishOwn { event: w.to_peer.clone() }).await.unwrap().is_delivered());
    pool.shutdown().await;
    w.to_peer.id
}

/// The ids of `events`.
pub(crate) fn ids(events: &[Event]) -> HashSet<String> {
    events.iter().map(|e| e.id.to_hex()).collect()
}

/// The wraps the relay `url` holds for `whom` beyond those of `before`.
pub(crate) async fn wraps_since(url: &str, whom: &PubKey, before: &HashSet<String>) -> Vec<Event> {
    wraps_on(url, whom).await.into_iter().filter(|e| !before.contains(&e.id.to_hex())).collect()
}

/// `peer` and I approved each other, as the list of my account would
/// say: the rules of who may write to whom are not what these tests try.
pub(crate) async fn friends(rt: &MessengerRuntime, peer: &PubKey) {
    messenger_store::dm_relations::put(
        rt.store(),
        &messenger_store::dm_relations::RelationRow {
            peer_pubkey: peer.as_hex().to_string(),
            server_id: String::new(),
            my_contact: "approved".into(),
            blocked: false,
            peer_signal: "approved".into(),
            was_ever_mutual: true,
            last_signal_at: 0,
            last_my_signal_at: 0,
            request_floor: 0,
            decided_at: 0,
            created_at: 0,
            updated_at: 0,
        },
    )
    .await
    .unwrap();
}

fn to_peer(key: &KemPublicKey) -> messenger_dm::SealTo {
    messenger_dm::SealTo { peer: Some(key.clone()), me: None }
}

/// Until every event of `ids` went through the ingress of `rt`.
async fn taken(rt: &MessengerRuntime, ids: &[EventId]) {
    until("the events through the ingress", || async {
        for id in ids {
            if !messenger_store::events_raw::contains(rt.store(), id).await.unwrap() {
                return false;
            }
        }
        true
    })
    .await;
}

/// The reason the task exists. A message to somebody whose post-quantum
/// key the relay holds leaves under the hybrid seal at the first send
/// (the send asks the relay once), the copy to myself under NIP-44 while
/// my account has no key; what the relay holds for the peer does not open
/// with the nsec alone, by NIP-59 as `nostr` reads it or by our opener,
/// and opens with the nsec and the secret; the peer's device shows it.
#[tokio::test]
async fn a_hybrid_wrap_from_the_relay_does_not_open_with_the_nsec_alone() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, boris) = (Keys::generate(), Keys::generate());
    let (_a_dir, a) = device(&url, &anna.secret_key().to_bech32().unwrap()).await;
    let (_b_dir, b) = device(&url, &boris.secret_key().to_bech32().unwrap()).await;
    b.identity().pq_create().await.unwrap();
    until("boris ready", || state_is(&b, PqState::Ready)).await;
    assert!(!a.pq_chat_protected(&pk(&boris)).await.unwrap(), "no key of boris here yet, and none of mine");
    friends(&a, &pk(&boris)).await;
    friends(&b, &pk(&anna)).await;
    // What boris wrote to his own devices before he had a key is NIP-44.
    let (old_boris, old_anna) = (ids(&wraps_on(&url, &pk(&boris)).await), ids(&wraps_on(&url, &pk(&anna)).await));

    assert_eq!(a.pq_key_of(&pk(&boris)).await.unwrap(), None, "nothing kept before the first send");
    a.dm_send_text(pk(&boris).as_hex(), "for nobody else, ever", None).await.unwrap();
    assert_eq!(a.pq_key_of(&pk(&boris)).await.unwrap().map(|(_, g)| g), Some(1), "the send asked the relay");
    until("the wrap on the relay", || async { !wraps_since(&url, &pk(&boris), &old_boris).await.is_empty() }).await;

    let secret = my_secret(&b).await;
    let for_boris = wraps_since(&url, &pk(&boris), &old_boris).await;
    let message = for_boris.iter().find(|e| said(&boris, Some(&secret), e).as_deref() == Some("for nobody else, ever")).expect("the message is there");
    assert!(messenger_giftwrap::is_hybrid(&message.content));
    assert!(nostr::nips::nip59::UnwrappedGift::from_gift_wrap(&boris, message).is_err(), "NIP-59 with the nsec");
    assert!(matches!(messenger_giftwrap::open(&boris, None, message), Err(messenger_giftwrap::Unopened::Sealed)), "our opener with the nsec");
    let other = AccountSecret::generate().unwrap().kem();
    assert!(messenger_giftwrap::open(&boris, Some(&other), message).is_err(), "another secret");
    assert!(for_boris.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to boris under NIP-44");

    // My own copy: my account has no key, so NIP-44, as any client reads it.
    until("my copy on the relay", || async { !wraps_since(&url, &pk(&anna), &old_anna).await.is_empty() }).await;
    let mine = wraps_since(&url, &pk(&anna), &old_anna).await;
    let mut read = false;
    for e in &mine {
        assert!(!messenger_giftwrap::is_hybrid(&e.content));
        let got = nostr::nips::nip59::UnwrappedGift::from_gift_wrap(&anna, e).unwrap();
        read |= got.rumor.content.contains("for nobody else, ever");
    }
    assert!(read, "the copy to myself opens by NIP-59");

    until("boris reads it", || async { texts(&b, &pk(&anna)).await == vec!["for nobody else, ever".to_string()] }).await;
    assert_eq!(b.pq_pending().await.unwrap(), 0);
    // Boris answers: anna has no key, so NIP-44 to her; his own copy hybrid.
    b.dm_send_text(pk(&anna).as_hex(), "got it", None).await.unwrap();
    until("anna reads the answer", || async { texts(&a, &pk(&boris)).await.contains(&"got it".to_string()) }).await;
    assert!(b.pq_chat_protected(&pk(&boris)).await.unwrap());
    assert!(!b.pq_chat_protected(&pk(&anna)).await.unwrap(), "anna has no key");
    // The answer came before anna had a key. The clock of a chat runs a
    // second ahead when two messages fall into one second, and the mark
    // counts what is dated after both keys came: the messages are a
    // minute old here, as they are when a person turns the protection on.
    sqlx::query("UPDATE msg_messages SET created_at = created_at - 60").execute(a.store().pool()).await.unwrap();
    a.identity().pq_create().await.unwrap();
    until("anna ready", || state_is(&a, PqState::Ready)).await;
    assert!(a.pq_chat_protected(&pk(&boris)).await.unwrap(), "both keys here");
    a.shutdown().await;
    b.shutdown().await;
}

/// A peer without a key gets what an older app and any other client
/// read: a NIP-44 wrap that `nostr` unwraps; and a NIP-44 wrap from
/// somebody else opens on a device with the secret as it did.
#[tokio::test]
async fn a_peer_without_a_key_is_written_to_under_nip44_and_a_foreign_wrap_opens_as_before() {
    let asked: Arc<std::sync::Mutex<HashMap<String, usize>>> = Arc::default();
    let counter = asked.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Asked(counter.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, boris) = (Keys::generate(), Keys::generate());
    let questions = || asked.lock().unwrap().get(pk(&boris).as_hex()).copied().unwrap_or(0);
    let (_dir, a) = device(&url, &anna.secret_key().to_bech32().unwrap()).await;
    a.identity().pq_create().await.unwrap();
    until("ready", || state_is(&a, PqState::Ready)).await;
    friends(&a, &pk(&boris)).await;
    let old = ids(&wraps_on(&url, &pk(&anna)).await);

    assert_eq!(questions(), 0);
    a.dm_send_text(pk(&boris).as_hex(), "plain old", None).await.unwrap();
    assert_eq!(questions(), 1, "the first send asked the relay, once");
    until("the wrap on the relay", || async { !wraps_on(&url, &pk(&boris)).await.is_empty() }).await;
    let for_boris = wraps_on(&url, &pk(&boris)).await;
    let mut read = false;
    for e in &for_boris {
        assert!(!messenger_giftwrap::is_hybrid(&e.content));
        let got = nostr::nips::nip59::UnwrappedGift::from_gift_wrap(&boris, e).unwrap();
        assert_eq!(got.sender, anna.public_key());
        read |= got.rumor.content.contains("plain old");
    }
    assert!(read);
    // The second send asks nobody: the hour of the first question.
    a.dm_send_text(pk(&boris).as_hex(), "again", None).await.unwrap();
    assert_eq!(questions(), 1, "nothing asked again within the hour");
    // My own copies are hybrid: my account has a key.
    until("my copies on the relay", || async { wraps_since(&url, &pk(&anna), &old).await.len() >= 2 }).await;
    let secret = my_secret(&a).await;
    let mine = wraps_since(&url, &pk(&anna), &old).await;
    assert!(mine.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to myself under NIP-44");
    assert!(mine.iter().any(|e| said(&anna, Some(&secret), e).as_deref() == Some("plain old")));

    // A wrap by NIP-59 as `nostr` builds it, from a client that knows no key of mine.
    use nostr::prelude::FinalizeUnsignedEvent as _;
    let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, messenger_core::Envelope::text("from elsewhere").encode())
        .tag(nostr::prelude::Tag::public_key(anna.public_key()))
        .finalize_unsigned(boris.public_key());
    rumor.ensure_id();
    let seal = nostr::nips::nip59::GiftWrapSealBuilder::new(rumor, anna.public_key()).finalize(&boris).unwrap();
    let once = Keys::generate();
    let sealed = nostr::nips::nip44::encrypt(once.secret_key(), &anna.public_key(), serde_json::to_string(&seal).unwrap(), nostr::nips::nip44::Version::V2).unwrap();
    let foreign = EventBuilder::new(Kind::GiftWrap, sealed).tag(nostr::prelude::Tag::public_key(anna.public_key())).finalize(&once).unwrap();
    put(&url, &foreign).await;
    until("the foreign message", || async { texts(&a, &pk(&boris)).await.contains(&"from elsewhere".to_string()) }).await;
    assert_eq!(a.pq_pending().await.unwrap(), 0);
    a.shutdown().await;
}

/// Item 14 of the list of internal/pq-plan.md, measured on a relay that
/// takes a second and a half over a lookup: the first message to somebody
/// no subscription names waits for that lookup, once; within the hour of
/// its answer «no record» stands and the next message waits for nothing.
/// An hour later the relays are asked again, once (row 138 of §11, round
/// 5: the live subscription of key records, though it names the peer
/// and the relay answered it, is not the word a message goes by — what
/// it brought is applied behind its end, and its end is kept across a
/// link that fell). The lookup on demand that decides nothing
/// (`pq_key_ensure`) still goes by the subscription.
#[tokio::test]
async fn a_peer_without_a_record_is_asked_once_an_hour_whatever_the_live_subscription_said() {
    let asked: Arc<std::sync::Mutex<HashMap<String, usize>>> = Arc::default();
    let counter = asked.clone();
    let delay = Duration::from_millis(1_500);
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(Slow { asked: counter.clone(), delay, every: false })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, boris) = (Keys::generate(), Keys::generate());
    let me = pk(&anna);
    let questions = |who: &Keys| asked.lock().unwrap().get(pk(who).as_hex()).copied().unwrap_or(0);
    let (_dir, a) = device(&url, &anna.secret_key().to_bech32().unwrap()).await;
    friends(&a, &pk(&boris)).await;
    // «My account has no record» is known from the one question of the
    // start of the session.
    until("the relay answered about my own record", || a.pq.own_classical(&me)).await;
    assert!(a.pq.answered(&me, None).await);
    assert!(!a.pq.answered(&pk(&boris), None).await, "nobody subscribed to boris yet");

    let at = std::time::Instant::now();
    a.dm_send_text(pk(&boris).as_hex(), "first", None).await.unwrap();
    let first = at.elapsed();
    assert!(first >= delay, "the one lookup of somebody new: {first:?}");
    assert_eq!(questions(&boris), 1);
    let peer = pk(&boris);
    until("boris is in the subscription, answered", || a.pq.answered(&peer, None)).await;
    // Within the hour. What says that nothing was waited for is the
    // count of the questions this device made, not a clock.
    let made = a.pq.questions.load(SeqCst);
    let at = std::time::Instant::now();
    a.dm_send_text(pk(&boris).as_hex(), "soon after", None).await.unwrap();
    let soon = at.elapsed();
    assert_eq!(a.pq.questions.load(SeqCst), made, "waited for a relay again");
    assert_eq!(questions(&boris), 1, "the answer was known");
    // An hour later: asked again, once.
    a.pq.asked.lock().unwrap().clear();
    a.pq.none.lock().unwrap().insert(PqKeys::lookup_slot(&peer, None), now() - ASK_GAP_SECS - 1);
    let at = std::time::Instant::now();
    a.dm_send_text(pk(&boris).as_hex(), "an hour later", None).await.unwrap();
    let later = at.elapsed();
    eprintln!("MEASURED: the first message {first:?}, the one soon after {soon:?}, the one an hour later {later:?}, lookups of the peer {}, of me {}", questions(&boris), questions(&anna));
    assert_eq!(a.pq.questions.load(SeqCst), made + 1, "the relays are asked again an hour later, once");
    assert_eq!(questions(&boris), 2);
    assert!(questions(&anna) <= 1, "my own record: the subscription, or the one question of the start of a session");
    // A lookup on demand, which seals nothing: the subscription answers.
    a.pq.asked.lock().unwrap().clear();
    assert_eq!(a.pq_key_ensure(&pk(&boris), None).await.unwrap(), None);
    assert_eq!(questions(&boris), 2);
    // A record boris publishes later comes with the subscription.
    let key = fresh_key();
    put(&url, &record(&boris, &content(&key, 1), 2_000)).await;
    until("the record of boris came by itself", || async { a.pq_key_of(&pk(&boris)).await.unwrap() == Some((key.clone(), 1)) }).await;
    assert_eq!(questions(&boris), 2);
    a.shutdown().await;
}

/// Decision D23. A device that knows no key of its account — a new one,
/// in its first moments — does not take that for «my account has none»:
/// the message waits, once and bounded, for a relay to tell it of the
/// record, and its own copy is sealed to the key of the account. Before
/// the change that copy went under NIP-44.
#[tokio::test]
async fn a_new_device_waits_for_the_record_of_its_account_before_it_seals_its_own_copy() {
    let asked: Arc<std::sync::Mutex<HashMap<String, usize>>> = Arc::default();
    let counter = asked.clone();
    let delay = Duration::from_millis(600);
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(Slow { asked: counter.clone(), delay, every: true })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (me_keys, vera) = (Keys::generate(), Keys::generate());
    let me = pk(&me_keys);
    let nsec = me_keys.secret_key().to_bech32().unwrap();
    let (_a_dir, a) = device(&url, &nsec).await;
    a.identity().pq_create().await.unwrap();
    until("A ready", || state_is(&a, PqState::Ready)).await;
    let (_, key) = my_key(&a).await;
    let secret = my_secret(&a).await;
    until("the record on the relay", || async { records_on(&url, &me).await == vec![(1, key.clone())] }).await;
    let old = ids(&wraps_on(&url, &me).await);

    // B: the same account, nothing of it here yet, and a relay that takes
    // its time over every question about key records.
    let (_b_dir, b) = device(&url, &nsec).await;
    friends(&b, &pk(&vera)).await;
    let at = std::time::Instant::now();
    b.dm_send_text(pk(&vera).as_hex(), "from the new device", None).await.unwrap();
    let first = at.elapsed();
    assert!(b.pq.answered_now(&me), "the send went on with the answer");
    assert_eq!(b.pq_key_of(&me).await.unwrap(), Some((key.clone(), 1)));
    until("my copy on the relay", || async {
        wraps_since(&url, &me, &old).await.iter().any(|e| said(&me_keys, Some(&secret), e).as_deref() == Some("from the new device"))
    })
    .await;
    for e in wraps_since(&url, &me, &old).await.iter() {
        assert_ne!(said(&me_keys, None, e).as_deref(), Some("from the new device"), "my copy under NIP-44");
    }
    // Known from then on: nothing waits for it again (no question is
    // made; the time is printed, not judged).
    let made = b.pq.questions.load(SeqCst);
    let at = std::time::Instant::now();
    b.dm_send_text(pk(&vera).as_hex(), "and again", None).await.unwrap();
    let again = at.elapsed();
    eprintln!("MEASURED: the first message of a new device {first:?}, the next {again:?}");
    assert_eq!(b.pq.questions.load(SeqCst), made, "the next message asked a relay again");
    a.shutdown().await;
    b.shutdown().await;
}

/// Decision D23 under the rule of 2026-12-07 (row 138 of §11 of
/// internal/pq-plan.md, round 2): when no relay tells the device of the
/// record of its account within the patience of a lookup, a message of a
/// person does not leave — «I know no key of my account» is not «my
/// account has none» — and the next one does not wait for the same
/// silence again: it is refused at once. Before the rule both went, their
/// copies under NIP-44. What the app sends by itself still takes what is
/// held, at once.
#[tokio::test]
async fn without_an_answer_about_its_account_a_message_is_refused_and_the_next_does_not_wait() {
    let asked: Arc<std::sync::Mutex<HashMap<String, usize>>> = Arc::default();
    let counter = asked.clone();
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(Slow { asked: counter.clone(), delay: Duration::from_secs(30), every: true })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (me_keys, vera) = (Keys::generate(), Keys::generate());
    let me = pk(&me_keys);
    let (_dir, a) = device(&url, &me_keys.secret_key().to_bech32().unwrap()).await;
    friends(&a, &pk(&vera)).await;
    let own_unknown = |sent: &Result<messenger_dm::MessageView>| matches!(sent, Err(MessengerError::Invalid(code)) if code == messenger_dm::OWN_KEY_UNKNOWN);

    let at = std::time::Instant::now();
    let refused = a.dm_send_text(pk(&vera).as_hex(), "into the silence", None).await;
    let first = at.elapsed();
    assert!(own_unknown(&refused), "{refused:?}");
    // The send came back and no relay had answered (the relay keeps each
    // question for thirty seconds): it was refused at the bound of the
    // question it waited for.
    assert!(!a.pq.answered_now(&me));
    let made = a.pq.questions.load(SeqCst);
    assert!(made >= 1, "nothing was asked at all");
    let at = std::time::Instant::now();
    let refused = a.dm_send_text(pk(&vera).as_hex(), "and again", None).await;
    let again = at.elapsed();
    eprintln!("MEASURED: a message when no relay answers about key records {first:?}, the next {again:?}");
    assert!(own_unknown(&refused), "{refused:?}");
    assert_eq!(a.pq.questions.load(SeqCst), made, "waited for the same silence again");
    assert!(texts(&a, &pk(&vera)).await.is_empty(), "nothing of them is stored");
    assert!(a.pq.wanted.lock().unwrap().contains_key(pk(&vera).as_hex()), "the loop asks behind from now on");
    // What the app sends by itself is sealed to no key, at once: it
    // waits for nobody and is not refused.
    assert_eq!(a.dm().seal_to_me(&me_keys).await.unwrap(), None);
    assert_eq!(a.dm().seal_to(&me_keys, &messenger_dm::DmPeer::home(pk(&vera)), Ask::Wait).await.unwrap().me, None);
    assert_eq!(a.pq.questions.load(SeqCst), made, "and nothing was asked for them");
    a.shutdown().await;
}

/// «An error is never no key»: a secret that could not be read is the
/// record's key when a record is kept, nothing when the store is closed
/// and no record is kept, and an error otherwise — never a NIP-44 copy
/// on a device that may hold a secret.
#[tokio::test]
async fn a_secret_that_does_not_read_is_never_taken_for_no_key_of_my_account() {
    let (_dir, rt) = offline().await;
    let me = rt.session_pubkey().await.unwrap();
    let me_keys = rt.session_keys().await.unwrap();
    let directory = Directory(rt.pq.clone());
    use messenger_dm::PqDirectory as _;
    assert_eq!(rt.pq.own_key(&me).await.unwrap(), None, "no secret, no record");

    // A stored secret that does not read, and no record: the error.
    rt.secrets().put(messenger_identity::PQ_SECRET_REF, &[0x01, 2, 3]).await.unwrap();
    *rt.pq.mine.lock().unwrap() = None;
    assert!(rt.pq.own_key(&me).await.is_err());
    assert!(directory.key_of(&me, &me, None, Ask::Held).await.is_err());
    assert!(rt.dm().seal_to_me(&me_keys).await.is_err(), "the send fails, it does not go under NIP-44");

    // With a record kept, the record is the answer.
    let key = fresh_key();
    heard(&rt, &record(&me_keys, &content(&key, 3), 1_000)).await;
    assert_eq!(rt.pq.own_key(&me).await.unwrap(), Some((key.clone(), 3)));
    assert_eq!(rt.dm().seal_to_me(&me_keys).await.unwrap(), Some(key));
}

/// No way down: a key kept is sealed to whatever the relays say after —
/// no record at all, a record of a lower generation with another key, a
/// deletion of the record — and with no relay to ask the send is as fast.
#[tokio::test]
async fn a_key_once_kept_is_sealed_to_whatever_the_relays_say_later() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, boris) = (Keys::generate(), Keys::generate());
    let secret = AccountSecret::generate().unwrap();
    let key = secret.kem().public_key().clone();
    let (_dir, a) = device(&url, &anna.secret_key().to_bech32().unwrap()).await;
    // Taken from a relay that is gone: this one never had the record.
    heard(&a, &record(&boris, &content(&key, 2), 1_000)).await;
    friends(&a, &pk(&boris)).await;

    let stale = || async {
        a.pq.asked.lock().unwrap().clear();
        sqlx::query("UPDATE msg_pq_keys SET confirmed_at = 0").execute(a.store().pool()).await.unwrap();
    };
    let hybrid_to_the_key = |n: usize| {
        let (url, boris, kem) = (url.clone(), boris.clone(), secret.kem());
        async move {
            until("the wraps on the relay", || async { wraps_on(&url, &pk(&boris)).await.len() >= n }).await;
            let all = wraps_on(&url, &pk(&boris)).await;
            assert!(all.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "a wrap under NIP-44 to a key kept");
            assert!(all.iter().all(|e| messenger_giftwrap::open(&boris, Some(&kem), e).is_ok()), "sealed to another key");
            all.len()
        }
    };

    // The relay says «no record».
    stale().await;
    assert_eq!(a.pq_key_ensure(&pk(&boris), None).await.unwrap(), Some((key.clone(), 2)));
    stale().await;
    a.dm_send_text(pk(&boris).as_hex(), "one", None).await.unwrap();
    let n = hybrid_to_the_key(1).await;

    // The relay holds a record of a lower generation with another key.
    put(&url, &record(&boris, &content(&fresh_key(), 1), 2_000)).await;
    stale().await;
    assert_eq!(a.pq_key_ensure(&pk(&boris), None).await.unwrap(), Some((key.clone(), 2)), "a lower generation is ignored");
    a.dm_send_text(pk(&boris).as_hex(), "two", None).await.unwrap();
    let n = hybrid_to_the_key(n + 1).await;

    // The record deleted by its author.
    let deletion = EventBuilder::new(Kind::from(5u16), "").tag(nostr::prelude::Tag::parse(["k", "10390"]).unwrap()).finalize(&boris).unwrap();
    put(&url, &deletion).await;
    stale().await;
    a.dm_send_text(pk(&boris).as_hex(), "three", None).await.unwrap();
    hybrid_to_the_key(n + 1).await;
    assert_eq!(a.pq_key_of(&pk(&boris)).await.unwrap(), Some((key, 2)));
    a.shutdown().await;

    // Off the network, on the device of the tests that are not about
    // the protection (`testing::log_in`: with nobody to ask, its relays
    // are taken to have said that nobody has a record): nothing is
    // waited for, and the message is queued under NIP-44 to a stranger.
    // The device of the app does not write to a stranger without the
    // word of the relays (`claim`).
    let (_dir, off) = offline().await;
    let stranger = pk(&Keys::generate());
    let sent = off.dm_send_text(stranger.as_hex(), "into the queue", None).await.unwrap();
    assert_eq!(sent.status, "queued");
    assert_eq!(sent.seal.as_deref(), Some("classical"));
    assert_eq!(off.pq_key_of(&stranger).await.unwrap(), None);
    off.shutdown().await;
}

/// The copies to myself are sealed to the key of my account. A second
/// device of the account that holds no secret keeps them, and what a peer
/// sealed to that key, as wraps that wait: `pq_pending` counts those of
/// others, `pq.pending` tells the changes, the chats show nothing of
/// them; what that device sends itself is sealed the same way and shown
/// at once. With the secret installed everything appears once, in the
/// order it was written, and nothing waits.
#[tokio::test]
async fn a_device_without_the_secret_keeps_the_wraps_and_shows_them_once_it_has_it() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (me_keys, boris, vera) = (Keys::generate(), Keys::generate(), Keys::generate());
    let nsec = me_keys.secret_key().to_bech32().unwrap();
    let me = pk(&me_keys);
    let (_a_dir, a) = device(&url, &nsec).await;
    a.identity().pq_create().await.unwrap();
    until("A ready", || state_is(&a, PqState::Ready)).await;
    let (_, k1) = my_key(&a).await;
    // What A wrote to its own devices before the account had a key is
    // NIP-44; what it wrote since (its presence goes out as soon as its
    // form moves) is not among these.
    let old = ids(&wraps_on(&url, &me).await.into_iter().filter(|e| !messenger_giftwrap::is_hybrid(&e.content)).collect::<Vec<_>>());

    let (_b_dir, b) = device(&url, &nsec).await;
    let mut ui = b.ui_events();
    until("B to be confirmed", || state_is(&b, PqState::NeedsConfirm { record_gen: 1 })).await;
    for rt in [&a, &b] {
        friends(rt, &pk(&boris)).await;
        friends(rt, &pk(&vera)).await;
    }
    let others = |rt: &MessengerRuntime| {
        let pool = rt.store().pool().clone();
        async move { sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM msg_pq_pending WHERE mine = 0").fetch_one(&pool).await.unwrap() as usize }
    };
    assert!(!b.pq_chat_protected(&me).await.unwrap(), "a device to be confirmed protects nothing yet");

    a.dm_send_text(pk(&boris).as_hex(), "one", None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    a.dm_send_text(pk(&boris).as_hex(), "two", None).await.unwrap();
    let from_vera = wrote(&url, &vera, &me, "from vera", &to_peer(&k1)).await;
    until("vera's on A", || async { texts(&a, &pk(&vera)).await == vec!["from vera".to_string()] }).await;

    // The two copies, vera's message, and whatever else A told its own
    // devices meanwhile: every one waits, and is counted. What B told its
    // own devices at its very first start waited for the record of the
    // account (decision D23) and is sealed to its key as well: kept, named
    // as B's own, and not counted.
    let kept = |rt: &MessengerRuntime| {
        let pool = rt.store().pool().clone();
        async move { sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM msg_pq_pending WHERE raw_json != ''").fetch_one(&pool).await.unwrap() as usize }
    };
    until("what came for the account waits on B", || async {
        let n = wraps_since(&url, &me, &old).await.iter().filter(|e| messenger_giftwrap::is_hybrid(&e.content)).count();
        others(&b).await >= 3 && kept(&b).await == n
    })
    .await;
    let waiting = b.pq_pending().await.unwrap();
    assert_eq!(waiting as usize, others(&b).await);
    assert!(texts(&b, &pk(&boris)).await.is_empty() && texts(&b, &pk(&vera)).await.is_empty(), "nothing of them is shown");
    assert!(!messenger_store::events_raw::contains(b.store(), &from_vera).await.unwrap(), "a wrap that waits was not taken");

    // What B sends itself: its copy is sealed to the key of the account,
    // which B cannot open; it is not counted, and the message is here.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    b.dm_send_text(pk(&boris).as_hex(), "from the second device", None).await.unwrap();
    let secret_of_a = my_secret(&a).await;
    let its_copy = || async {
        wraps_since(&url, &me, &old).await.into_iter().find(|e| said(&me_keys, Some(&secret_of_a), e).as_deref() == Some("from the second device"))
    };
    until("B's copy on the relay", || async { its_copy().await.is_some() }).await;
    let copy = its_copy().await.unwrap();
    assert!(messenger_giftwrap::is_hybrid(&copy.content), "B seals to the published key");
    let copy = EventId::parse(&copy.id.to_hex()).unwrap();
    until("B's copy came back to it", || async { pq_pending::waits(b.store(), &copy).await.unwrap().is_some_and(|w| w.kept) }).await;
    assert!(pq_pending::waits(b.store(), &copy).await.unwrap().unwrap().mine, "named as its own when it was made");
    assert_eq!(b.pq_pending().await.unwrap() as usize, others(&b).await, "its own copies are not counted");
    assert!(b.pq_pending().await.unwrap() >= waiting);
    assert_eq!(texts(&b, &pk(&boris)).await, vec!["from the second device".to_string()]);
    until("A has what B sent", || async { texts(&a, &pk(&boris)).await == vec!["one".to_string(), "two".to_string(), "from the second device".to_string()] }).await;

    let mut counts = Vec::new();
    while let Ok(ev) = ui.try_recv() {
        if ev.name == UI_EVENT_PQ_PENDING {
            counts.push(ev.payload["count"].as_u64().unwrap());
        }
    }
    assert_eq!(counts.last().copied(), Some(b.pq_pending().await.unwrap()), "{counts:?}");

    let secret = a.identity().pq().await.unwrap().unwrap().secret.to_bytes();
    b.identity().pq_install(*secret, 1).await.unwrap();
    until("nothing waits on B", || async { b.pq_pending().await.unwrap() == 0 }).await;
    until("B ready", || state_is(&b, PqState::Ready)).await;
    assert_eq!(
        texts(&b, &pk(&boris)).await,
        vec!["one".to_string(), "two".to_string(), "from the second device".to_string()],
        "once each, in the order written"
    );
    assert_eq!(texts(&b, &pk(&vera)).await, vec!["from vera".to_string()]);
    let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM msg_pq_pending").fetch_one(b.store().pool()).await.unwrap();
    assert_eq!(waiting, 0, "its own copy opened as well");
    let (mut told, mut opened) = (None, 0);
    while let Ok(ev) = ui.try_recv() {
        if ev.name == UI_EVENT_PQ_PENDING {
            told = ev.payload["count"].as_u64();
        }
        if ev.name == UI_EVENT_PQ_OPENED {
            opened += ev.payload["count"].as_u64().unwrap();
        }
    }
    assert_eq!(told, Some(0));
    // What opened late was never shown: vera's message is not read yet,
    // whatever its date; what I wrote myself on A is read. The page hears
    // of it once, by the number.
    assert_eq!(opened, 1, "the one message of somebody else");
    let unread = |peer: &Keys| {
        let (dm, chat) = (b.dm().clone(), messenger_store::chats::dm_chat_id(pk(peer).as_hex(), None));
        async move { dm.chat(&chat).await.unwrap().unwrap().unread }
    };
    assert_eq!(unread(&vera).await, 1);
    assert_eq!(unread(&boris).await, 0);
    a.shutdown().await;
    b.shutdown().await;
}

/// Decision D21. After the secret is made anew (a reset here, a greater
/// generation installed) a wrap sealed to the key before it, still on its
/// way, opens with the secret the device kept: the latest two. What is
/// sealed to the new key opens, my record and my own copies go to the new
/// key alone, and a wrap to a key this device does not hold waits, tried
/// once with everything it holds.
#[tokio::test]
async fn after_a_reset_what_was_sealed_to_the_keys_of_before_opens_and_nothing_is_sealed_to_them() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (me_keys, vera) = (Keys::generate(), Keys::generate());
    let me = pk(&me_keys);
    let (_dir, a) = device(&url, &me_keys.secret_key().to_bech32().unwrap()).await;
    a.identity().pq_create().await.unwrap();
    until("ready", || state_is(&a, PqState::Ready)).await;
    let (_, k1) = my_key(&a).await;
    friends(&a, &pk(&vera)).await;
    let before = wrote(&url, &vera, &me, "before the reset", &to_peer(&k1)).await;
    taken(&a, &[before]).await;

    // A reset: generation 2. What vera sealed to the first key meanwhile opens.
    a.identity().pq_reset().await.unwrap();
    let (g2, k2) = my_key(&a).await;
    assert_eq!(g2, 2);
    until("ready again", || state_is(&a, PqState::Ready)).await;
    let late = wrote(&url, &vera, &me, "to the first key after the reset", &to_peer(&k1)).await;
    let fresh = wrote(&url, &vera, &me, "to the second key", &to_peer(&k2)).await;
    taken(&a, &[late, fresh]).await;

    // A greater generation installed (another device made the secret
    // anew and confirmed this one): generation 3, the two before it kept.
    a.identity().pq_install([7u8; 32], 3).await.unwrap();
    let (g3, k3) = my_key(&a).await;
    assert_eq!(g3, 3);
    until("ready with the third", || state_is(&a, PqState::Ready)).await;
    let to_first = wrote(&url, &vera, &me, "to the first key after the third", &to_peer(&k1)).await;
    let to_second = wrote(&url, &vera, &me, "to the second key after the third", &to_peer(&k2)).await;
    let to_third = wrote(&url, &vera, &me, "to the third key", &to_peer(&k3)).await;
    taken(&a, &[to_first, to_second, to_third]).await;
    until("all of them are shown", || async {
        let mut shown = texts(&a, &pk(&vera)).await;
        shown.sort();
        shown
            == vec![
                "before the reset".to_string(),
                "to the first key after the reset".to_string(),
                "to the first key after the third".to_string(),
                "to the second key".to_string(),
                "to the second key after the third".to_string(),
                "to the third key".to_string(),
            ]
    })
    .await;
    let tag = a.pq.slot().tag().unwrap();
    assert_eq!(tag.matches('+').count(), 2, "the key of now and the two before it: {tag}");

    // A wrap to a key this device never held waits, tried with all three.
    let foreign = wrote(&url, &vera, &me, "to nobody's key", &to_peer(&fresh_key())).await;
    until("the foreign wrap waits, tried", || async { pq_pending::waits(a.store(), &foreign).await.unwrap().is_some_and(|w| w.tried.as_deref() == Some(tag.as_str())) }).await;
    looked(&a, 3).await;
    assert!(!messenger_store::events_raw::contains(a.store(), &foreign).await.unwrap());
    // It stays in the table and waits for nothing: this device holds the
    // secret of the account, and every key it has was tried.
    assert_eq!(pq_pending::count(a.store(), None).await.unwrap(), 1);
    assert_eq!(a.pq_pending().await.unwrap(), 0);

    // The third replacement drops the first secret: what is sealed to its
    // key from now on waits, and the second still opens.
    a.identity().pq_reset().await.unwrap();
    let (g4, k4) = my_key(&a).await;
    assert_eq!(g4, 4);
    until("ready with the fourth", || state_is(&a, PqState::Ready)).await;
    let lost = wrote(&url, &vera, &me, "to the first key, too late", &to_peer(&k1)).await;
    let kept = wrote(&url, &vera, &me, "to the second key, in time", &to_peer(&k2)).await;
    taken(&a, &[kept]).await;
    until("the wrap to the dropped key waits", || async { pq_pending::waits(a.store(), &lost).await.unwrap().is_some() }).await;
    assert!(!texts(&a, &pk(&vera)).await.contains(&"to the first key, too late".to_string()));

    // Nothing is sealed to an earlier key and none is published: the
    // relay holds the record of generation 4, and my own copy opens with
    // the secret of now and with no other.
    assert_eq!(a.pq_key_of(&me).await.unwrap(), Some((k4.clone(), 4)));
    until("the record of the fourth is out", || async { records_on(&url, &me).await == vec![(4, k4.clone())] }).await;
    let mine_before = ids(&wraps_on(&url, &me).await);
    a.dm_send_text(pk(&vera).as_hex(), "mine after", None).await.unwrap();
    let secret = my_secret(&a).await;
    until("my copy sealed to the new key", || async {
        wraps_since(&url, &me, &mine_before).await.iter().any(|e| said(&me_keys, Some(&secret), e).as_deref() == Some("mine after"))
    })
    .await;
    let earlier: Vec<veydan_pq::KemSecret> = a.identity().pq_earlier().await.unwrap().iter().map(|pq| pq.secret.kem()).collect();
    assert_eq!(earlier.len(), 2);
    for e in wraps_since(&url, &me, &mine_before).await.iter() {
        assert!(earlier.iter().all(|old| said(&me_keys, Some(old), e).is_none()), "a wrap of mine sealed to an earlier key");
    }

    // Another device of the account makes a later secret: this one is to
    // be confirmed, and what its keys did not open is what a confirmation
    // may open, so it counts again.
    assert_eq!(a.pq_pending().await.unwrap(), 0);
    let kept = pq_pending::count(a.store(), None).await.unwrap();
    assert!(kept >= 2, "{kept}");
    put(&url, &record(&me_keys, &content(&fresh_key(), 5), nostr::types::Timestamp::now().as_secs() + 2)).await;
    until("to be confirmed", || state_is(&a, PqState::NeedsConfirm { record_gen: 5 })).await;
    assert_eq!(a.pq_pending().await.unwrap(), kept as u64);
    a.shutdown().await;
}

/// A try of the waiting wraps is made when the keys are not the ones of
/// the last try, and again, after a wait that grows to a bound, while a
/// try leaves wraps unhandled; never without a key.
#[test]
fn a_try_that_left_wraps_unhandled_is_made_again_after_a_growing_wait() {
    let t0 = std::time::Instant::now();
    let key = Some("1:aa".to_string());
    let mut round = Round::default();
    assert!(!round.tries(&None, t0), "nothing to try with");
    assert!(round.tries(&key, t0), "the start of a session");
    round.tried(key.clone(), 0, t0);
    assert!(!round.tries(&key, t0 + Duration::from_secs(86_400)), "done with these keys");
    // Other keys: again; some unhandled: again after the first wait.
    let other = Some("2:bb+1:aa".to_string());
    assert!(round.tries(&other, t0));
    round.tried(other.clone(), 3, t0);
    assert!(!round.tries(&other, t0 + RETRY_BACKOFF[0] - Duration::from_millis(1)));
    assert!(round.tries(&other, t0 + RETRY_BACKOFF[0]));
    // Each failure in a row waits longer, up to the last step.
    let mut at = t0;
    for step in RETRY_BACKOFF.iter().skip(1).chain([RETRY_BACKOFF.last().unwrap(), RETRY_BACKOFF.last().unwrap()]) {
        round.tried(other.clone(), 1, at);
        assert!(!round.tries(&other, at + *step - Duration::from_millis(1)), "{step:?}");
        assert!(round.tries(&other, at + *step), "{step:?}");
        at += *step;
    }
    // Handled at last: nothing more until the keys change, and the count
    // of failures starts over.
    round.tried(other.clone(), 0, at);
    assert!(!round.tries(&other, at + Duration::from_secs(86_400)));
    round.tried(other.clone(), 1, at);
    assert!(round.tries(&other, at + RETRY_BACKOFF[0]));
    // The key is gone: nothing is tried, and one that comes is tried.
    round.tried(None, 0, at);
    assert!(!round.tries(&None, at + Duration::from_secs(86_400)));
    assert!(round.tries(&other, at));
}

// ─── Round 2 of the wraps (task По of internal/pq-plan.md) ──────────────────

/// A device of the key `nsec` on the relay `url` whose store holds the
/// secret `bytes` of `generation` before its session starts: a secret
/// taken offline (the twelve words, a backup), with no record of the
/// account kept here.
pub(crate) async fn device_with_secret(url: &str, nsec: &str, bytes: [u8; 32], generation: u32) -> (tempfile::TempDir, MessengerRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.relays().add_user(url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(nsec).await.unwrap();
    rt.identity().pq_install(bytes, generation).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    (dir, rt)
}

/// No record is published without a real answer. A device that holds a
/// secret and no record of its account, on relays that are connected and
/// say nothing in time: silence is not «they hold none» — a record of
/// kind 10390 is replaced by its date, so the one this device would sign
/// now would go over a newer generation of the account it has not heard
/// of. Nothing is queued, the device stays «not published», and the
/// relays are not asked again at every tick.
#[tokio::test]
async fn no_record_is_published_while_the_relays_are_connected_and_say_nothing() {
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(Slow { asked: Arc::default(), delay: Duration::from_secs(60), every: true })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let keys = Keys::generate();
    let me = pk(&keys);
    let (_dir, rt) = device_with_secret(&url, &keys.secret_key().to_bech32().unwrap(), [7; 32], 1).await;

    until("the relays were asked about the record of the account", || async { rt.pq.questions.load(SeqCst) >= 1 }).await;
    // The question ends unanswered (the relay keeps it for a minute), and
    // the loop goes round several times after it.
    until("the question ended without an answer", || async { rt.pq.own_unanswered.lock().unwrap().is_some() }).await;
    let made = rt.pq.questions.load(SeqCst);
    looked(&rt, 10).await;
    assert_eq!(settings::get(rt.store(), KEY_RECORD).await.unwrap(), None, "a record was signed into the silence");
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Unpublished);
    assert!(!rt.pq.answered_now(&me));
    assert_eq!(rt.pq.questions.load(SeqCst), made, "the silent relays are asked again at every tick");
    rt.shutdown().await;
}

/// The same device on a relay that answers, and the answer is a record
/// of a greater generation (the account made its secret anew elsewhere):
/// the device is one to be confirmed, publishes nothing, and the newer
/// record stays. Its bundle for the push handler says so.
#[tokio::test]
async fn a_device_with_an_older_secret_learns_of_the_newer_record_and_publishes_nothing() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let keys = Keys::generate();
    let me = pk(&keys);
    let newer = fresh_key();
    put(&url, &record(&keys, &content(&newer, 2), nostr::prelude::Timestamp::now().as_secs() - 3_600)).await;
    assert_eq!(records_on(&url, &me).await, vec![(2, newer.clone())]);

    let (_dir, rt) = device_with_secret(&url, &keys.secret_key().to_bech32().unwrap(), [7; 32], 1).await;
    until("the device is to be confirmed", || state_is(&rt, PqState::NeedsConfirm { record_gen: 2 })).await;
    looked(&rt, 10).await;
    assert_eq!(rt.pq_state().await.unwrap(), PqState::NeedsConfirm { record_gen: 2 });
    assert_eq!(settings::get(rt.store(), KEY_RECORD).await.unwrap(), None, "nothing signed");
    assert_eq!(records_on(&url, &me).await, vec![(2, newer)], "the newer record stays");
    // The push handler is told the device waits for the secret: a hybrid
    // wrap its older secret does not open is told as something that came.
    let bundle = rt.notify_bundle().await.unwrap().unwrap();
    assert_eq!(bundle.pq_state.as_deref(), Some(messenger_notify::PQ_STATE_WAIT));
    assert!(bundle.pq().unwrap().is_some() && bundle.sealed_waits(true));
    rt.shutdown().await;
}

/// The word of the bundle for the push handler follows the state: none
/// on a device that holds no secret, none on one that holds the secret of
/// its account, «wait» on one to be confirmed — and the fingerprint the
/// app polls changes with it, so the bundle is written anew.
#[tokio::test]
async fn the_bundle_of_the_push_handler_says_when_the_device_is_to_be_confirmed() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let (_a_dir, a) = device(&url, &nsec).await;
    let none = a.notify_bundle().await.unwrap().unwrap();
    assert!(none.pq_state.is_none() && none.pq().unwrap().is_none() && none.sealed_waits(false));
    a.identity().pq_create().await.unwrap();
    until("A ready", || state_is(&a, PqState::Ready)).await;
    let ready = a.notify_bundle().await.unwrap().unwrap();
    assert!(ready.pq_state.is_none() && ready.pq().unwrap().is_some());
    assert!(!ready.sealed_waits(true), "what the keys of a ready device do not open is nothing");
    let print_ready = a.notify_fingerprint().await.unwrap().unwrap();

    // Another device makes the secret anew: A is to be confirmed, with
    // the secret it had.
    let (_b_dir, b) = device(&url, &nsec).await;
    until("B to be confirmed", || state_is(&b, PqState::NeedsConfirm { record_gen: 1 })).await;
    let waiting = b.notify_bundle().await.unwrap().unwrap();
    assert_eq!(waiting.pq_state.as_deref(), Some(messenger_notify::PQ_STATE_WAIT));
    let secret = a.identity().pq().await.unwrap().unwrap().secret.to_bytes();
    b.identity().pq_install(*secret, 1).await.unwrap();
    until("B ready", || state_is(&b, PqState::Ready)).await;
    b.identity().pq_reset().await.unwrap();
    until("A to be confirmed", || state_is(&a, PqState::NeedsConfirm { record_gen: 2 })).await;
    let stale = a.notify_bundle().await.unwrap().unwrap();
    assert_eq!(stale.pq_state.as_deref(), Some(messenger_notify::PQ_STATE_WAIT));
    assert!(stale.pq().unwrap().is_some() && stale.sealed_waits(true));
    assert_ne!(a.notify_fingerprint().await.unwrap().unwrap(), print_ready, "the app writes the bundle anew");
    a.shutdown().await;
    b.shutdown().await;
}

/// The pass over what an earlier build marked as seen is made again
/// after a growing wait when it failed, and not once it was made.
#[test]
fn a_pass_that_failed_is_made_again_after_a_growing_wait() {
    let t0 = std::time::Instant::now();
    let mut round = Round::default();
    assert!(round.passes(t0), "the start of a session");
    let mut at = t0;
    for step in RETRY_BACKOFF.iter().chain([RETRY_BACKOFF.last().unwrap(), RETRY_BACKOFF.last().unwrap()]) {
        round.passed(false, at);
        assert!(!round.passes(at), "not at the very next tick");
        assert!(!round.passes(at + *step - Duration::from_millis(1)), "{step:?}");
        assert!(round.passes(at + *step), "{step:?}");
        at += *step;
    }
    round.passed(true, at);
    assert!(!round.passes(at + Duration::from_secs(86_400)), "made: not again in this session");
}

/// A DM handler that keeps the texts that reached it.
#[derive(Default)]
struct Texts(std::sync::Mutex<Vec<String>>);

#[async_trait]
impl messenger_core::Handler<messenger_core::DmInbound> for Texts {
    async fn handle(&self, dm: messenger_core::DmInbound, _: &Context) -> Result<Vec<Effect>> {
        self.0.lock().unwrap().push(dm.content);
        Ok(vec![])
    }
}

struct NoSink;

#[async_trait]
impl messenger_ingress::EffectSink for NoSink {
    async fn send(&self, _: Outbound) -> Result<messenger_core::Ack> {
        Err(MessengerError::Transport("nothing is sent in this test".into()))
    }
    fn emit(&self, _: UiEvent) {}
    fn notify(&self, _: messenger_core::Notice) {}
}

/// A store that fails under the one-time pass over what earlier builds
/// marked as seen does not stand in the way of the try: a device whose
/// secret came opens what waited for it at that very tick, the failure
/// is not met again at every tick, and the pass is made once the store
/// takes it.
#[tokio::test]
async fn a_pass_that_fails_does_not_keep_the_waiting_wraps_closed() {
    // No session: the loop of this test is the only one.
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    let (me_keys, vera) = (Keys::generate(), Keys::generate());
    let me = pk(&me_keys);
    rt.identity().import_nsec(&me_keys.secret_key().to_bech32().unwrap()).await.unwrap();
    let store = rt.store().clone();
    let heard = Arc::new(Texts::default());
    let dispatcher = Arc::new(messenger_ingress::Dispatcher::new().with_dm(heard.clone()));
    let ctx = Context { my_pubkey: me.clone(), session_started_at: Timestamp(0), clock: Arc::new(SystemClock) };
    let (_tx, rx) = tokio::sync::mpsc::channel(1);
    let lp = messenger_ingress::IngressLoop::spawn(rx, store.clone(), Some(me_keys.clone()), rt.pq.slot(), dispatcher, ctx, Arc::new(NoSink), None);
    let ingress = lp.ingress();
    let waiting = || async { sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM msg_pq_pending").fetch_one(store.pool()).await.unwrap() };

    // A message sealed to the key of a secret that is not here yet.
    let secret = AccountSecret::from_bytes([7; 32]);
    let wrap = {
        use nostr::prelude::{EventBuilder, FinalizeUnsignedEvent, Tag};
        let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, "while the secret was away")
            .tag(Tag::public_key(me_keys.public_key()))
            .finalize_unsigned(vera.public_key());
        rumor.ensure_id();
        messenger_giftwrap::gift_wrap(&vera, &me_keys.public_key(), Some(secret.kem().public_key()), rumor, vec![]).unwrap()
    };
    assert_eq!(ingress.process(raw_of(&wrap)).await, messenger_ingress::Processed::Sealed);
    assert_eq!(waiting().await, 1);

    // The store refuses what the pass writes.
    sqlx::query("CREATE TRIGGER no_seen_pass BEFORE INSERT ON msg_settings WHEN NEW.key = 'pq.seen_pass' BEGIN SELECT RAISE(ABORT, 'the pass is refused'); END")
        .execute(store.pool())
        .await
        .unwrap();
    assert!(ingress.reclaim_seen().await.is_err(), "the pass fails on this store");
    let mut round = Round::default();
    rt.pq.retry_pending(&ingress, &me, &mut round).await.unwrap();
    assert!(!round.seen_pass && round.seen_pass_failures == 1, "the pass failed and waits");
    assert!(heard.0.lock().unwrap().is_empty(), "no key yet");

    // The secret comes: the wrap opens at the next tick, pass or no pass.
    rt.identity().pq_install([7; 32], 1).await.unwrap();
    rt.pq.mine().await.unwrap();
    rt.pq.retry_pending(&ingress, &me, &mut round).await.unwrap();
    assert_eq!(*heard.0.lock().unwrap(), vec!["while the secret was away".to_string()]);
    assert_eq!(waiting().await, 0);
    assert_eq!(round.seen_pass_failures, 1, "the pass was not tried again at once");

    // The store takes it again, and the wait of the pass is over.
    sqlx::query("DROP TRIGGER no_seen_pass").execute(store.pool()).await.unwrap();
    rt.pq.retry_pending(&ingress, &me, &mut round).await.unwrap();
    assert!(!round.seen_pass, "still waiting its time");
    round.seen_pass_at = Some(std::time::Instant::now());
    rt.pq.retry_pending(&ingress, &me, &mut round).await.unwrap();
    assert!(round.seen_pass && round.seen_pass_failures == 0);
    assert_eq!(settings::get(&store, "pq.seen_pass").await.unwrap().as_deref(), Some("done"));
    drop(lp);
    rt.shutdown().await;
}

/// Under the gate of the ingress nothing waits for a relay: a wrap to my
/// own account asked for there before a relay told this device of its
/// record is refused (never sealed to «no key», decision D23), and a
/// peer's key is what is held. Outside the gate the same question waits,
/// once and bounded.
#[tokio::test]
async fn under_the_gate_of_the_ingress_no_question_about_a_key_waits_for_a_relay() {
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(Slow { asked: Arc::default(), delay: Duration::from_secs(60), every: true })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (me_keys, vera) = (Keys::generate(), Keys::generate());
    let me = pk(&me_keys);
    let (_dir, a) = device(&url, &me_keys.secret_key().to_bech32().unwrap()).await;
    let directory = Directory(a.pq.clone());
    let own = |ask: Ask| {
        let (directory, me) = (&directory, &me);
        async move { messenger_dm::PqDirectory::key_of(directory, me, me, None, ask).await }
    };
    assert!(!a.pq.own_classical(&me).await);

    // Under the gate: refused at once, whatever the loop of the session
    // asked meanwhile; a question that does not wait is answered as ever.
    use messenger_core::inbound::as_gated;
    let refused = as_gated(own(Ask::Wait)).await.unwrap_err().to_string();
    assert!(refused.contains(OWN_UNKNOWN), "{refused}");
    assert!(as_gated(a.dm().wrap_own(&me_keys, "{}", 1_700_000_000)).await.is_err(), "no note to my devices is built there");
    assert_eq!(as_gated(own(Ask::Held)).await.unwrap(), None);
    // A peer nobody heard of: what is held (the question runs behind).
    let peer = as_gated(messenger_dm::PqDirectory::key_of(&directory, &me, &pk(&vera), None, Ask::Wait)).await.unwrap();
    assert_eq!(peer, None);

    // Outside the gate the question about my account waits, bounded, and
    // then says «none».
    assert_eq!(own(Ask::Wait).await.unwrap(), None);
    assert!(a.pq.questions.load(SeqCst) >= 1);
    // Still not known (nobody answered): still refused under the gate.
    assert!(!a.pq.own_classical(&me).await);
    assert!(as_gated(own(Ask::Wait)).await.is_err());
    a.shutdown().await;
}

/// No handler builds a note to my own devices under the gate of the
/// ingress, nor waits there for the record of my account (row 95 of
/// internal/pq-plan.md; at run time `Directory::key_of` refuses it,
/// `pq_own_unknown`). Read from the sources of the engine and the SDK
/// (the tests, the scenarios, the testkit and the tools are not read):
///
/// - every place that builds such a note or asks for my key with
///   `Ask::Wait` is one of [`KNOWN`] below, each with why it is outside
///   the gate, and every entry of the list is still there: a new place
///   fails here until somebody says why it may be;
/// - the crates whose code handles events (calls, contacts, groups,
///   presence, notify) and every other file with an `impl … Handler<` or
///   the bridge of the groups hold none of these places but the one of
///   the calls, and call none of the senders of the list by name;
/// - the calls hand their note out of the handler: `OwnNotes::tell`
///   spawns the task that seals it (a spawned task does not carry the
///   gate).
///
/// What it does not do: follow callers. A handler that reaches a listed
/// sender through a function of another name (a message sent by the DM
/// service on its own while it handles an event, say) is not seen here;
/// the refusal at run time stays the last word.
#[test]
fn no_handler_builds_a_note_to_my_devices_under_the_gate() {
    const PATTERNS: [&str; 10] = [
        ".wrap_own(",
        ".wrap_own_on(",
        ".wrap_own_now(",
        ".seal_to_me(",
        ".seal_for_message(",
        "keynotes::wrap_own_now(",
        "wrap::wrap_own_on_to(",
        "wrap::wrap_own(",
        "Ask::Wait",
        "Ask::Note",
    ];
    // (file, function, why it is not under the gate)
    const KNOWN: [(&str, &str, &str); 21] = [
        ("calls/src/service.rs", "seal", "OwnNotes::seal, run by the task OwnNotes::tell spawns"),
        ("dm/src/service.rs", "seal_to_me", "the builder itself: Held in the turn, Wait elsewhere"),
        ("dm/src/service.rs", "wrap_own", "the builder itself"),
        ("dm/src/service.rs", "wrap_own_on", "the builder itself"),
        ("dm/src/service.rs", "wrap_own_now", "the builder itself"),
        ("dm/src/media.rs", "media_placeholder", "a file a person sends, before its upload"),
        ("dm/src/service.rs", "seal_for_message", "a message a person sends"),
        ("dm/src/service.rs", "seal_for_note", "the builder itself: Held in the turn, and the directory answers Held under the gate"),
        ("dm/src/service.rs", "prepare_visible_with", "a message a person sends"),
        ("dm/src/service.rs", "prepare_edit_with", "an edit a person makes"),
        ("dm/src/service.rs", "prepare_delete", "a deletion a person makes"),
        ("runtime/src/cards.rs", "queue_own", "the tick of the session and a command"),
        ("runtime/src/lib.rs", "tell_own_devices", "a command (read, removed for me)"),
        ("runtime/src/pqkeys.rs", "key_of", "the directory itself: refuses under the gate"),
        ("runtime/src/pqkeys.rs", "pq_seal_key", "a command of the host"),
        ("runtime/src/pqkeys.rs", "pq_seal_key_by_word", "a command of the host: the keeper of a channel hands over on its turn"),
        ("runtime/src/presence.rs", "tell_devices_if_owed", "the presence driver's own task"),
        ("runtime/src/reactions.rs", "tell_own", "the tick of the session and its close"),
        ("runtime/src/tempkey.rs", "send_own_note_classic", "the link of a device, a command"),
        ("runtime/src/tempkey.rs", "send_own_note_now", "the link of a device, a command"),
        ("runtime/src/ui_prefs.rs", "send_ui_prefs_if_due", "the tick of the session and its close"),
    ];
    const SENDERS: [&str; 14] = [
        "tell_own_devices(",
        "send_own_note_now(",
        "send_own_note_classic(",
        "tell_devices_if_owed(",
        "queue_own(",
        "tell_own(",
        "send_ui_prefs_if_due(",
        "send_own_profile_if_due(",
        "send_emoji_snapshot(",
        "dm.prepare_",
        "dm().prepare_",
        "dm.send_",
        "dm().send_",
        "flush_receipts(",
    ];
    const HANDLING: [&str; 5] = ["calls/src/", "contacts/src/", "groups/src/", "presence/src/", "notify/src/"];

    fn skipped(path: &std::path::Path) -> bool {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        name == "tests.rs" || name == "testkit.rs" || name.ends_with("_tests.rs") || name.starts_with("scenarios")
            || path.components().any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "scenarios" | "testkit" | "bin" | "bench" | "target" | "stand")))
    }
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") && !skipped(&path) {
                out.push(path);
            }
        }
    }
    /// The code of a file without its module of tests and its comments,
    /// line by line, each with the function it stands in.
    fn code(text: &str) -> Vec<(String, String)> {
        let lines: Vec<&str> = text.lines().collect();
        let mut out = Vec::new();
        let mut function = String::new();
        for (i, line) in lines.iter().enumerate() {
            if line.trim() == "#[cfg(test)]" && lines.get(i + 1).is_some_and(|next| next.trim_start().starts_with("mod ") || next.trim_start().starts_with("pub(crate) mod ")) {
                break;
            }
            let line = line.split("//").next().unwrap_or("");
            if let Some(at) = line.find("fn ") {
                let name: String = line[at + 3..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                if !name.is_empty() && (at == 0 || !line.as_bytes()[at - 1].is_ascii_alphanumeric()) {
                    function = name;
                }
            }
            out.push((function.clone(), line.to_string()));
        }
        out
    }

    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let messenger = here.join("..");
    let mut files = Vec::new();
    for root in [messenger.clone(), here.join("../../../sdk/src"), here.join("../../../sdk/vbridge/src")] {
        walk(&root, &mut files);
    }
    let files: Vec<(String, String)> = files
        .into_iter()
        .filter(|p| p.components().any(|c| c.as_os_str() == "src"))
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            let name = p.strip_prefix(&messenger).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| p.to_string_lossy().into_owned());
            (name, text)
        })
        .collect();
    assert!(files.len() > 150, "the sources are here: {}", files.len());
    assert!(files.iter().any(|(n, _)| n == "calls/src/service.rs") && files.iter().any(|(n, _)| n == "dm/src/handler.rs"), "the handlers are read");

    let mut found: Vec<(String, String)> = Vec::new();
    let mut wrong = Vec::new();
    for (name, text) in &files {
        let handling = HANDLING.iter().any(|h| name.starts_with(h)) || text.lines().any(|l| l.starts_with("impl") && (l.contains("Handler<") || l.contains("GroupPq for")));
        for (function, line) in code(text) {
            for p in PATTERNS {
                let defines = line.contains(&format!("fn {}", p.trim_start_matches('.').trim_end_matches('(')));
                if line.contains(p) && !defines {
                    if !KNOWN.iter().any(|(f, func, _)| f == name && *func == function) {
                        wrong.push(format!("{name} ({function}): {} — not in the list", line.trim()));
                    }
                    found.push((name.clone(), function.clone()));
                    if handling && !(name == "calls/src/service.rs" && function == "seal") && name != "runtime/src/pqkeys.rs" {
                        wrong.push(format!("{name} ({function}): {} — in the code that handles events", line.trim()));
                    }
                }
            }
            if handling {
                for s in SENDERS {
                    if line.contains(s) && !line.contains(&format!("fn {s}")) {
                        wrong.push(format!("{name} ({function}): {} — a sender of a note to my devices, called where events are handled", line.trim()));
                    }
                }
            }
        }
    }
    for (file, function, why) in KNOWN {
        assert!(found.iter().any(|(f, func)| f == file && func == function), "{file} ({function}, «{why}») is gone: take it off the list");
    }
    let calls = &files.iter().find(|(n, _)| n == "calls/src/service.rs").unwrap().1;
    let tell: Vec<String> = code(calls).into_iter().filter(|(f, _)| f == "tell").map(|(_, l)| l).collect();
    if !tell.iter().any(|l| l.contains("tokio::spawn(")) {
        wrong.push("calls/src/service.rs (tell): OwnNotes::tell no longer hands the note out of the handler".into());
    }
    assert!(wrong.is_empty(), "a note to my devices built where an event may be handled:\n{}", wrong.join("\n"));
}

mod account;
mod claim;
mod clock;
mod enable;
pub(crate) mod families;
mod queue;
mod quorum;
mod safety;
mod session;
mod vault;

/// The keyring lent to a builder of wraps outside the messenger (the notes
/// of the channels, task 6 of internal/pq-plan.md) answers what the
/// messenger's own builders get: the key of my account once the secret is
/// here, nothing for somebody whose key is not held, the keys the device
/// opens with; and a runtime that is gone answers an error, never «no
/// key».
#[tokio::test]
async fn the_keyring_lent_outside_answers_as_the_directory_of_the_messenger() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let (_dir, rt) = device(&url, &nsec).await;
    let rt = Arc::new(rt);
    let me = rt.session_pubkey().await.unwrap();
    let me_x = nostr::key::PublicKey::from_hex(me.as_hex()).unwrap();
    let ring = rt.pq_keyring();
    assert!(ring.held().is_none(), "no secret, nothing to open with");
    assert_eq!(ring.seal_key(&me_x, false).await.unwrap(), None);

    rt.identity().pq_create().await.unwrap();
    let (_, mine) = my_key(&rt).await;
    until("the slot holds the secret", || async { ring.held().is_some() }).await;
    assert_eq!(ring.held().unwrap().kem.public_key(), &mine);
    assert_eq!(ring.seal_key(&me_x, false).await.unwrap(), Some(mine.clone()), "my copies to my key");
    assert_eq!(rt.pq_seal_key(&me, true).await.unwrap(), Some(mine));
    let stranger = Keys::generate().public_key();
    assert_eq!(ring.seal_key(&stranger, false).await.unwrap(), None, "nobody's key is held");

    // Somebody's record comes: from now on the key, for good.
    let anna = Keys::generate();
    let key = fresh_key();
    heard(&rt, &record(&anna, &content(&key, 1), now() as u64)).await;
    assert_eq!(ring.seal_key(&anna.public_key(), false).await.unwrap(), Some(key));

    let keep = ring.clone();
    rt.shutdown().await;
    drop(rt);
    assert!(keep.seal_key(&anna.public_key(), false).await.is_err(), "a runtime that is gone seals nothing");
    assert!(keep.held().is_none());
}

/// The share of a Recovery Key (internal/cloud-recovery.md 8.7): whether
/// it would leave hybrid is told after a real answer of the relays — a
/// record there is «hybrid», an answer without one is «NIP-44», no answer
/// is an error and never «NIP-44» — and a share decided hybrid leaves in
/// the hybrid wrap or does not leave at all.
#[tokio::test]
async fn a_share_of_a_recovery_key_leaves_hybrid_or_not_at_all() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, boris, cid) = (Keys::generate(), Keys::generate(), Keys::generate());
    let boris_kem = AccountSecret::generate().unwrap().kem();
    put(&url, &record(&boris, &content(boris_kem.public_key(), 1), 1_000)).await;
    let (_dir, a) = device(&url, &anna.secret_key().to_bech32().unwrap()).await;
    // Asked while Boris is nobody to this device yet: nothing looked for
    // his key then. Once he is an approved contact the loop of presence
    // sends him its key by itself, and the key of his record is asked for
    // behind that note (`PresenceDriver::announce_if_due`,
    // `PqKeys::ensure_behind`): asked after it, «nothing held» was true
    // only while that lookup had not ended.
    assert!(!a.peer_note_hybrid(&pk(&boris), false).await.unwrap(), "what is held, nothing asked");
    for peer in [&boris, &cid] {
        friends(&a, &pk(peer)).await;
        messenger_store::contacts::add(a.store(), &peer.public_key().to_hex(), None).await.unwrap();
    }

    assert!(a.peer_note_hybrid(&pk(&boris), true).await.unwrap(), "the relay told of the record");
    assert!(a.peer_note_hybrid(&pk(&boris), false).await.unwrap(), "kept since");
    assert!(!a.peer_note_hybrid(&pk(&cid), true).await.unwrap(), "the relay answered: no record");

    let share = messenger_core::Envelope::new("recovery.share").with("share", "AQID");
    assert!(a.send_peer_note_sealed(&pk(&boris), &share, None, true).await.unwrap());
    // Other notes to a new contact (the key of presence) may be wrapped
    // before Boris's record was learnt, in NIP-44: the share is a hybrid
    // wrap that opens as one with his key, and no classical wrap to him
    // holds a share.
    let shares_to_boris = |hybrid: bool| {
        let (url, boris, kem) = (url.clone(), boris.clone(), &boris_kem);
        async move {
            wraps_on(&url, &pk(&boris))
                .await
                .iter()
                .filter(|e| messenger_giftwrap::is_hybrid(&e.content) == hybrid)
                .filter(|e| {
                    let kems = if hybrid { messenger_giftwrap::Kems::from(Some(kem)) } else { messenger_giftwrap::Kems::NONE };
                    messenger_dm::keynotes::open_wrap_with(&boris, kems, e).is_some_and(|n| n.envelope.t == "recovery.share")
                })
                .count()
        }
    };
    until("the hybrid share on the relay", || async { shares_to_boris(true).await == 1 }).await;
    assert_eq!(shares_to_boris(false).await, 0, "no share to Boris in NIP-44");
    let refused = a.send_peer_note_sealed(&pk(&cid), &share, None, true).await;
    assert!(matches!(refused, Err(MessengerError::Invalid(m)) if m == "not_hybrid"));
    // Without `hybrid_only` the note goes as it may (D5), and says so.
    assert!(!a.send_peer_note_sealed(&pk(&cid), &share, None, false).await.unwrap());
    // Other notes go to a new contact too (the key of presence): the
    // shares among the wraps are counted, opened as Cid opens them.
    let shares_to_cid = || async {
        wraps_on(&url, &pk(&cid))
            .await
            .iter()
            .filter(|e| {
                messenger_dm::keynotes::open_wrap_with(&cid, messenger_giftwrap::Kems::NONE, e)
                    .is_some_and(|n| n.envelope.t == "recovery.share")
            })
            .count()
    };
    until("the classical share on the relay", || async { shares_to_cid().await > 0 }).await;
    assert_eq!(shares_to_cid().await, 1, "the refused one never left");
    a.shutdown().await;

    // No relay: no answer, and no «NIP-44» for it.
    let (_dir, quiet) = offline().await;
    friends(&quiet, &pk(&cid)).await;
    assert!(matches!(quiet.peer_note_hybrid(&pk(&cid), true).await, Err(MessengerError::Transport(_))));
    assert!(!quiet.peer_note_hybrid(&pk(&cid), false).await.unwrap());
    quiet.shutdown().await;
}
