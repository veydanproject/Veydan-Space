// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The secret of the account on its way (`crate::pqaccount`, task 2д-2 of
//! internal/pq-plan.md): turned on, taken, made anew, carried by a link
//! and by a backup, on local relays.

use super::*;
use crate::pqaccount::{code, code_of, PqAdopted, PqHolding, PqOrigin, RESET_WORD};
use crate::tempkey::{self, LinkOffer, LinkPurpose};
use messenger_core::envelope::{Envelope, KIND_OWN_RUMOR, T_DEVICE_LINK, T_DEVICE_LINK_DONE};

fn refused<T: std::fmt::Debug>(r: Result<T>) -> Option<&'static str> {
    code_of(&r.unwrap_err())
}

fn nsec_of(keys: &Keys) -> String {
    keys.secret_key().to_bech32().unwrap()
}

/// A runtime without an identity, the servers of the project chosen and
/// named by a manifest of the test as the relay `url` alone: a device
/// before its account came. No session runs without an identity.
async fn bare(url: &str) -> (tempfile::TempDir, MessengerRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let rt = tempkey::tests::runtime(dir.path()).await;
    crate::servers::use_veydan_offline(&rt).await;
    tempkey::tests::on_the_relay(&rt, url).await;
    (dir, rt)
}

/// The session started, now that the account is on the device.
async fn go(rt: &MessengerRuntime) {
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
}

/// A device of the key `nsec` on the servers of the project, which are
/// the relay `url`: its session runs there, and a link goes there.
async fn linked(url: &str, nsec: &str) -> (tempfile::TempDir, MessengerRuntime) {
    let (dir, rt) = bare(url).await;
    rt.identity().import_nsec(nsec).await.unwrap();
    go(&rt).await;
    (dir, rt)
}

/// The ids of the key records of `author` on the relay `url`.
async fn record_ids(url: &str, author: &PubKey) -> Vec<String> {
    let pool = pool_on(url).await;
    let found = pool.fetch(&filters::pq_keys(std::slice::from_ref(author)), &Scope::Own, Duration::from_secs(3)).await.unwrap();
    pool.shutdown().await;
    found.iter().filter_map(|j| j["id"].as_str().map(str::to_string)).collect()
}

async fn secret_of(rt: &MessengerRuntime) -> (u32, [u8; 32]) {
    let pq = rt.identity().pq().await.unwrap().unwrap();
    (pq.generation, *pq.secret.to_bytes())
}

fn now() -> i64 {
    SystemClock.now().secs()
}

/// A key backup made on `rt` under «a password» and said by the person to
/// be kept, by the names the making gave it: the string.
async fn kept_backup(rt: &MessengerRuntime) -> String {
    let made = rt.pq_backup_export("a password").await.unwrap();
    rt.pq_backup_kept(made.generation, made.mark.as_deref()).await.unwrap();
    made.line
}

/// Flow A. The person turns the protection on: the relays are asked,
/// nothing is there, the secret is made and its record published; a
/// second call makes nothing.
#[tokio::test]
async fn the_protection_is_turned_on_once() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_dir, rt) = device(&url, &nsec_of(&Keys::generate())).await;
    let me = rt.session_pubkey().await.unwrap();
    assert!(matches!(rt.pq_holding().await.unwrap(), PqHolding::None));

    let on = rt.pq_enable().await.unwrap();
    assert!(on.created);
    assert_eq!(on.state, PqState::Ready, "the record came back before the answer");
    let (g1, k1) = my_key(&rt).await;
    assert_eq!(g1, 1);
    assert_eq!(records_on(&url, &me).await, vec![(1, k1.clone())]);
    let PqHolding::Secret(carried) = rt.pq_holding().await.unwrap() else { panic!("a holder") };
    assert_eq!((carried.generation, *carried.secret()), secret_of(&rt).await);
    assert_eq!(serde_json::to_value(on).unwrap(), serde_json::json!({ "state": "ready", "created": true }));

    let changes = rt.identity().pq_changes();
    let ids = record_ids(&url, &me).await;
    let again = rt.pq_enable().await.unwrap();
    assert!(!again.created);
    assert_eq!(again.state, PqState::Ready);
    assert_eq!(rt.identity().pq_changes(), changes, "nothing was written");
    assert_eq!(my_key(&rt).await, (1, k1));
    looked(&rt, 3).await;
    assert_eq!(record_ids(&url, &me).await, ids, "and nothing published");
    rt.shutdown().await;
}

/// Flow A. An account whose record is on the relays is not given a second
/// secret: the device is told to be confirmed, also when it never saw the
/// record (the relays are asked at the call, not the memory alone).
#[tokio::test]
async fn an_account_with_a_record_is_not_given_a_second_secret() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let nsec = nsec_of(&Keys::generate());
    let (_a_dir, a) = device(&url, &nsec).await;
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    let me = a.session_pubkey().await.unwrap();

    let (_b_dir, b) = device(&url, &nsec).await;
    until("B saw the record", || state_is(&b, PqState::NeedsConfirm { record_gen: 1 })).await;
    assert_eq!(refused(b.pq_enable().await), Some(code::NEEDS_CONFIRM), "from what it keeps");
    // The memory of the device emptied: the question to the relays alone.
    sqlx::query("DELETE FROM msg_pq_keys WHERE pubkey = ?").bind(me.as_hex()).execute(b.store().pool()).await.unwrap();
    assert_eq!(refused(b.pq_enable().await), Some(code::NEEDS_CONFIRM), "from what the relays say now");
    assert!(pq_keys::get(b.store(), me.as_hex()).await.unwrap().is_some(), "what they said is kept");
    assert!(b.identity().pq().await.unwrap().is_none(), "nothing was created");
    assert!(matches!(b.pq_holding().await.unwrap(), PqHolding::Unconfirmed { record_gen: 1 }));
    assert_eq!(records_on(&url, &me).await.len(), 1);
    a.shutdown().await;
    b.shutdown().await;
}

/// Flow A. Without the relays nothing is created: «try again».
#[tokio::test]
async fn without_the_relays_the_protection_is_not_turned_on() {
    let (_dir, rt) = offline().await;
    let before = rt.identity().pq_changes();
    assert_eq!(refused(rt.pq_enable().await), Some(code::RELAYS_UNREACHABLE));
    assert!(rt.identity().pq().await.unwrap().is_none());
    assert_eq!(rt.identity().pq_changes(), before);
    assert_eq!(refused(rt.pq_reset_account(RESET_WORD).await), Some(code::RELAYS_UNREACHABLE));
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Off);
    rt.shutdown().await;
}

/// A device of the key `nsec` on the relay `url` that made a secret of
/// generation 1 before its session started, as a device that asked the
/// relays and heard «none» does: what its session does with it is the
/// test's to start ([`go`]).
async fn made(url: &str, nsec: &str) -> (tempfile::TempDir, MessengerRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.relays().add_user(url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(nsec).await.unwrap();
    rt.identity().pq_create().await.unwrap();
    (dir, rt)
}

/// Two devices of one account that made a secret each under generation 1,
/// in the order the rule of the ratchet gives them: the one whose key
/// stands, then the one that yields. Neither session runs yet.
async fn two_made(url: &str, nsec: &str) -> [(tempfile::TempDir, MessengerRuntime); 2] {
    let (x, y) = (made(url, nsec).await, made(url, nsec).await);
    let (kx, ky) = (my_key(&x.1).await.1, my_key(&y.1).await.1);
    assert_ne!(kx, ky, "two secrets under one generation");
    if pq_keys::outranks(kx.as_bytes(), ky.as_bytes()) {
        [x, y]
    } else {
        [y, x]
    }
}

/// What two devices that made a secret each end in, whatever the order:
/// the one whose key stands is the holder, the other is to be confirmed
/// and keeps its secret, and the relay holds the record that stands.
async fn settled(url: &str, me: &PubKey, stands: &MessengerRuntime, yields: &MessengerRuntime) {
    let (_, key) = my_key(stands).await;
    let (_, other) = my_key(yields).await;
    until("the one whose key stands is the holder, the other is to be confirmed", || async {
        state_is(stands, PqState::Ready).await && state_is(yields, PqState::NeedsConfirm { record_gen: 1 }).await
    })
    .await;
    until("the relay holds the record that stands", || async { records_on(url, me).await == vec![(1, key.clone())] }).await;
    // Nothing moves after it: the device that yields writes nothing over.
    looked(stands, 3).await;
    looked(yields, 3).await;
    assert_eq!(records_on(url, me).await, vec![(1, key.clone())]);
    assert_eq!(stands.pq_state().await.unwrap(), PqState::Ready);
    assert_eq!(yields.pq_state().await.unwrap(), PqState::NeedsConfirm { record_gen: 1 });
    assert_eq!(my_key(yields).await, (1, other), "the secret of the device that yields is where it was");
    assert!(matches!(yields.pq_holding().await.unwrap(), PqHolding::Unconfirmed { record_gen: 1 }), "and it hands nothing on");
    for rt in [stands, yields] {
        let row = pq_keys::get(rt.store(), me.as_hex()).await.unwrap().unwrap();
        assert_eq!((row.generation, row.kem_key.as_slice()), (1, key.as_bytes().as_slice()), "one record of the account on both");
        assert_eq!(rt.pq_key_of(me).await.unwrap(), Some((key.clone(), 1)), "copies to myself are sealed to the key that stands");
    }
}

/// The confirmation after two devices settled: the device that yields
/// takes the secret that stands under the very generation of its own,
/// which stays to open with (decision D21) — what a peer sealed to its key
/// while the two settled, and what one that has not heard yet seals to it
/// afterwards, opens on it.
async fn confirmed(url: &str, me: &PubKey, stands: &MessengerRuntime, yields: &MessengerRuntime) {
    let vera = Keys::generate();
    friends(yields, &pk(&vera)).await;
    let (_, yielded_key) = my_key(yields).await;
    let (_, yielded_secret) = secret_of(yields).await;
    wrote(url, &vera, me, "sealed to the key that yielded, before", &to_peer(&yielded_key)).await;
    until("it opens on the device that made that key", || async { texts(yields, &pk(&vera)).await.len() == 1 }).await;

    // Another secret under the generation is still refused: only the one
    // the record of the account is of goes in.
    let stranger = *AccountSecret::generate().unwrap().to_bytes();
    assert_eq!(yields.pq_adopt(&stranger, 1).await.unwrap(), PqAdopted::Refused(code::CONFLICT));
    assert_eq!(secret_of(yields).await, (1, yielded_secret));

    let PqHolding::Secret(carried) = stands.pq_holding().await.unwrap() else { panic!("a holder") };
    let changes = yields.identity().pq_changes();
    assert_eq!(yields.pq_adopt_from(&carried.secret(), 1, PqOrigin::Link).await.unwrap(), PqAdopted::Installed { generation: 1 });
    assert_eq!(yields.identity().pq_changes(), changes + 1, "written once");
    assert_eq!(secret_of(yields).await, secret_of(stands).await, "one secret");
    let earlier = yields.identity().pq_earlier().await.unwrap();
    assert_eq!(earlier.len(), 1, "the secret this device made is kept to open with");
    assert!(earlier[0].generation == 1 && *earlier[0].secret.to_bytes() == yielded_secret);
    until("both ready", || async { state_is(stands, PqState::Ready).await && state_is(yields, PqState::Ready).await }).await;
    let status = yields.pq_status().await.unwrap();
    assert_eq!((status.origin, status.generation), (Some("link"), Some(1)), "brought by a device, which holds it: a copy exists");

    wrote(url, &vera, me, "sealed to the key that yielded, after", &to_peer(&yielded_key)).await;
    until("what is sealed to the key that yielded still opens", || async { texts(yields, &pk(&vera)).await.len() == 2 }).await;
    // The device that took the secret hands nothing of its own key on.
    looked(yields, 3).await;
    // The other way round does not hold: the device whose key stands
    // never held the secret that yielded, and such a wrap does not open
    // on it (the peer seals to the key that stands once it has heard).
    looked(stands, 3).await;
    assert!(texts(stands, &pk(&vera)).await.is_empty());
    assert_eq!(records_on(url, me).await, vec![(1, my_key(stands).await.1)]);
}

/// Flows A and C. Two devices that turned the protection on at the same
/// moment (both asked, neither saw a record) made a secret each under
/// generation 1. They settle by themselves, on the same key whoever was
/// faster: the device whose key stands (`pq_keys::outranks`) is the
/// holder, the other is to be confirmed. No reset, no second generation.
#[tokio::test]
async fn two_devices_that_turned_it_on_at_once_settle_on_one_key() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let nsec = nsec_of(&Keys::generate());
    let (_a_dir, a) = device(&url, &nsec).await;
    let (_b_dir, b) = device(&url, &nsec).await;
    let me = a.session_pubkey().await.unwrap();
    // Both asked before either created.
    a.pq_enable_check(&me).await.unwrap();
    b.pq_enable_check(&me).await.unwrap();
    let (on_a, on_b) = tokio::join!(a.pq_enable_create(&me), b.pq_enable_create(&me));
    assert!(on_a.unwrap().created && on_b.unwrap().created);
    let (ka, kb) = (my_key(&a).await.1, my_key(&b).await.1);
    assert_ne!(ka, kb, "two secrets under one generation");
    let (stands, yields) = if pq_keys::outranks(ka.as_bytes(), kb.as_bytes()) { (&a, &b) } else { (&b, &a) };
    settled(&url, &me, stands, yields).await;
    assert_eq!(stands.pq_status().await.unwrap().origin, Some("created"));
    assert_eq!(yields.pq_status().await.unwrap().origin, Some("created"), "of the secret it holds, which it made");
    confirmed(&url, &me, stands, yields).await;
    assert_eq!(stands.pq_status().await.unwrap().origin, Some("created"), "the device that made it owes the account a copy");
    a.shutdown().await;
    b.shutdown().await;
}

/// The same two devices, the order fixed. The device that yields was
/// first on the relay: the one whose key stands finds that record at its
/// own question, writes its own over it, and the first is to be confirmed.
#[tokio::test]
async fn of_two_devices_the_one_whose_key_stands_writes_over_a_record_that_came_first() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let keys = Keys::generate();
    let me = pk(&keys);
    let [(_s_dir, stands), (_y_dir, yields)] = two_made(&url, &nsec_of(&keys)).await;
    go(&yields).await;
    until("the first is the holder while it is alone", || state_is(&yields, PqState::Ready)).await;
    assert_eq!(records_on(&url, &me).await, vec![(1, my_key(&yields).await.1)]);
    go(&stands).await;
    settled(&url, &me, &stands, &yields).await;
    confirmed(&url, &me, &stands, &yields).await;
    stands.shutdown().await;
    yields.shutdown().await;
}

/// The other order. The device whose key stands was first and is ready;
/// the record of the other lands on the relay after it, signed later, as
/// that device wrote it at the same moment without having seen the first
/// (the relay keeps the later one). The first writes its own over it
/// again at once, not at the check of the day, and the other, whose own
/// record is what it first finds, is to be confirmed all the same.
#[tokio::test]
async fn of_two_devices_the_one_whose_key_stands_writes_over_a_record_that_came_after() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let keys = Keys::generate();
    let me = pk(&keys);
    let [(_s_dir, stands), (_y_dir, yields)] = two_made(&url, &nsec_of(&keys)).await;
    go(&stands).await;
    until("the first is ready", || state_is(&stands, PqState::Ready)).await;
    let (_, other) = my_key(&yields).await;
    let mut ui = stands.ui_events();
    put(&url, &record(&keys, &content(&other, 1), now() as u64 + 2)).await;
    until("the first wrote its record over the one that came after", || async {
        records_on(&url, &me).await == vec![(1, my_key(&stands).await.1)]
    })
    .await;
    // The device that made the other record may have put its secret into
    // a copy meanwhile: the host is told the state as it is, unchanged,
    // and looks at the copies (the escrow of the twelve words).
    assert_eq!(told_until(&mut ui, "ready").await, vec!["ready".to_string()], "told again after the contest, with no state between");
    go(&yields).await;
    settled(&url, &me, &stands, &yields).await;
    confirmed(&url, &me, &stands, &yields).await;
    stands.shutdown().await;
    yields.shutdown().await;
}

/// Flow C and the check of a secret that is brought: it is installed only
/// when the record of the account agrees; what does not agree is named
/// and leaves the device as it was; once it is in, the wraps that waited
/// open without a restart and the secret store was written once.
#[tokio::test]
async fn a_secret_is_taken_only_when_the_record_of_the_account_agrees() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (me_keys, vera) = (Keys::generate(), Keys::generate());
    let me = pk(&me_keys);
    let (_a_dir, a) = device(&url, &nsec_of(&me_keys)).await;
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    let (_, old) = secret_of(&a).await;
    let (_b_dir, b) = device(&url, &nsec_of(&me_keys)).await;
    until("B to be confirmed", || state_is(&b, PqState::NeedsConfirm { record_gen: 1 })).await;
    friends(&b, &pk(&vera)).await;

    // Another secret under the generation of the record.
    let stranger = *AccountSecret::generate().unwrap().to_bytes();
    assert_eq!(b.pq_adopt(&stranger, 1).await.unwrap(), PqAdopted::Refused(code::CONFLICT));
    assert!(b.pq_adopt(&old, 0).await.is_err(), "generation 0 is none");
    assert!(b.identity().pq().await.unwrap().is_none());

    // The account moves on: what was its secret is stale.
    assert_eq!(a.pq_reset_account(RESET_WORD).await.unwrap().state, PqState::Ready);
    let (g2, new) = secret_of(&a).await;
    let (_, k2) = my_key(&a).await;
    assert_eq!(g2, 2);
    assert_eq!(b.pq_adopt(&old, 1).await.unwrap(), PqAdopted::Refused(code::STALE), "the relays are asked at the call");
    assert!(b.identity().pq().await.unwrap().is_none());
    assert_eq!(b.pq_adopt(&stranger, 2).await.unwrap(), PqAdopted::Refused(code::CONFLICT));

    // Something waits for the secret.
    wrote(&url, &vera, &me, "sealed to the account", &to_peer(&k2)).await;
    until("it waits on B", || async { b.pq_pending().await.unwrap() >= 1 }).await;
    assert!(texts(&b, &pk(&vera)).await.is_empty());

    let before = b.identity().pq_changes();
    assert_eq!(b.pq_adopt(&new, 2).await.unwrap(), PqAdopted::Installed { generation: 2 });
    assert_eq!(b.identity().pq_changes(), before + 1, "written once");
    until("nothing waits on B", || async { b.pq_pending().await.unwrap() == 0 }).await;
    assert_eq!(texts(&b, &pk(&vera)).await, vec!["sealed to the account".to_string()]);
    until("B ready", || state_is(&b, PqState::Ready)).await;
    // The same secret again changes nothing; an older one is stale.
    assert_eq!(b.pq_adopt(&new, 2).await.unwrap(), PqAdopted::Installed { generation: 2 });
    assert_eq!(b.identity().pq_changes(), before + 1);
    assert_eq!(b.pq_adopt(&old, 1).await.unwrap(), PqAdopted::Refused(code::STALE));
    looked(&b, 3).await;
    assert_eq!(records_on(&url, &me).await, vec![(2, k2)], "B published nothing of its own");
    a.shutdown().await;
    b.shutdown().await;
}

/// Flow F. The secret made anew by the flow: what was sealed to the old
/// key and comes after waits for good, what is sealed to the new key
/// opens; a device that never held the secret resets above the record;
/// an account without a secret has nothing to reset.
#[tokio::test]
async fn a_reset_goes_above_the_record_and_closes_what_the_old_key_was_to_open() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (me_keys, vera) = (Keys::generate(), Keys::generate());
    let me = pk(&me_keys);
    let (_a_dir, a) = device(&url, &nsec_of(&me_keys)).await;
    assert_eq!(refused(a.pq_reset_account(RESET_WORD).await), Some(code::OFF));
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    let (_, k1) = my_key(&a).await;

    // B never held the secret: its reset is generation 2, not 1.
    let (_b_dir, b) = device(&url, &nsec_of(&me_keys)).await;
    until("B to be confirmed", || state_is(&b, PqState::NeedsConfirm { record_gen: 1 })).await;
    friends(&b, &pk(&vera)).await;
    assert_eq!(b.pq_reset_account(RESET_WORD).await.unwrap().state, PqState::Ready);
    let (g2, k2) = my_key(&b).await;
    assert_eq!(g2, 2);
    until("the record of generation 2", || async { records_on(&url, &me).await == vec![(2, k2.clone())] }).await;
    until("A to be confirmed", || state_is(&a, PqState::NeedsConfirm { record_gen: 2 })).await;
    assert!(matches!(a.pq_holding().await.unwrap(), PqHolding::Unconfirmed { record_gen: 2 }), "A holds the old secret and hands on nothing");
    // What went to the account before: among it what A told its own
    // devices under the old key while it was ready (its presence goes out
    // as soon as its form moves).
    let before = ids(&wraps_on(&url, &me).await);

    let late = wrote(&url, &vera, &me, "to the old key", &to_peer(&k1)).await;
    until("the late wrap waits on B", || async { pq_pending::waits(b.store(), &late).await.unwrap().is_some_and(|w| w.tried.is_some()) }).await;
    let fresh = wrote(&url, &vera, &me, "to the new key", &to_peer(&k2)).await;
    taken(&b, &[fresh]).await;
    until("the new one is shown", || async { texts(&b, &pk(&vera)).await == vec!["to the new key".to_string()] }).await;
    looked(&b, 3).await;
    let kept: Vec<String> = sqlx::query_scalar("SELECT event_id FROM msg_pq_pending").fetch_all(b.store().pool()).await.unwrap();
    assert!(kept.iter().any(|id| id == late.as_hex()), "the old one stays closed: kept");
    assert!(kept.iter().all(|id| id == late.as_hex() || before.contains(id)), "only what was sealed to the old key: {kept:?}");
    let raws: Vec<String> = sqlx::query_scalar("SELECT raw_json FROM msg_pq_pending").fetch_all(b.store().pool()).await.unwrap();
    for raw in raws.iter().filter(|r| !r.is_empty()) {
        let e: Event = serde_json::from_str(raw).unwrap();
        assert!(messenger_giftwrap::is_hybrid(&e.content), "a hybrid wrap: {}", e.id);
    }
    assert_eq!(b.pq_pending().await.unwrap(), 0, "and not counted, since no key of this device will open it");
    assert!(!messenger_store::events_raw::contains(b.store(), &late).await.unwrap());
    a.shutdown().await;
    b.shutdown().await;
}

/// F1 of the QA of 2026-12-10: an account made on this device holds its
/// secret from its first moment, the backup the first start shows carries
/// it, and the status says so — made here, a key backup of generation 1:
/// nothing is left for the screen of the protection to ask. Its record is
/// published once the session starts, and the backup brings the account
/// with its secret to another device.
#[tokio::test]
async fn a_new_account_is_protected_from_its_first_moment() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_dir, rt) = bare(&url).await;
    let created = rt.identity_create("a password").await.unwrap();
    assert!(created.ncryptsec.starts_with("vbackup1"), "the key backup v2");
    assert_eq!(created.pq_generation, Some(1));
    let s = rt.pq_status().await.unwrap();
    assert_eq!((s.holds_secret, s.generation, s.origin), (true, Some(1), Some("created")));
    // №1 of the review of 2026-12-12: the backup shown is no copy until
    // the person says it is kept, by the names the answer gave it.
    assert_eq!((s.backup_generation, s.backup_predates), (None, true), "shown, not yet kept");
    let mark = created.pq_mark.clone().expect("the backup of a new account is named");
    assert_eq!(mark, crate::pqaccount::key_mark(&secret_of(&rt).await.1));
    rt.pq_backup_kept(1, Some(&mark)).await.unwrap();
    let s = rt.pq_status().await.unwrap();
    assert_eq!((s.backup_generation, s.backup_predates), (Some(1), false), "the backup kept is the copy");
    go(&rt).await;
    until("the record of the new account published", || state_is(&rt, PqState::Ready)).await;
    assert_eq!(record_ids(&url, &created.identity.pubkey).await.len(), 1);
    assert!(!rt.pq_enable().await.unwrap().created, "nothing is made twice");

    let (_d_dir, d) = bare(&url).await;
    let came = d.identity_import_backup(&created.ncryptsec, "a password").await.unwrap();
    assert_eq!(came.pq, Some(PqAdopted::Installed { generation: 1 }));
    assert_eq!(secret_of(&d).await, secret_of(&rt).await);
}

/// Flows E and G. The key backup is one string of either kind, the device
/// remembers what the last one it issued carried, and an account that
/// comes from a backup takes the secret only when the record agrees.
#[tokio::test]
async fn the_key_backup_carries_the_secret_and_the_device_knows_what_it_issued() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me_keys = Keys::generate();
    let me = pk(&me_keys);
    let (_a_dir, a) = linked(&url, &nsec_of(&me_keys)).await;

    let s = a.pq_status().await.unwrap();
    assert_eq!((s.state, s.holds_secret, s.generation, s.record_generation), (PqState::Off, false, None, None));
    assert_eq!((s.backup_generation, s.backup_predates), (None, false));
    // Row 84: what the ingress counted of the wraps a key of before
    // opened (`pq.opened_earlier`) is in the status, the count alone.
    assert_eq!(s.opened_earlier, 0);
    messenger_ingress::earlier::note(a.store(), &me, 1_700_000_000).await.unwrap();
    assert_eq!(a.pq_status().await.unwrap().opened_earlier, 1);
    assert_eq!(serde_json::to_value(a.pq_status().await.unwrap()).unwrap()["opened_earlier"], 1);
    let plain = kept_backup(&a).await;
    assert!(plain.starts_with("ncryptsec1"), "no secret, the backup an account always got");
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.backup_generation, s.backup_predates), (Some(0), false));

    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.holds_secret, s.generation, s.record_generation), (true, Some(1), Some(1)));
    assert!(s.backup_predates, "the backup issued before lacks the secret");
    assert_eq!(serde_json::to_value(&s).unwrap()["state"], "ready");
    let first = kept_backup(&a).await;
    assert!(first.starts_with("vbackup1"));
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.backup_generation, s.backup_predates), (Some(1), false));

    assert_eq!(a.pq_reset_account(RESET_WORD).await.unwrap().state, PqState::Ready);
    let (_, k2) = my_key(&a).await;
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.generation, s.backup_generation, s.backup_predates), (Some(2), Some(1), true));
    let second = kept_backup(&a).await;
    assert!(!a.pq_status().await.unwrap().backup_predates);
    let ids = record_ids(&url, &me).await;

    // The backup of before the reset: the key comes, its secret does not.
    let (_c_dir, c) = bare(&url).await;
    assert!(c.pq_status().await.is_err(), "no account, no answer");
    assert!(c.pq_take_backup(&second, "a password").await.is_err(), "no account to take a secret for");
    assert!(c.identity_import_backup(&first, "another password").await.is_err());
    assert!(c.identity().get().await.unwrap().is_none());
    let came = c.identity_import_backup(&first, "a password").await.unwrap();
    assert_eq!(came.identity.pubkey, me);
    assert_eq!(came.pq, Some(PqAdopted::Refused(code::STALE)));
    assert_eq!(came.state, PqState::NeedsConfirm { record_gen: 2 }, "told as it is, with the generation of the record");
    assert!(c.identity().pq().await.unwrap().is_none());
    assert!(c.identity_import_backup(&second, "a password").await.is_err(), "an identity is here");
    go(&c).await;
    until("C to be confirmed", || state_is(&c, PqState::NeedsConfirm { record_gen: 2 })).await;
    let s = c.pq_status().await.unwrap();
    assert_eq!((s.holds_secret, s.record_generation, s.backup_generation, s.backup_predates), (false, Some(2), None, true));
    // What a device to be confirmed issues is the key alone, and it says so.
    assert!(kept_backup(&c).await.starts_with("ncryptsec1"));
    let s = c.pq_status().await.unwrap();
    assert_eq!((s.backup_generation, s.backup_predates), (Some(0), true));

    // The current backup: the key and the secret, in place before the session.
    let (_d_dir, d) = bare(&url).await;
    let came = d.identity_import_backup(&second, "a password").await.unwrap();
    assert_eq!(came.pq, Some(PqAdopted::Installed { generation: 2 }));
    assert_eq!(came.state, PqState::Ready, "the record of the account names this very key");
    let s = d.pq_status().await.unwrap();
    assert_eq!((s.holds_secret, s.generation, s.backup_generation, s.backup_predates), (true, Some(2), Some(2), false));
    assert_eq!(s.origin, Some("backup"), "it came with a key backup: that copy exists");
    go(&d).await;
    until("D ready", || state_is(&d, PqState::Ready)).await;
    assert_eq!(my_key(&d).await, (2, k2));
    looked(&d, 3).await;
    assert_eq!(record_ids(&url, &me).await, ids, "the record of the account was not published again");

    // The old string of an account that has a secret now.
    let (_e_dir, e) = bare(&url).await;
    let came = e.identity_import_backup(&plain, "a password").await.unwrap();
    assert_eq!((came.identity.pubkey.clone(), came.pq), (me.clone(), None));
    assert_eq!(came.state, PqState::NeedsConfirm { record_gen: 2 }, "the relays were asked before the answer");
    go(&e).await;
    until("E to be confirmed", || state_is(&e, PqState::NeedsConfirm { record_gen: 2 })).await;

    // The secret alone, on a device that has the account (C was left to
    // be confirmed): no logout, and the identity is not touched. A string
    // without the secret, a backup of another account, a wrong password
    // and a secret below the record each leave the device as it was.
    assert_eq!(refused(c.pq_take_backup(&plain, "a password").await), Some(code::BACKUP_NO_SECRET));
    let foreign =
        messenger_identity::keys::encrypt_backup_with(&Keys::generate(), Some((&[7u8; 32], 2)), "a password", 4).unwrap();
    assert_eq!(refused(c.pq_take_backup(&foreign, "a password").await), Some(code::BACKUP_OTHER_ACCOUNT));
    assert!(c.pq_take_backup(&second, "another password").await.is_err());
    let old = c.pq_take_backup(&first, "a password").await.unwrap();
    assert_eq!((old.pq, old.state), (PqAdopted::Refused(code::STALE), PqState::NeedsConfirm { record_gen: 2 }));
    assert!(c.identity().pq().await.unwrap().is_none());
    let taken = c.pq_take_backup(&second, "a password").await.unwrap();
    assert_eq!((taken.pq, taken.state), (PqAdopted::Installed { generation: 2 }, PqState::Ready));
    assert_eq!(c.identity().get().await.unwrap().map(|i| i.pubkey), Some(me.clone()));
    until("C ready", || state_is(&c, PqState::Ready)).await;
    assert_eq!(my_key(&c).await, my_key(&a).await);
    let s = c.pq_status().await.unwrap();
    assert_eq!((s.holds_secret, s.generation, s.backup_generation, s.backup_predates), (true, Some(2), Some(2), false));
    assert_eq!(s.origin, Some("backup"));
    // A holder: the same string again changes nothing, and an older one
    // does not take it back.
    assert_eq!(c.pq_take_backup(&second, "a password").await.unwrap().pq, PqAdopted::Installed { generation: 2 });
    // Nor does the device that made the secret become one it was brought
    // to, by taking its own backup.
    assert_eq!(a.pq_take_backup(&second, "a password").await.unwrap().pq, PqAdopted::Installed { generation: 2 });
    assert_eq!(a.pq_status().await.unwrap().origin, Some("created"));
    let old = a.pq_take_backup(&first, "a password").await.unwrap();
    assert_eq!((old.pq, old.state), (PqAdopted::Refused(code::STALE), PqState::Ready));
    assert_eq!(my_key(&a).await.0, 2);
    assert_eq!(record_ids(&url, &me).await, ids, "the record of the account was not published again");

    // Logged out: the secret is gone with the key.
    d.identity().delete().await.unwrap();
    assert!(d.pq_status().await.is_err());
    for rt in [&a, &c, &d, &e] {
        rt.shutdown().await;
    }
}

/// Flow B on the wire, new and new. The device that waits shows a one-time
/// key in its code event; the note to it crosses the relay under the
/// hybrid seal and does not open with the secret key of T alone; the
/// secret it brings is installed before the first session, so the record
/// of the account is not published a second time; the note of the end is
/// sealed to the key of the account and the old device hears it.
#[tokio::test]
async fn a_new_device_takes_the_secret_under_the_hybrid_seal() {
    let (_relay, relays) = tempkey::tests::local_relay().await;
    let url = relays[0].url.as_str().to_string();
    let me_keys = Keys::generate();
    let me = pk(&me_keys);
    let (_a_dir, a) = linked(&url, &nsec_of(&me_keys)).await;
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    let (_, k1) = my_key(&a).await;
    let ids = record_ids(&url, &me).await;
    let (_b_dir, b) = bare(&url).await;

    // B: T, the one-time key beside it, the code event, the listening.
    let t = Keys::generate();
    let seed = *AccountSecret::generate().unwrap().to_bytes();
    let d = "8b".repeat(32);
    let end = now() + 600;
    let proof = [0x4du8; tempkey::LINK_MAC_LEN];
    b.publish_link_code(&t, &d, end, Some((&seed, LinkPurpose::Account, &proof))).await.unwrap();
    let mut heard = b.listen_as_key(t.clone(), Some(&seed)).await.unwrap();
    // Somebody who has the secret key of T and not the one-time key.
    let mut thief = tempkey::listen(&relays, t.clone(), None, None, |_| true).await.unwrap();

    // A: the event of that T alone, its key; the note sealed to both.
    assert_eq!(a.find_link_code(&d, Some(&pk(&Keys::generate()))).await.unwrap(), None, "another T has no event under this code");
    let found = a.find_link_code(&d, Some(&pk(&t))).await.unwrap().unwrap();
    let LinkOffer::Key { kem, purpose, mac } = found.offer.clone() else { panic!("{found:?}") };
    assert_eq!((kem.to_base64(), purpose), (tempkey::one_time_kem_public(&seed), LinkPurpose::Account));
    assert_eq!(mac, proof, "the proof travels as it was written");
    assert_eq!(a.find_link_code(&d, None).await.unwrap(), Some(found), "the typed code finds the same");
    let PqHolding::Secret(carried) = a.pq_holding().await.unwrap() else { panic!("a holder") };
    let note = Envelope::new(T_DEVICE_LINK).with("blob", "AQID");
    assert!(a.send_note_to_key_sealed(&pk(&t), "not a key", &note, end).await.is_err(), "no way down to NIP-44");
    let kept = a.send_note_to_key_sealed(&pk(&t), &kem.to_base64(), &note, end).await.unwrap();
    let wire: Event = serde_json::from_value(kept.wrap.json.clone()).unwrap();
    assert!(messenger_giftwrap::is_hybrid(&wire.content));
    assert!(messenger_giftwrap::open(&t, None, &wire).is_err(), "the secret key of T alone opens nothing");
    assert!(messenger_giftwrap::open(&t, Some(&tempkey::one_time_kem(&[1u8; 32])), &wire).is_err(), "nor does another one-time key");
    let got = tokio::time::timeout(Duration::from_secs(30), heard.recv()).await.unwrap().unwrap();
    assert!(got.hybrid);
    assert_eq!((got.note.from.clone(), got.note.envelope.str_field("blob")), (me.clone(), Some("AQID")));
    // A NIP-44 note sent after it is the first thing the thief hears.
    let marker = Envelope::new(T_DEVICE_LINK).with("blob", "marker");
    a.send_note_to_key(&pk(&t), &marker, end).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(30), thief.recv()).await.unwrap().unwrap();
    assert_eq!((first.note.envelope.str_field("blob"), first.hybrid), (Some("marker"), false));
    let plain = tokio::time::timeout(Duration::from_secs(30), heard.recv()).await.unwrap().unwrap();
    assert!(!plain.hybrid, "the device hears a NIP-44 note too, and knows it was one");
    drop(heard);

    // B: the key, then the secret, checked against the record on the
    // relays of the project, then the session.
    b.identity().import_nsec(&nsec_of(&me_keys)).await.unwrap();
    assert_eq!(b.pq_adopt(&carried.secret(), carried.generation).await.unwrap(), PqAdopted::Installed { generation: 1 });
    assert!(pq_keys::get(b.store(), me.as_hex()).await.unwrap().is_some(), "the record was asked for before the session");
    go(&b).await;
    until("B ready", || state_is(&b, PqState::Ready)).await;
    assert_eq!(my_key(&b).await, (1, k1));
    looked(&b, 3).await;
    assert_eq!(record_ids(&url, &me).await, ids, "published once, by the device that made it");

    // The end: sealed to the key of the account, which both hold.
    let t_hex = t.public_key().to_hex();
    let done = Envelope::new(T_DEVICE_LINK_DONE).with("t_pub", t_hex.clone());
    let before = super::ids(&wraps_on(&url, &me).await);
    b.send_own_note_now(&done).await.unwrap();
    assert!(a.await_own_note(T_DEVICE_LINK_DONE, "t_pub", &t_hex, now() + 10).await.unwrap());
    let sent = wraps_since(&url, &me, &before).await;
    assert!(sent.iter().any(|e| messenger_giftwrap::is_hybrid(&e.content)), "the note of the end is a hybrid wrap");
    a.shutdown().await;
    b.shutdown().await;
}

/// Flow B on the wire, the other rows of the table. A note sealed to
/// another one-time key than the device's own is not heard at all; a
/// secret that is not the record's is not installed on a new device,
/// which is then to be confirmed; an account that came without a secret
/// (an old sender) is to be confirmed as well, and its note of the end is
/// a NIP-44 wrap the old device reads.
#[tokio::test]
async fn a_new_device_refuses_what_is_not_for_it_and_ends_to_be_confirmed() {
    let (_relay, relays) = tempkey::tests::local_relay().await;
    let url = relays[0].url.as_str().to_string();
    let me_keys = Keys::generate();
    let me = pk(&me_keys);
    let (_a_dir, a) = linked(&url, &nsec_of(&me_keys)).await;
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    let ids = record_ids(&url, &me).await;
    let (_b_dir, b) = bare(&url).await;

    let t = Keys::generate();
    let (seed, other) = ([3u8; 32], [4u8; 32]);
    let end = now() + 600;
    let mut heard = b.listen_as_key(t.clone(), Some(&seed)).await.unwrap();
    let note = Envelope::new(T_DEVICE_LINK).with("blob", "for another key");
    a.send_note_to_key_sealed(&pk(&t), &tempkey::one_time_kem_public(&other), &note, end).await.unwrap();
    let marker = Envelope::new(T_DEVICE_LINK).with("blob", "marker");
    a.send_note_to_key(&pk(&t), &marker, end).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(30), heard.recv()).await.unwrap().unwrap();
    assert_eq!(first.note.envelope.str_field("blob"), Some("marker"), "the note sealed to another key was not heard");
    drop(heard);

    // The account came; the secret brought beside it is not the record's.
    b.identity().import_nsec(&nsec_of(&me_keys)).await.unwrap();
    let wrong = *AccountSecret::generate().unwrap().to_bytes();
    assert_eq!(b.pq_adopt(&wrong, 1).await.unwrap(), PqAdopted::Refused(code::CONFLICT));
    assert!(b.identity().pq().await.unwrap().is_none());
    go(&b).await;
    until("B to be confirmed", || state_is(&b, PqState::NeedsConfirm { record_gen: 1 })).await;
    looked(&b, 3).await;
    assert_eq!(record_ids(&url, &me).await, ids);

    // The note of the end for a link that brought no secret: NIP-44, so
    // that whoever sent the account reads it whatever it holds.
    let t_hex = t.public_key().to_hex();
    let done = Envelope::new(T_DEVICE_LINK_DONE).with("t_pub", t_hex.clone());
    let before = super::ids(&wraps_on(&url, &me).await);
    b.send_own_note_classic(&done).await.unwrap();
    let sent = wraps_since(&url, &me, &before).await;
    let plain: Vec<&Event> = sent.iter().filter(|e| !messenger_giftwrap::is_hybrid(&e.content)).collect();
    assert!(
        plain.iter().any(|e| messenger_dm::keynotes::open_wrap_with(&me_keys, None, e).is_some_and(|n| n.rumor_kind == KIND_OWN_RUMOR && n.envelope.t == T_DEVICE_LINK_DONE)),
        "a NIP-44 wrap the nsec alone opens"
    );
    assert!(a.await_own_note(T_DEVICE_LINK_DONE, "t_pub", &t_hex, now() + 10).await.unwrap());
    a.shutdown().await;
    b.shutdown().await;
}

/// Flow F, the bounds of a reset. Without an answer of the relays nothing
/// is made anew («no answer» is not «no record»); a device that came back
/// by the key alone and never saw the record still resets above it, the
/// relays being asked at the call; and a reset is the way out of a stored
/// secret that does not read, with a record and without one.
#[tokio::test]
async fn a_reset_never_ignores_the_record_and_replaces_a_secret_that_does_not_read() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me_keys = Keys::generate();
    let me = pk(&me_keys);
    let (_a_dir, a) = linked(&url, &nsec_of(&me_keys)).await;
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    assert_eq!(a.pq_reset_account(RESET_WORD).await.unwrap().state, PqState::Ready);
    let (g2, k2) = my_key(&a).await;
    assert_eq!(g2, 2);
    until("the record of generation 2", || async { records_on(&url, &me).await == vec![(2, k2.clone())] }).await;

    // No relay answers: nothing is made, whatever the device holds.
    let (_o_dir, o) = offline().await;
    o.identity().pq_create().await.unwrap();
    let before = secret_of(&o).await;
    assert_eq!(refused(o.pq_reset_account(RESET_WORD).await), Some(code::RELAYS_UNREACHABLE));
    assert_eq!(secret_of(&o).await, before);
    assert_eq!(refused(o.pq_reset_account("yes").await), Some(code::RESET_UNCONFIRMED));

    // B has the key of the account and nothing else: no session ran, no
    // record was ever seen here. Its reset is generation 3, not 1.
    let (_b_dir, b) = bare(&url).await;
    b.identity().import_nsec(&nsec_of(&me_keys)).await.unwrap();
    assert!(pq_keys::get(b.store(), me.as_hex()).await.unwrap().is_none());
    b.pq_reset_account(RESET_WORD).await.unwrap();
    assert_eq!(secret_of(&b).await.0, 3);
    go(&b).await;
    until("B ready", || state_is(&b, PqState::Ready)).await;
    let (g3, k3) = my_key(&b).await;
    assert_eq!(g3, 3);
    until("the record of generation 3", || async { records_on(&url, &me).await == vec![(3, k3.clone())] }).await;

    // C stores something that is no secret, on an account with a record.
    let (_c_dir, c) = bare(&url).await;
    c.identity().import_nsec(&nsec_of(&me_keys)).await.unwrap();
    c.secrets().put(messenger_identity::PQ_SECRET_REF, &[0x01, 2, 3]).await.unwrap();
    assert_eq!(c.pq_look().await.unwrap(), PqState::NeedsConfirm { record_gen: 3 });
    let s = c.pq_status().await.unwrap();
    assert_eq!((s.unreadable, s.holds_secret, s.generation, s.record_generation), (true, false, None, Some(3)));
    assert_eq!(s.state, PqState::NeedsConfirm { record_gen: 3 });
    assert_eq!(refused(c.pq_enable().await), Some(code::UNREADABLE));
    assert!(matches!(c.pq_holding().await.unwrap(), PqHolding::Unconfirmed { record_gen: 3 }), "it hands on nothing");
    assert!(c.pq_backup_export("a password").await.unwrap().line.starts_with("ncryptsec1"));
    c.pq_reset_account(RESET_WORD).await.unwrap();
    assert_eq!(secret_of(&c).await.0, 4, "above the record, the stored form replaced");
    let s = c.pq_status().await.unwrap();
    assert_eq!((s.unreadable, s.holds_secret, s.generation), (false, true, Some(4)));

    // D stores something that is no secret, on an account without a record.
    let other = Keys::generate();
    let (_d_dir, d) = bare(&url).await;
    d.identity().import_nsec(&nsec_of(&other)).await.unwrap();
    d.secrets().put(messenger_identity::PQ_SECRET_REF, &[]).await.unwrap();
    let s = d.pq_status().await.unwrap();
    assert_eq!((s.state, s.unreadable, s.record_generation), (PqState::Off, true, None));
    assert_eq!(refused(d.pq_enable().await), Some(code::UNREADABLE));
    d.pq_reset_account(RESET_WORD).await.unwrap();
    assert_eq!(secret_of(&d).await.0, 1, "the relays answered that there is no record");
    for rt in [&a, &o, &b, &c, &d] {
        rt.shutdown().await;
    }
}

/// Flow G. What the screen reads before a logout: whether the device holds
/// the secret, its generation and state, and which generation the last
/// escrow of the twelve words and the last key backup made here carried,
/// with the word of an escrow written without the secret on purpose.
#[tokio::test]
async fn the_device_tells_what_copies_of_the_secret_it_made() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me_keys = Keys::generate();
    let (_a_dir, a) = linked(&url, &nsec_of(&me_keys)).await;
    // What the page is told of the copies (`pq.copies`), in order.
    let mut ui = a.ui_events();
    let mut copies = move || {
        let mut told = Vec::new();
        while let Ok(ev) = ui.try_recv() {
            if ev.name == crate::pqaccount::UI_EVENT_PQ_COPIES {
                told.push((ev.payload["backup_generation"].as_u64(), ev.payload["escrow_generation"].as_u64()));
            }
        }
        told
    };
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.escrow_generation, s.escrow_predates, s.escrow_withheld.clone()), (None, false, None));
    assert_eq!((s.origin, s.enabling), (None, None), "no secret here, and nothing turns on by itself on this runtime");
    a.pq_escrow_noted(0, None).await.unwrap();
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.escrow_generation, s.escrow_predates), (Some(0), false), "no secret, nothing is missing");
    assert_eq!(copies(), vec![(None, Some(0))]);

    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.escrow_generation, s.escrow_predates, s.backup_predates), (Some(0), true, true));
    assert_eq!(s.origin, Some("created"), "made here: this device owes the account a copy");
    a.pq_escrow_noted(1, None).await.unwrap();
    assert_eq!(copies(), vec![(None, Some(1))], "the page looks at the copies again");
    // The module notes its escrow after every look at it: the same again
    // tells nothing.
    a.pq_escrow_noted(1, None).await.unwrap();
    assert!(copies().is_empty());
    let made = a.pq_backup_export("a password").await.unwrap();
    assert!(copies().is_empty(), "a key backup only made tells nothing");
    a.pq_backup_kept(made.generation, made.mark.as_deref()).await.unwrap();
    assert_eq!(copies(), vec![(Some(1), Some(1))], "a key backup was said to be kept");
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.holds_secret, s.generation, s.state), (true, Some(1), PqState::Ready));
    assert_eq!((s.escrow_generation, s.escrow_predates, s.backup_generation, s.backup_predates), (Some(1), false, Some(1), false));

    // Trusted people hold shares: the escrow is written without the secret.
    a.pq_escrow_noted(0, Some("shares")).await.unwrap();
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.escrow_generation, s.escrow_predates, s.escrow_withheld.as_deref()), (Some(0), true, Some("shares")));
    let json = serde_json::to_value(&s).unwrap();
    assert_eq!((&json["state"], &json["escrow_withheld"], &json["unreadable"]), (&serde_json::json!("ready"), &serde_json::json!("shares"), &serde_json::json!(false)));

    // A reset: both copies are of the old secret.
    a.pq_escrow_noted(1, None).await.unwrap();
    assert_eq!(a.pq_reset_account(RESET_WORD).await.unwrap().state, PqState::Ready);
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.generation, s.escrow_generation, s.escrow_predates, s.backup_generation, s.backup_predates), (Some(2), Some(1), true, Some(1), true));
    assert_eq!(s.escrow_withheld, None);
    assert_eq!(s.origin, Some("created"), "a generation made anew here");
    let json = serde_json::to_value(&s).unwrap();
    assert_eq!((&json["origin"], &json["enabling"]), (&serde_json::json!("created"), &serde_json::Value::Null));
    assert!(json.get("enabling_relays").is_none());

    // A secret held from a build before the mark: its road is not known.
    settings::delete(a.store(), "pq.origin").await.unwrap();
    assert_eq!(a.pq_status().await.unwrap().origin, Some("unknown"));
    // And a mark of another secret says nothing of this one.
    settings::set(a.store(), "pq.origin", r#"{"fp":"1|00","origin":"link"}"#).await.unwrap();
    assert_eq!(a.pq_status().await.unwrap().origin, Some("unknown"));
    a.shutdown().await;
}

/// №3 of the review of 2026-12-12, the review of the seams: the module that
/// writes the escrow tells that the words of this device were replaced on
/// another device (`PqAccount::escrow_replaced`). The note of the escrow
/// goes — the status says none and no word of why, the card tells the other
/// devices of none (`escrow_carried`, what the seam of the card reads) —
/// the page is told once, the key backup known here stays, and nothing
/// says a copy was forgotten. The same word again tells nothing; a note
/// that comes later (the escrow of this device stands again) is kept as
/// any. Nothing of it reaches another account.
#[tokio::test]
async fn words_replaced_on_another_device_leave_nothing_known_of_the_escrow_here() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me_keys = Keys::generate();
    let (_a_dir, a) = linked(&url, &nsec_of(&me_keys)).await;
    let mut ui = a.ui_events();
    // What the page is told of the copies (`pq.copies`), in order, by the
    // names `pq_copies_told` gives and the page reads.
    let mut copies = move || {
        let mut told = Vec::new();
        while let Ok(ev) = ui.try_recv() {
            if ev.name == crate::pqaccount::UI_EVENT_PQ_COPIES {
                let p = &ev.payload;
                told.push((p["backup_generation"].as_u64(), p["escrow_generation"].as_u64(), p["copies_forgotten"].as_bool()));
            }
        }
        told
    };
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    kept_backup(&a).await;
    // The words of 5.2, written again without the secret it made.
    a.pq_escrow_noted(0, Some("shares_unknown")).await.unwrap();
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.escrow_generation, s.escrow_predates, s.escrow_withheld.as_deref()), (Some(0), true, Some("shares_unknown")));
    assert_eq!(s.escrow_carried(), Some(0), "the card says: words without the secret");
    copies();

    a.pq_escrow_replaced().await.unwrap();
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.escrow_generation, s.escrow_predates, s.escrow_withheld.clone()), (None, false, None));
    assert_eq!((s.escrow_carried(), s.backup_carried()), (None, Some(1)), "the card tells of no escrow, the backup stays");
    assert!(!s.copies_forgotten, "no copy of the secret was lost here");
    assert_eq!(copies(), vec![(Some(1), None, Some(false))], "told once");
    a.pq_escrow_replaced().await.unwrap();
    assert!(copies().is_empty(), "the same word again tells nothing");
    // The escrow of this device stands again: noted as any.
    a.pq_escrow_noted(0, Some("shares_unknown")).await.unwrap();
    assert_eq!(a.pq_status().await.unwrap().escrow_generation, Some(0));
    assert_eq!(copies(), vec![(Some(1), Some(0), Some(false))]);

    // Another account comes to the device: nothing of the first one's is
    // there, and the word tells nothing of an escrow it never noted.
    a.pq_escrow_replaced().await.unwrap();
    a.pq_escrow_noted(1, None).await.unwrap();
    a.identity().delete().await.unwrap();
    let other = Keys::generate();
    a.identity().import_nsec(&nsec_of(&other)).await.unwrap();
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.escrow_generation, s.escrow_withheld.clone(), s.backup_generation, s.copies_forgotten), (None, None, None, false));
    copies();
    a.pq_escrow_replaced().await.unwrap();
    assert!(copies().is_empty());
    assert_eq!(a.pq_status().await.unwrap().escrow_generation, None);
    a.shutdown().await;
}

/// The relays of the project stand in for the home relays of a device
/// whose session has nobody connected, and their «no record» is an answer
/// only when they are its home relays. With a relay of the person's own in
/// the home set the record may live where nobody was asked: nothing is
/// turned on and nothing is made anew on that silence, while a record the
/// project's relays do give counts as ever.
#[tokio::test]
async fn the_silence_of_relays_that_are_not_the_home_set_is_no_answer() {
    let project = messenger_testkit::local_relay().await;
    let p_url = project.url().await.as_str_without_trailing_slash().to_string();
    let own = messenger_testkit::local_relay().await;
    let o_url = own.url().await.as_str_without_trailing_slash().to_string();
    let keys = Keys::generate();
    let me = pk(&keys);

    // The home set is the project's: a device before its first session
    // asks them, and «no record» is what it says.
    let (_a_dir, a) = bare(&p_url).await;
    a.identity().import_nsec(&nsec_of(&keys)).await.unwrap();
    // Nobody is connected in the pool of the session: the question goes to
    // the relays of the project on a pool of its own.
    a.relays().pool().await.shutdown().await;
    assert!(a.relays().pool().await.fetch_answered(&filters::pq_key_of(&me), &Scope::Own, Duration::from_secs(1)).await.is_err());
    assert_eq!(a.pq_ask_mine(&me, false).await.unwrap().len(), 1);
    a.pq_enable_check(&me).await.unwrap();
    assert_eq!(a.pq_look_answered().await.unwrap(), (PqState::Off, true));

    // A relay of the person's own beside them, where the record of the
    // account lives (another device published it there). Nobody is
    // connected in the pool of the session, so the project's relay alone
    // is asked.
    let (_b_dir, b) = bare(&p_url).await;
    b.identity().import_nsec(&nsec_of(&keys)).await.unwrap();
    let own_row = messenger_store::relays::RelayUpsert {
        url: RelayUrl::parse(&o_url).unwrap().as_str().to_string(),
        relay_id: None,
        source: messenger_store::relays::SOURCE_USER.into(),
        regions: vec![],
        read: true,
        write: true,
        enabled: true,
        auth_type: None,
        auth_secret: None,
        server_id: None,
    };
    messenger_store::relays::upsert(b.store(), &own_row, true).await.unwrap();
    b.relays().pool().await.shutdown().await;
    let theirs = fresh_key();
    put(&o_url, &record(&keys, &content(&theirs, 3), now() as u64)).await;
    assert!(b.pq_ask_mine(&me, false).await.is_err(), "silence, not an answer");
    assert_eq!(refused(b.pq_enable().await), Some(code::RELAYS_UNREACHABLE));
    assert!(b.identity().pq().await.unwrap().is_none(), "no second secret under generation 1");
    assert_eq!(refused(b.pq_reset_account(RESET_WORD).await), Some(code::RELAYS_UNREACHABLE), "no generation chosen blind");
    assert!(b.identity().pq().await.unwrap().is_none());
    assert_eq!(b.pq_look_answered().await.unwrap(), (PqState::Off, false), "what the device believed, and no answer");

    // The record reaches the project's relay: found there, it counts.
    put(&p_url, &record(&keys, &content(&theirs, 3), now() as u64)).await;
    assert_eq!(b.pq_ask_mine(&me, false).await.unwrap().len(), 1);
    assert_eq!(refused(b.pq_enable().await), Some(code::NEEDS_CONFIRM));
    assert_eq!(b.pq_look_answered().await.unwrap(), (PqState::NeedsConfirm { record_gen: 3 }, true));
    assert!(b.identity().pq().await.unwrap().is_none());
    // And a reset now knows the record: above it.
    let reset = b.pq_reset_account(RESET_WORD).await.unwrap();
    assert!(reset.created);
    assert_eq!(b.identity().pq().await.unwrap().map(|pq| pq.generation), Some(4));
    a.shutdown().await;
    b.shutdown().await;
}

/// «No record» counts as the answer of the account only when every
/// enabled home relay of this device answered: a relay of the project
/// outside the home set that answers does not stand for a home relay that
/// is silent (eighth review, 2). Before, the count of relays that answered
/// was weighed against the size of the home set, 1 ≥ 1 here.
#[tokio::test]
async fn a_relay_outside_the_home_set_does_not_answer_for_a_silent_home_relay() {
    let live = messenger_testkit::local_relay().await;
    let l_url = live.url().await.as_str_without_trailing_slash().to_string();
    // Nobody listens there.
    let dead = "ws://127.0.0.1:9";
    let keys = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let rt = tempkey::tests::runtime(dir.path()).await;
    crate::servers::use_veydan_offline(&rt).await;
    tempkey::tests::on_the_relays(&rt, &[dead, &l_url]).await;
    rt.identity().import_nsec(&nsec_of(&keys)).await.unwrap();
    // The live relay of the project is turned off in the home set of this
    // device: its home set is the silent relay alone.
    let rows = messenger_store::relays::list(rt.store()).await.unwrap();
    let live_row = rows.iter().find(|r| r.url.starts_with(&l_url)).expect("the live relay is a row");
    messenger_store::relays::set_enabled(rt.store(), &live_row.url, false).await.unwrap();
    assert_eq!(rt.relays().enabled_of(None).await.unwrap().len(), 1);
    // Nobody is connected in the pool of the session: the relays of the
    // project are asked, and the live one answers «no record».
    rt.relays().pool().await.shutdown().await;
    assert_eq!(rt.pq_look_answered().await.unwrap(), (PqState::Off, false), "the home relay never answered");
    rt.shutdown().await;
}

/// Once the key of a backup is in, the import answers whatever happens to
/// the secret: the account is imported, the answer says the secret was not
/// taken and in what state the device is, the session starts, and the same
/// string then gives the secret alone. Before, the error came back with
/// the key already committed, the caller started nothing, and a second try
/// found «an identity already exists».
#[tokio::test]
async fn an_import_whose_secret_fails_after_the_key_is_in_still_answers() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let keys = Keys::generate();
    let secret = *AccountSecret::generate().unwrap().to_bytes();
    let backup = messenger_identity::keys::encrypt_backup_with(&keys, Some((&secret, 1)), "a password", 4).unwrap();

    let (_dir, rt) = bare(&url).await;
    // The store of this device fails where the secret is taken: the table
    // of the key records is out of reach (a disk that does not read).
    sqlx::query("ALTER TABLE msg_pq_keys RENAME TO msg_pq_keys_away").execute(rt.store().pool()).await.unwrap();

    // A wrong password is still an error, and imports nothing.
    assert!(rt.identity_import_backup(&backup, "another password").await.is_err());
    assert!(rt.identity().get().await.unwrap().is_none());

    let came = rt.identity_import_backup(&backup, "a password").await.expect("the key is in: an answer, not an error");
    assert_eq!(came.identity.pubkey, pk(&keys));
    assert_eq!(came.pq, Some(PqAdopted::Refused(code::BACKUP_SECRET_FAILED)));
    assert_eq!(came.state, PqState::Off, "the state the device is left in");
    assert!(rt.identity().pq().await.unwrap().is_none());
    assert!(rt.identity_import_backup(&backup, "a password").await.is_err(), "the account is here: no second import");
    // The store reads again; what the command does next, since it got an
    // answer; and the same string then gives the secret alone.
    sqlx::query("ALTER TABLE msg_pq_keys_away RENAME TO msg_pq_keys").execute(rt.store().pool()).await.unwrap();
    assert_eq!(rt.pq_status().await.unwrap().backup_generation, None, "no backup with the secret is claimed");
    go(&rt).await;
    let taken = rt.pq_take_backup(&backup, "a password").await.unwrap();
    assert_eq!(taken.pq, PqAdopted::Installed { generation: 1 });
    assert_eq!(rt.identity().pq().await.unwrap().map(|pq| pq.generation), Some(1));
    until("ready", || state_is(&rt, PqState::Ready)).await;
    assert_eq!(rt.pq_status().await.unwrap().backup_generation, Some(1));
    rt.shutdown().await;
}

/// The backup of the account that is on the device is the way back for a
/// key that no longer reads (the host's vault keeps it under a key that
/// waits for a PIN nobody has, or gave it up): the key is written again,
/// and the account goes on. While the key reads the import is refused as
/// it always was, and the backup of another account is refused whatever
/// the state of the key, with nothing changed.
#[tokio::test]
async fn the_backup_of_the_account_that_is_here_writes_a_key_that_does_not_read_again() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (keys, other) = (Keys::generate(), Keys::generate());
    let backup = messenger_identity::keys::encrypt_backup_with(&keys, None, "a password", 4).unwrap();
    let foreign = messenger_identity::keys::encrypt_backup_with(&other, None, "a password", 4).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), secrets.clone()).await.unwrap();
    crate::servers::use_veydan_offline(&rt).await;
    tempkey::tests::on_the_relay(&rt, &url).await;

    assert_eq!(rt.identity_import_backup(&backup, "a password").await.unwrap().identity.pubkey, pk(&keys));
    let exists = |r: Result<crate::pqaccount::ImportedBackup>| {
        matches!(r, Err(MessengerError::Invalid(m)) if m == messenger_identity::ERR_IDENTITY_EXISTS)
    };
    assert!(exists(rt.identity_import_backup(&backup, "a password").await), "the key reads: no second import");

    secrets.spoil(messenger_identity::SECRET_KEY_REF);
    assert!(rt.identity().load_keys().await.is_err());
    assert!(exists(rt.identity_import_backup(&foreign, "a password").await), "another account");
    assert!(rt.identity_import_backup(&backup, "another password").await.is_err());
    assert!(rt.identity().load_keys().await.is_err(), "neither wrote anything");

    let came = rt.identity_import_backup(&backup, "a password").await.unwrap();
    assert_eq!(came.identity.pubkey, pk(&keys));
    assert_eq!(came.pq, None);
    assert_eq!(rt.identity().load_keys().await.unwrap().secret_key(), keys.secret_key());
    assert_eq!(rt.identity().get().await.unwrap().unwrap().pubkey, pk(&keys));
    rt.shutdown().await;
}

/// Round 3 of pq/enable. What names a secret in the card of a device and
/// in the note of what an escrow carries is the hash of the key the
/// secret gives: one mark for one secret, another for another, and the
/// very hash the fingerprint of the record of that key ends with —
/// nothing the relays do not show.
#[test]
fn the_mark_of_a_secret_is_the_hash_of_the_key_it_gives() {
    let (one, other) = ([0x11u8; 32], [0x12u8; 32]);
    assert_eq!(crate::pqaccount::key_mark(&one), crate::pqaccount::key_mark(&one));
    assert_ne!(crate::pqaccount::key_mark(&one), crate::pqaccount::key_mark(&other));
    let mine = Mine { generation: 4, key: AccountSecret::from_bytes(one).kem().public_key().clone() };
    assert_eq!(mine.fingerprint(), format!("4|{}", crate::pqaccount::key_mark(&one)));
}

/// A secret of generation 1 whose key stands over `over` (`stands`), or
/// yields to it.
fn drawn(over: &KemPublicKey, stands: bool) -> [u8; 32] {
    loop {
        let secret = AccountSecret::generate().unwrap();
        if pq_keys::outranks(secret.kem().public_key().as_bytes(), over.as_bytes()) == stands {
            return *secret.to_bytes();
        }
    }
}

/// A secret this device made by itself and never showed to anybody — no
/// record of it was ever signed — gives way to the secret a copy of the
/// account brought under the same generation (the twelve words: the
/// automatic turning on ran before the escrow was read), whichever of the
/// two keys stands; and stays to open with. Without a road named, the
/// rule of the two keys alone decides.
#[tokio::test]
async fn a_secret_made_here_and_never_shown_gives_way_to_the_one_a_copy_of_the_account_brought() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me_keys = Keys::generate();
    let (_dir, rt) = made(&url, &nsec_of(&me_keys)).await;
    let own = rt.identity().pq().await.unwrap().unwrap();
    crate::pqaccount::note_origin(rt.store(), &own, Some(PqOrigin::Created)).await.unwrap();
    let (_, mine) = secret_of(&rt).await;
    let (_, my) = my_key(&rt).await;
    // The key of this device stands over the brought one.
    let brought = drawn(&my, false);
    assert_eq!(rt.pq_adopt(&brought, 1).await.unwrap(), PqAdopted::Refused(code::YIELDS), "no road named: the keys decide");
    assert_eq!(secret_of(&rt).await, (1, mine));
    let mut ui = rt.ui_events();
    assert_eq!(rt.pq_adopt_from(&brought, 1, PqOrigin::Words).await.unwrap(), PqAdopted::Installed { generation: 1 });
    assert_eq!(secret_of(&rt).await, (1, brought), "the secret of the account, by the words");
    // Round 3: `unpublished` before and after — the word of the state did
    // not move, and the page is told that the secret did.
    let mut switched = Vec::new();
    while let Ok(ev) = ui.try_recv() {
        if ev.name == UI_EVENT_PQ_STATE && ev.payload.get("switched").is_some() {
            switched.push(ev.payload);
        }
    }
    assert_eq!(switched, vec![serde_json::json!({ "state": "unpublished", "switched": true })]);
    let earlier = rt.identity().pq_earlier().await.unwrap();
    assert!(earlier.len() == 1 && *earlier[0].secret.to_bytes() == mine, "the one made here stays to open with");
    assert_eq!(rt.pq_status().await.unwrap().origin, Some("words"));
    rt.shutdown().await;
}

/// A device whose record stands for the account is brought another secret
/// under its generation (an escrow written by a device that made one at
/// the same moment): the two keys decide, whatever the road. One that
/// yields is refused by its own word (`pq_generation_yields`: the copy it
/// came from may be written over) and nothing moves; one that stands is
/// taken, the secret of this device joins the earlier ones, and the copies
/// noted for it are forgotten, which the page is told.
#[tokio::test]
async fn a_secret_brought_under_the_generation_of_this_device_is_settled_by_the_two_keys() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me_keys = Keys::generate();
    let me = pk(&me_keys);
    let (_dir, a) = linked(&url, &nsec_of(&me_keys)).await;
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    a.pq_escrow_noted(1, None).await.unwrap();
    kept_backup(&a).await;
    let (_, mine) = secret_of(&a).await;
    let (_, my) = my_key(&a).await;

    let yields = drawn(&my, false);
    for road in [PqOrigin::Words, PqOrigin::Link, PqOrigin::Backup] {
        assert_eq!(a.pq_adopt_from(&yields, 1, road).await.unwrap(), PqAdopted::Refused(code::YIELDS));
    }
    assert_eq!(secret_of(&a).await, (1, mine));
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.escrow_generation, s.backup_generation, s.origin), (Some(1), Some(1), Some("created")));

    let stands = drawn(&my, true);
    let mut ui = a.ui_events();
    assert_eq!(a.pq_adopt_from(&stands, 1, PqOrigin::Words).await.unwrap(), PqAdopted::Installed { generation: 1 });
    assert_eq!(secret_of(&a).await, (1, stands));
    let earlier = a.identity().pq_earlier().await.unwrap();
    assert!(earlier.len() == 1 && *earlier[0].secret.to_bytes() == mine);
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.escrow_generation, s.backup_generation, s.origin), (None, None, Some("words")), "the copies were of the secret of before");
    let (mut told, mut switched) = (Vec::new(), Vec::new());
    while let Ok(ev) = ui.try_recv() {
        if ev.name == crate::pqaccount::UI_EVENT_PQ_COPIES {
            told.push((ev.payload["backup_generation"].as_u64(), ev.payload["escrow_generation"].as_u64()));
        }
        if ev.name == UI_EVENT_PQ_STATE && ev.payload.get("switched").is_some() {
            switched.push(ev.payload);
        }
    }
    assert_eq!(told, vec![(None, None)], "the page looks at the copies again");
    assert_eq!(
        switched,
        vec![serde_json::json!({ "state": "unpublished", "switched": true })],
        "and is told that the secret of this device is another one now, as the adoption ends"
    );
    let key = AccountSecret::from_bytes(stands).kem().public_key().clone();
    until("the record of the key that stands is on the relay", || async { records_on(&url, &me).await == vec![(1, key.clone())] }).await;
    a.shutdown().await;
}

/// A store that fails as the secret of this device is read is that error:
/// never «this device holds nothing», on which a brought secret would be
/// weighed against no rival at all.
#[tokio::test]
async fn a_store_that_fails_as_a_secret_is_brought_is_an_error_and_nothing_moves() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me_keys = Keys::generate();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), secrets.clone()).await.unwrap();
    rt.relays().add_user(&url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&nsec_of(&me_keys)).await.unwrap();
    rt.identity().pq_create().await.unwrap();
    let (_, mine) = secret_of(&rt).await;
    let brought = drawn(&my_key(&rt).await.1, true);
    secrets.fail_next_get(messenger_identity::PQ_SECRET_REF);
    let failed = rt.pq_adopt_from(&brought, 1, PqOrigin::Words).await;
    assert!(failed.is_err(), "an error of the store, not an answer: {failed:?}");
    assert_eq!(secret_of(&rt).await, (1, mine));
    assert!(rt.identity().pq_earlier().await.unwrap().is_empty());
    rt.shutdown().await;
}

/// A device made a secret by itself and its loop is about to publish the
/// record: it read the key, asked the relays, and has not signed yet. A
/// restore brings the secret of the account, whose key yields to the one
/// made here; nothing of that one was ever signed, so it gives way and
/// stays to open with. The publication that was on its way signs nothing
/// for it after that (round 3 of pq/enable, F1): a record of a key that
/// only opens would make every device and every peer follow it — this
/// device itself would read it and stand to be confirmed for ever.
#[tokio::test]
async fn a_secret_brought_while_the_record_of_the_one_made_here_is_on_its_way_is_not_followed_by_that_record() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me_keys = Keys::generate();
    let me = pk(&me_keys);
    let (_dir, rt) = made(&url, &nsec_of(&me_keys)).await;
    let own = rt.identity().pq().await.unwrap().unwrap();
    crate::pqaccount::note_origin(rt.store(), &own, Some(PqOrigin::Created)).await.unwrap();
    let (_, made_here) = my_key(&rt).await;
    let brought = drawn(&made_here, false);
    rt.pq.gates.shut("sign");
    go(&rt).await;
    until("the record of the secret made here is about to be signed", || async { rt.pq.gates.came("sign") > 0 }).await;
    assert_eq!(rt.pq_adopt_from(&brought, 1, PqOrigin::Words).await.unwrap(), PqAdopted::Installed { generation: 1 });
    rt.pq.gates.open("sign");
    until("the device settled", || async { matches!(rt.pq_state().await.unwrap(), PqState::Ready | PqState::NeedsConfirm { .. }) }).await;
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Ready, "the record of the key of before was signed after all");
    assert_eq!(secret_of(&rt).await, (1, brought));
    assert_eq!(records_on(&url, &me).await, vec![my_key(&rt).await], "the record of the secret of the account");
    assert!(!rt.pq.signed_mine(&Mine { generation: 1, key: made_here }).await.unwrap());
    rt.shutdown().await;
}

/// The other order of the same race: the adoption looked and found that
/// no record of the secret made here was ever signed, and has not put
/// the brought one in its place yet. The loop signs nothing in between —
/// the look, the install and the signing go one at a time — or the
/// secret would be written over as «never shown» with its record on the
/// relays.
#[tokio::test]
async fn no_record_is_signed_between_the_look_that_found_none_and_the_brought_secret_taking_its_place() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me_keys = Keys::generate();
    let me = pk(&me_keys);
    let (_dir, rt) = made(&url, &nsec_of(&me_keys)).await;
    let own = rt.identity().pq().await.unwrap().unwrap();
    crate::pqaccount::note_origin(rt.store(), &own, Some(PqOrigin::Created)).await.unwrap();
    let (_, made_here) = my_key(&rt).await;
    let before = Mine { generation: 1, key: made_here.clone() };
    let brought = drawn(&made_here, false);
    rt.pq.gates.shut("sign");
    rt.pq.gates.shut("adopt");
    go(&rt).await;
    until("the record of the secret made here is about to be signed", || async { rt.pq.gates.came("sign") > 0 }).await;
    let mut adoption = Box::pin(rt.pq_adopt_from(&brought, 1, PqOrigin::Words));
    tokio::select! {
        biased;
        done = &mut adoption => panic!("the adoption did not wait: {done:?}"),
        _ = until("the adoption found that nothing was signed", || async { rt.pq.gates.came("adopt") > 0 }) => {}
    }
    // The loop goes on to sign, and waits for the adoption instead.
    rt.pq.gates.open("sign");
    let watched = async {
        for _ in 0..30 {
            if rt.pq.signed_mine(&before).await.unwrap() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    };
    tokio::select! {
        biased;
        done = &mut adoption => panic!("the adoption did not wait: {done:?}"),
        signed = watched => assert!(!signed, "a record was signed while the brought secret was taking the place of the one made here"),
    }
    rt.pq.gates.open("adopt");
    assert_eq!(adoption.await.unwrap(), PqAdopted::Installed { generation: 1 });
    until("the device settled", || async { matches!(rt.pq_state().await.unwrap(), PqState::Ready | PqState::NeedsConfirm { .. }) }).await;
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Ready);
    assert_eq!(secret_of(&rt).await, (1, brought));
    assert_eq!(records_on(&url, &me).await, vec![my_key(&rt).await]);
    assert!(!rt.pq.signed_mine(&before).await.unwrap());
    rt.shutdown().await;
}

/// Round 4 of pq/enable, D1. Two copies of the account bring a secret
/// each at the same moment (the twelve words and a device link), to a
/// device that made one by itself and never showed it. The first takes
/// its place. The second is weighed against what the device holds when
/// its own turn comes — the secret of the account the first brought,
/// which is no secret «made here and never shown» and whose key stands
/// over the second: it yields, and nothing moves. Weighed against what
/// the device held before the first was installed, it wrote the account's
/// secret over as one never shown, whichever of the two keys stands.
#[tokio::test]
async fn a_second_secret_brought_at_once_is_weighed_against_the_one_the_first_put_in_place() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay
        .url()
        .await
        .as_str_without_trailing_slash()
        .to_string();
    let me_keys = Keys::generate();
    let (_dir, rt) = made(&url, &nsec_of(&me_keys)).await;
    let own = rt.identity().pq().await.unwrap().unwrap();
    crate::pqaccount::note_origin(rt.store(), &own, Some(PqOrigin::Created))
        .await
        .unwrap();
    let (_, made_here) = my_key(&rt).await;
    // The key made here stands over the first brought, and that one over
    // the second: by the rule of the two keys neither would be taken.
    let first = drawn(&made_here, false);
    let first_key = AccountSecret::from_bytes(first).kem().public_key().clone();
    let second = loop {
        let second = drawn(&first_key, false);
        let key = AccountSecret::from_bytes(second).kem().public_key().clone();
        if !pq_keys::outranks(key.as_bytes(), made_here.as_bytes()) {
            break second;
        }
    };
    rt.pq.gates.shut("adopt");
    rt.pq.gates.shut("adopted");
    let mut one = Box::pin(rt.pq_adopt_from(&first, 1, PqOrigin::Words));
    tokio::select! {
        biased;
        done = &mut one => panic!("the first adoption did not wait: {done:?}"),
        _ = until("the first adoption is about to install", || async { rt.pq.gates.came("adopt") > 0 }) => {}
    }
    // The second comes while the first has not installed yet.
    let mut two = Box::pin(rt.pq_adopt_from(&second, 1, PqOrigin::Link));
    tokio::select! {
        biased;
        done = &mut one => panic!("the first adoption did not wait: {done:?}"),
        done = &mut two => panic!("the second adoption did not wait for the first: {done:?}"),
        _ = tokio::time::sleep(Duration::from_millis(700)) => {}
    }
    assert_eq!(rt.pq.gates.came("adopt"), 1, "one adoption at a time");
    // The first installs and stops before it writes down the road its
    // secret came by; the second has its turn meanwhile.
    rt.pq.gates.open("adopt");
    let second_said = tokio::select! {
        biased;
        done = &mut one => panic!("the first adoption did not wait: {done:?}"),
        said = &mut two => Some(said.unwrap()),
        // It installed as well, and stands where the first does.
        _ = until("the second adoption installed too", || async { rt.pq.gates.came("adopted") > 1 }) => None,
    };
    assert_eq!(
        second_said,
        Some(PqAdopted::Refused(code::YIELDS)),
        "the secret of the account stands"
    );
    assert_eq!(rt.pq.gates.came("adopted"), 1, "the first had installed");
    rt.pq.gates.open("adopted");
    assert_eq!(one.await.unwrap(), PqAdopted::Installed { generation: 1 });
    assert_eq!(secret_of(&rt).await, (1, first));
    assert_eq!(
        rt.identity().pq_earlier().await.unwrap().len(),
        1,
        "the one made here alone opens what was sealed to it"
    );
    rt.shutdown().await;
}

/// Round 4 of pq/enable, D3. «Settled» is asked of one secret, named by
/// the mark of its key: yes only when that very secret is the one this
/// device holds and its record came back. Whoever read the secret and
/// then asks is never answered of another one that took its place in
/// between: once a copy of the account brought another secret, the one of
/// before is not settled, whatever the state of the device says, and the
/// new one is settled only when its own record is back.
#[tokio::test]
async fn settled_is_answered_of_the_secret_it_is_asked_about() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay
        .url()
        .await
        .as_str_without_trailing_slash()
        .to_string();
    let me_keys = Keys::generate();
    let me = pk(&me_keys);

    // Made, and no record of it signed: not settled.
    let (_dir, alone) = made(&url, &nsec_of(&Keys::generate())).await;
    let (_, unshown) = secret_of(&alone).await;
    assert!(
        !alone
            .pq_settled_as(&crate::pqaccount::key_mark(&unshown))
            .await
            .unwrap(),
        "no record of it came back"
    );
    alone.shutdown().await;

    let (_dir, a) = linked(&url, &nsec_of(&me_keys)).await;
    assert!(
        !a.pq_settled_as(&crate::pqaccount::key_mark(&[0x31; 32]))
            .await
            .unwrap(),
        "a device without a secret"
    );
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    let (_, mine) = secret_of(&a).await;
    let (_, my) = my_key(&a).await;
    let mark = crate::pqaccount::key_mark(&mine);
    assert!(
        a.pq_settled_as(&mark).await.unwrap(),
        "the secret of this device, its record back"
    );
    let stands = drawn(&my, true);
    let other = crate::pqaccount::key_mark(&stands);
    assert!(
        !a.pq_settled_as(&other).await.unwrap(),
        "a secret this device does not hold"
    );

    // Another secret takes its place.
    assert_eq!(
        a.pq_adopt_from(&stands, 1, PqOrigin::Words).await.unwrap(),
        PqAdopted::Installed { generation: 1 }
    );
    let key = AccountSecret::from_bytes(stands).kem().public_key().clone();
    until("the record of the key that stands is back", || async {
        records_on(&url, &me).await == vec![(1, key.clone())]
            && a.pq_state().await.unwrap() == PqState::Ready
    })
    .await;
    assert!(
        !a.pq_settled_as(&mark).await.unwrap(),
        "the device is ready, and not with the secret asked about"
    );
    assert!(a.pq_settled_as(&other).await.unwrap());
    a.shutdown().await;
}

/// №1 and №2 of the review of 2026-12-12: a key backup made here is no
/// copy until the person says it is kept. The making notes nothing and
/// tells the page nothing; the word of the person, by the generation and
/// the mark the making named, notes that very generation, never whatever
/// the device holds at the moment of the word; a backup of a secret the
/// device no longer holds (made anew, or another one taken under the same
/// generation) is refused and nothing is noted.
#[tokio::test]
async fn a_key_backup_counts_only_once_the_person_says_it_is_kept() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_dir, a) = linked(&url, &nsec_of(&Keys::generate())).await;
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    let mut ui = a.ui_events();
    let mut copies = move || {
        let mut told = Vec::new();
        while let Ok(ev) = ui.try_recv() {
            if ev.name == crate::pqaccount::UI_EVENT_PQ_COPIES {
                told.push(ev.payload);
            }
        }
        told
    };

    // Made: the line and what names it; nothing noted, nothing told.
    let made = a.pq_backup_export("a password").await.unwrap();
    assert!(made.line.starts_with("vbackup1"));
    assert_eq!((made.generation, made.mark.clone()), (1, Some(crate::pqaccount::key_mark(&secret_of(&a).await.1))));
    assert!(!format!("{made:?}").contains(&made.line), "the string is never in a log");
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.backup_generation, s.backup_predates, s.copies_forgotten), (None, true, false), "made, not kept: no copy");
    assert!(copies().is_empty(), "the page is told nothing of a line only made");

    // A word that does not name this backup notes nothing.
    let other = crate::pqaccount::key_mark(&[0x21; 32]);
    assert_eq!(refused(a.pq_backup_kept(1, Some(&other)).await), Some(code::BACKUP_STALE));
    assert_eq!(refused(a.pq_backup_kept(1, None).await), Some(code::BACKUP_STALE));
    assert_eq!(refused(a.pq_backup_kept(2, made.mark.as_deref()).await), Some(code::BACKUP_STALE));
    assert_eq!(refused(a.pq_backup_kept(0, None).await), Some(code::BACKUP_STALE), "the device holds a secret the line would lack");
    assert_eq!(a.pq_status().await.unwrap().backup_generation, None);
    assert!(copies().is_empty());

    // The word of the person: now it counts, and the page is told.
    a.pq_backup_kept(made.generation, made.mark.as_deref()).await.unwrap();
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.backup_generation, s.backup_predates), (Some(1), false));
    assert_eq!(
        copies(),
        vec![serde_json::json!({ "backup_generation": 1, "escrow_generation": null, "copies_forgotten": false })]
    );

    // A line made, then the secret made anew before the word: the word on
    // the old line is refused, and the new generation is not noted for it.
    let before = a.pq_backup_export("a password").await.unwrap();
    assert_eq!(a.pq_reset_account(RESET_WORD).await.unwrap().state, PqState::Ready);
    assert_eq!(refused(a.pq_backup_kept(before.generation, before.mark.as_deref()).await), Some(code::BACKUP_STALE));
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.generation, s.backup_generation, s.backup_predates), (Some(2), Some(1), true), "the copy of before is all there is");
    let now = a.pq_backup_export("a password").await.unwrap();
    assert_eq!(now.generation, 2);
    a.pq_backup_kept(now.generation, now.mark.as_deref()).await.unwrap();
    assert_eq!(a.pq_status().await.unwrap().backup_generation, Some(2));
    a.shutdown().await;
}

/// The backup of a line made under one secret, said to be kept after
/// another secret took its place under the very generation (two devices
/// made one each; the brought one stands): refused by its mark, though
/// the number is the same. The copies of before are forgotten and the
/// status says so ([`crate::pqaccount::PqStatus::copies_forgotten`]) until
/// a copy of the secret of now is noted.
#[tokio::test]
async fn a_backup_of_a_secret_replaced_under_its_generation_is_no_copy_of_the_new_one() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_dir, a) = linked(&url, &nsec_of(&Keys::generate())).await;
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    kept_backup(&a).await;
    let late = a.pq_backup_export("a password").await.unwrap();
    assert!(!a.pq_status().await.unwrap().copies_forgotten, "a copy is noted");

    let (_, my) = my_key(&a).await;
    let stands = drawn(&my, true);
    assert_eq!(a.pq_adopt_from(&stands, 1, PqOrigin::Words).await.unwrap(), PqAdopted::Installed { generation: 1 });
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.backup_generation, s.escrow_generation, s.copies_forgotten), (None, None, true), "forgotten, and said so");
    assert_eq!(late.generation, 1);
    assert_eq!(refused(a.pq_backup_kept(late.generation, late.mark.as_deref()).await), Some(code::BACKUP_STALE), "the same number, another key");
    assert!(a.pq_status().await.unwrap().copies_forgotten);

    let line = kept_backup(&a).await;
    assert!(line.starts_with("vbackup1"));
    let s = a.pq_status().await.unwrap();
    assert_eq!((s.backup_generation, s.backup_predates, s.copies_forgotten), (Some(1), false, false));
    // A device that never noted a copy was never «forgotten».
    let (_b_dir, b) = linked(&url, &nsec_of(&Keys::generate())).await;
    assert_eq!(b.pq_enable().await.unwrap().state, PqState::Ready);
    assert!(!b.pq_status().await.unwrap().copies_forgotten);
    a.shutdown().await;
    b.shutdown().await;
}

/// №23 of the review of 2026-12-12: two devices made a secret each at
/// once; the one that turned out to yield made a key backup and wrote the
/// escrow while it believed it was the holder. While it waits for its
/// confirmation, those copies carry its own secret and not the account's:
/// its status says they predate (a sign-out there says no copy of the key
/// is kept), and what its card tells the other devices is «without the
/// secret» (`0`), whatever the number. A line made before and said to be
/// kept now is refused. The device whose key stands is not touched.
#[tokio::test]
async fn the_copies_of_a_device_whose_secret_yields_are_none_of_the_account() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let keys = Keys::generate();
    let me = pk(&keys);
    let [(_s_dir, stands), (_y_dir, yields)] = two_made(&url, &nsec_of(&keys)).await;
    go(&yields).await;
    until("the first is the holder while it is alone", || state_is(&yields, PqState::Ready)).await;
    kept_backup(&yields).await;
    yields.pq_escrow_noted(1, None).await.unwrap();
    let late = yields.pq_backup_export("a password").await.unwrap();
    let s = yields.pq_status().await.unwrap();
    assert_eq!((s.backup_generation, s.backup_predates, s.escrow_predates), (Some(1), false, false), "a holder, as it believes");
    assert_eq!((s.backup_carried(), s.escrow_carried(), s.holds_foreign()), (Some(1), Some(1), false));

    go(&stands).await;
    settled(&url, &me, &stands, &yields).await;
    let s = yields.pq_status().await.unwrap();
    assert_eq!((s.state, s.holds_secret, s.generation), (PqState::NeedsConfirm { record_gen: 1 }, true, Some(1)));
    assert!(s.holds_foreign());
    assert_eq!((s.backup_generation, s.escrow_generation), (Some(1), Some(1)), "what was made is remembered");
    assert_eq!((s.backup_predates, s.escrow_predates), (true, true), "and carries nothing of the account's key");
    assert_eq!((s.backup_carried(), s.escrow_carried()), (Some(0), Some(0)), "the card says «without the secret»");
    let json = serde_json::to_value(&s).unwrap();
    assert_eq!((&json["backup_predates"], &json["escrow_predates"]), (&serde_json::json!(true), &serde_json::json!(true)));
    assert_eq!(refused(yields.pq_backup_kept(late.generation, late.mark.as_deref()).await), Some(code::BACKUP_STALE));
    assert_eq!(yields.pq_status().await.unwrap().backup_generation, Some(1));

    let s = stands.pq_status().await.unwrap();
    assert!(!s.holds_foreign());
    assert_eq!((s.state, s.backup_generation, s.backup_carried()), (PqState::Ready, None, None));
    stands.shutdown().await;
    yields.shutdown().await;
}
