// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The safety code of a pair and my check of it (`crate::pqsafety`;
//! internal/pq-plan.md §7а, internal/messenger-wire.md §3, «Код
//! безопасности»): the keys come through the handler of key records, the
//! secret of the account through the identity, the checks go out and come
//! in through the snapshot of my relations as the session builds and reads
//! it, and the answers are those of the runtime the commands call.

use super::*;
use crate::pqaccount::code_of;
use crate::pqsafety::{PqPeerKey, PqWay, UI_EVENT_PQ_VERIFIED};
use crate::relations::RelationsHandler;
use messenger_store::pq_verified;
use veydan_pq::SafetyCode;

/// A runtime of the account `y` with a session, kept off the network.
async fn offline_as(y: &Keys) -> (tempfile::TempDir, MessengerRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.relays().set_silent(true).await.unwrap();
    crate::servers::use_veydan_offline(&rt).await;
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    rt.pq.tell_offline();
    rt.pq.mark_told(&pk(y)).await;
    assert!(rt.refresh_signer().await.unwrap());
    (dir, rt)
}

/// The record of `key` under `generation` of `who`, taken by `rt` as a
/// relay brings it.
async fn key_of(rt: &MessengerRuntime, who: &Keys, key: &KemPublicKey, generation: u32) {
    heard(rt, &record(who, &content(key, generation), 1_000 + u64::from(generation))).await;
}

/// `rt`, the device of `y`, made ready off the network: the secret `bytes`
/// of `generation` in its identity (one it made, or one brought), and the
/// record of the account with the key of that secret, as a relay brings
/// it back. The key.
async fn make_ready(rt: &MessengerRuntime, y: &Keys, bytes: [u8; 32], generation: u32) -> KemPublicKey {
    rt.identity().pq_install(bytes, generation).await.unwrap();
    let key = AccountSecret::from_bytes(bytes).kem().public_key().clone();
    key_of(rt, y, &key, generation).await;
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Ready);
    key
}

/// [`offline_as`], ready ([`make_ready`]).
async fn ready_as(y: &Keys, bytes: [u8; 32], generation: u32) -> (tempfile::TempDir, MessengerRuntime, KemPublicKey) {
    let (dir, rt) = offline_as(y).await;
    let key = make_ready(&rt, y, bytes, generation).await;
    (dir, rt, key)
}

fn xonly(k: &Keys) -> [u8; 32] {
    k.public_key().to_bytes()
}

/// The code of the two people, as either computes it.
fn code(a: &Keys, a_kem: &KemPublicKey, b: &Keys, b_kem: &KemPublicKey) -> SafetyCode {
    SafetyCode::of(&xonly(a), a_kem, &xonly(b), b_kem)
}

fn word(e: MessengerError) -> &'static str {
    code_of(&e).unwrap_or_else(|| panic!("not a word: {e}"))
}

/// «The codes match», said over the code the page shows now (its
/// `code_mark`), as the page sends it.
async fn say_match(rt: &MessengerRuntime, peer: &PubKey) -> Result<()> {
    let shown = rt.pq_peer(peer).await.unwrap().code_mark;
    rt.pq_verify(peer, None, shown.as_deref()).await
}

/// The events told to the page so far, by name.
fn told(ui: &mut tokio::sync::broadcast::Receiver<UiEvent>, name: &str) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    while let Ok(ev) = ui.try_recv() {
        if ev.name == name {
            out.push(ev.payload);
        }
    }
    out
}

/// Until the event `name` with `payload` is told to the page.
async fn until_told(ui: &mut tokio::sync::broadcast::Receiver<UiEvent>, name: &str, payload: &serde_json::Value) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(WAIT_SECS);
    loop {
        match tokio::time::timeout_at(deadline, ui.recv()).await {
            Ok(Ok(ev)) if ev.name == name && &ev.payload == payload => return,
            Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(e)) => panic!("{e}"),
            Err(_) => panic!("not within {WAIT_SECS} s: {name} {payload} told"),
        }
    }
}

/// What the person sees on a ready device with both keys here: the code
/// of the two keys kept, its mark and QR, their key as taken; a check made
/// on the person's word over the code shown stands while both keys stay —
/// a record that only confirms a key keeps it — owes the snapshot and is
/// told to the page.
#[tokio::test]
async fn a_check_stands_while_both_keys_stay() {
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (_dir, a, my_key) = ready_as(&anna, [1; 32], 1).await;
    let her_key = fresh_key();
    key_of(&a, &vera, &her_key, 1).await;
    let want = code(&anna, &my_key, &vera, &her_key);
    let mut ui = a.ui_events();

    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    let row = pq_keys::get(a.store(), pk(&vera).as_hex()).await.unwrap().unwrap();
    assert_eq!(view.way, PqWay::Hybrid, "both keys here, the device ready, nothing came classically");
    assert_eq!(
        view.key,
        Some(PqPeerKey {
            generation: 1,
            mark: crate::pqaccount::key_mark_of(&her_key),
            first_seen_at: row.first_seen_at,
            confirmed_at: row.confirmed_at,
        })
    );
    assert_eq!(view.code, Some(want.groups()));
    assert_eq!(view.code_mark, Some(want.mark()));
    assert_eq!(view.qr, messenger_links::qr::svg(&want.qr()));
    assert!(view.qr.as_deref().is_some_and(|svg| svg.starts_with("<svg")));
    assert_eq!((view.verified_at, view.verified_lost), (None, false));
    assert!(view.changes.is_empty());

    a.dm().relations_settled().await.unwrap();
    a.pq_verify(&pk(&vera), None, Some(&want.mark())).await.unwrap();
    let kept = pq_verified::get(a.store(), pk(&vera).as_hex()).await.unwrap().unwrap();
    assert_eq!(kept.mark, want.mark());
    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!((view.verified_at, view.verified_lost), (Some(kept.at), false));
    assert_eq!(told(&mut ui, UI_EVENT_PQ_VERIFIED), [serde_json::json!({ "peer": pk(&vera).as_hex() })]);
    assert!(a.dm().relations_owed().await.unwrap(), "the check goes to my other devices");

    // Her record again, the same key: the check stands.
    heard(&a, &record(&vera, &content(&her_key, 1), 5_000)).await;
    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!((view.verified_at, view.verified_lost), (Some(kept.at), false));
    a.shutdown().await;
}

/// A new key of the person (a greater generation: whoever holds her nsec
/// could publish one) makes another code: the check is lost by itself,
/// the change is listed, and a check of the new code stands again.
#[tokio::test]
async fn a_changed_key_of_the_peer_makes_the_check_lost() {
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (_dir, a, my_key) = ready_as(&anna, [2; 32], 1).await;
    key_of(&a, &vera, &fresh_key(), 1).await;
    say_match(&a, &pk(&vera)).await.unwrap();

    let checked = pq_verified::get(a.store(), pk(&vera).as_hex()).await.unwrap().unwrap();

    let other = fresh_key();
    key_of(&a, &vera, &other, 2).await;
    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!((view.verified_at, view.verified_lost), (None, true));
    assert_eq!(view.lost_check_at, Some(checked.at), "the warning knows which changes it tells");
    assert_eq!(view.code, Some(code(&anna, &my_key, &vera, &other).groups()));
    assert_eq!(view.key.as_ref().map(|k| k.generation), Some(2));
    assert_eq!(view.changes.iter().map(|c| (c.from_generation, c.to_generation)).collect::<Vec<_>>(), [(1, 2)]);

    say_match(&a, &pk(&vera)).await.unwrap();
    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert!(view.verified_at.is_some() && !view.verified_lost, "the new code checked");
    assert_eq!(view.lost_check_at, None);
    a.shutdown().await;
}

/// The secret of my account made anew (a greater generation, here or
/// brought from another device of mine, its record back) changes every
/// code: every check is lost at once, nothing written.
#[tokio::test]
async fn a_new_key_of_mine_makes_every_check_lost() {
    let (anna, vera, boris) = (Keys::generate(), Keys::generate(), Keys::generate());
    let (_dir, a, _) = ready_as(&anna, [3; 32], 1).await;
    for peer in [&vera, &boris] {
        key_of(&a, peer, &fresh_key(), 1).await;
        say_match(&a, &pk(peer)).await.unwrap();
    }
    make_ready(&a, &anna, [4; 32], 2).await;
    for peer in [&vera, &boris] {
        let view = a.pq_peer(&pk(peer)).await.unwrap();
        assert_eq!((view.verified_at, view.verified_lost), (None, true));
        assert!(pq_verified::get(a.store(), pk(peer).as_hex()).await.unwrap().is_some_and(|c| !c.mark.is_empty()), "nothing written");
    }
    a.shutdown().await;
}

/// The check taken back: gone from the view, kept as an empty mark so the
/// taking back travels, owed and told. Taking back what is not checked
/// does nothing.
#[tokio::test]
async fn a_check_taken_back_is_gone_and_travels() {
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (_dir, a, _) = ready_as(&anna, [5; 32], 1).await;
    key_of(&a, &vera, &fresh_key(), 1).await;
    say_match(&a, &pk(&vera)).await.unwrap();
    let checked = pq_verified::get(a.store(), pk(&vera).as_hex()).await.unwrap().unwrap();
    let mut ui = a.ui_events();
    a.dm().relations_settled().await.unwrap();

    a.pq_unverify(&pk(&vera)).await.unwrap();
    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!((view.verified_at, view.verified_lost), (None, false));
    let kept = pq_verified::get(a.store(), pk(&vera).as_hex()).await.unwrap().unwrap();
    assert!(kept.mark.is_empty() && kept.at > checked.at, "an empty mark, dated after the check");
    assert_eq!(told(&mut ui, UI_EVENT_PQ_VERIFIED), [serde_json::json!({ "peer": pk(&vera).as_hex() })]);
    assert!(a.dm().relations_owed().await.unwrap());

    a.pq_unverify(&pk(&vera)).await.unwrap();
    a.pq_unverify(&pk(&Keys::generate())).await.unwrap();
    assert!(told(&mut ui, UI_EVENT_PQ_VERIFIED).is_empty(), "nothing to take back");
    assert_eq!(pq_verified::get(a.store(), pk(&vera).as_hex()).await.unwrap(), Some(kept));
    a.shutdown().await;
}

/// A device that is not ready shows no code and takes no check:
/// `pq_device_not_ready`. On a ready one, without a key of the person
/// there is no code (`pq_no_code`); a scanned QR is compared whole — the
/// code of another pair, a text that is no safety code, a broken one:
/// `pq_code_mismatch`, nothing written; the person's own, in capitals and
/// with spaces about it, is the code.
#[tokio::test]
async fn a_qr_that_is_not_the_code_and_a_missing_key_are_refused() {
    let (anna, vera, boris) = (Keys::generate(), Keys::generate(), Keys::generate());
    let (_dir, a) = offline_as(&anna).await;

    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!((view.way, view.key.clone(), view.code.clone(), view.code_mark.clone(), view.qr.clone()), (PqWay::Unknown, None, None, None, None));
    assert_eq!((view.verified_at, view.verified_lost), (None, false));
    assert_eq!(word(a.pq_verify(&pk(&vera), None, None).await.unwrap_err()), "pq_device_not_ready");
    let her_key = fresh_key();
    key_of(&a, &vera, &her_key, 1).await;
    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!(view.way, PqWay::ClassicalDevice);
    assert!(view.key.is_some() && view.code.is_none() && view.qr.is_none(), "no secret here: no code");
    assert_eq!(word(a.pq_verify(&pk(&vera), None, None).await.unwrap_err()), "pq_device_not_ready");

    let my_key = make_ready(&a, &anna, [6; 32], 1).await;
    assert!(a.pq_peer(&pk(&boris)).await.unwrap().code.is_none());
    assert_eq!(word(a.pq_verify(&pk(&boris), None, None).await.unwrap_err()), "pq_no_code", "no key of boris");
    let theirs = code(&anna, &my_key, &boris, &fresh_key()).qr();
    let ours = code(&anna, &my_key, &vera, &her_key).qr();
    for qr in [theirs.as_str(), "hello", "veydan:safety:1:zz", &ours[..ours.len() - 2], ""] {
        assert_eq!(word(a.pq_verify(&pk(&vera), Some(qr), None).await.unwrap_err()), "pq_code_mismatch", "{qr}");
    }
    assert_eq!(pq_verified::get(a.store(), pk(&vera).as_hex()).await.unwrap(), None, "nothing written");

    let shouted = format!("  veydan:safety:1:{}  ", ours.strip_prefix("veydan:safety:1:").unwrap().to_uppercase());
    a.pq_verify(&pk(&vera), Some(&shouted), None).await.unwrap();
    assert!(a.pq_peer(&pk(&vera)).await.unwrap().verified_at.is_some());
    a.shutdown().await;
}

/// The attack the rule of readiness closes (the review in two lenses, 1):
/// whoever holds anna's nsec publishes a record of her account of a
/// greater generation with a key of their own. Vera's device takes it by
/// the ratchet and shows the code of that key; anna's device, which goes
/// to be confirmed, would show the very same code — the two would compare
/// and agree on the attacker's key. It shows none, and takes no check,
/// neither on the word nor by the QR.
#[tokio::test]
async fn a_device_that_is_not_ready_shows_no_code_and_takes_no_check() {
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (_d1, a, anna_key) = ready_as(&anna, [7; 32], 1).await;
    let (_d2, v, vera_key) = ready_as(&vera, [8; 32], 1).await;
    key_of(&a, &vera, &vera_key, 1).await;
    key_of(&v, &anna, &anna_key, 1).await;
    assert_eq!(a.pq_peer(&pk(&vera)).await.unwrap().code, v.pq_peer(&pk(&anna)).await.unwrap().code, "ready: one code");

    let forged = fresh_key();
    for rt in [&a, &v] {
        key_of(rt, &anna, &forged, 2).await;
    }
    assert!(matches!(a.pq_state().await.unwrap(), PqState::NeedsConfirm { record_gen: 2 }));
    let attackers = code(&anna, &forged, &vera, &vera_key);
    assert_eq!(v.pq_peer(&pk(&anna)).await.unwrap().code, Some(attackers.groups()), "vera's device shows the code of the forged key");
    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!((view.code, view.code_mark, view.qr), (None, None, None), "anna's device shows it not");
    assert_eq!(view.way, PqWay::Unconfirmed);
    // Her code was checked when both were ready: the record that came of
    // anna's account is not the key checked, and anna's device says so,
    // without a code to vouch for the forged key.
    assert_eq!((view.verified_at, view.verified_lost), (None, false), "nothing was checked here");
    assert_eq!(word(a.pq_verify(&pk(&vera), None, Some(&attackers.mark())).await.unwrap_err()), "pq_device_not_ready");
    assert_eq!(word(a.pq_verify(&pk(&vera), Some(&attackers.qr()), None).await.unwrap_err()), "pq_device_not_ready");
    assert_eq!(pq_verified::get(a.store(), pk(&vera).as_hex()).await.unwrap(), None, "nothing written");
    a.shutdown().await;
    v.shutdown().await;
}

/// The person's word is on the code they read: a key of the person that
/// came while they compared makes another code, and «the codes match»
/// over the mark of the code read is refused, as is a word with no mark;
/// over the code shown now it stands.
#[tokio::test]
async fn a_word_on_a_code_that_changed_meanwhile_is_refused() {
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (_dir, a, _) = ready_as(&anna, [9; 32], 1).await;
    key_of(&a, &vera, &fresh_key(), 1).await;
    let read = a.pq_peer(&pk(&vera)).await.unwrap().code_mark.unwrap();

    key_of(&a, &vera, &fresh_key(), 2).await;
    assert_eq!(word(a.pq_verify(&pk(&vera), None, Some(&read)).await.unwrap_err()), "pq_code_mismatch");
    assert_eq!(word(a.pq_verify(&pk(&vera), None, None).await.unwrap_err()), "pq_code_mismatch", "a word on no code");
    assert_eq!(word(a.pq_verify(&pk(&vera), None, Some("")).await.unwrap_err()), "pq_code_mismatch");
    assert_eq!(pq_verified::get(a.store(), pk(&vera).as_hex()).await.unwrap(), None, "nothing written");

    let now = a.pq_peer(&pk(&vera)).await.unwrap().code_mark.unwrap();
    assert_ne!(now, read);
    a.pq_verify(&pk(&vera), None, Some(&now)).await.unwrap();
    assert_eq!(pq_verified::get(a.store(), pk(&vera).as_hex()).await.unwrap().map(|c| c.mark), Some(now));
    a.shutdown().await;
}

/// Two keys of one generation of the person, the second the one that
/// stands, within the minutes of settling: the key is replaced without a
/// line in the chat, but the code is of the key of now — a check of the
/// first is lost, and the page hears `pq.verified {peer}` so it reads the
/// person again.
#[tokio::test]
async fn a_quiet_replacement_of_their_key_tells_the_page() {
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (_dir, a, my_key) = ready_as(&anna, [10; 32], 1).await;
    let (stands, yields) = two_keys();
    key_of(&a, &vera, &yields, 1).await;
    say_match(&a, &pk(&vera)).await.unwrap();

    let effects = heard(&a, &record(&vera, &content(&stands, 1), 2_000)).await;
    let emitted: Vec<&UiEvent> = effects.iter().filter_map(|e| if let Effect::Emit(ev) = e { Some(ev) } else { None }).collect();
    assert_eq!(emitted.len(), 1, "{emitted:?}");
    assert_eq!((emitted[0].name.as_str(), &emitted[0].payload), (UI_EVENT_PQ_VERIFIED, &serde_json::json!({ "peer": pk(&vera).as_hex() })));
    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert!(view.changes.is_empty(), "quiet: no change of the key listed");
    assert_eq!(view.code, Some(code(&anna, &my_key, &vera, &stands).groups()));
    assert_eq!((view.verified_at, view.verified_lost), (None, true));
    a.shutdown().await;
}

/// The snapshot of `from` as its session builds it, taken by `to` as its
/// ingress hands it on: what `to` tells the page.
async fn list_goes(from: &MessengerRuntime, to: &MessengerRuntime, keys: &Keys) -> Vec<UiEvent> {
    let (_, events) = from.dm().build_relations_snapshot(keys, SystemClock.now().secs()).await.unwrap();
    assert!(!events.is_empty(), "a list to give");
    let me = pk(keys);
    let ctx = Context { my_pubkey: me, session_started_at: Timestamp(0), clock: Arc::new(SystemClock) };
    let mut out = Vec::new();
    for e in events {
        let event: Event = serde_json::from_value(e.json).unwrap();
        let inbound = messenger_ingress::classify(&raw_of(&event), Some(keys), None);
        let messenger_core::Inbound::Meta(meta) = inbound else { panic!("not a meta event: {inbound:?}") };
        for fx in RelationsHandler::new(to.dm().clone()).handle(meta, &ctx).await.unwrap() {
            if let Effect::Emit(ev) = fx {
                out.push(ev);
            }
        }
    }
    out
}

/// My computer checks the code with vera, my phone holds the same secret
/// and her key: the check comes with the list, stands there as here and is
/// told to its page; taken back on the computer, it is taken back on the
/// phone. A check made on the phone later stands over an older one of the
/// computer.
#[tokio::test]
async fn the_checks_reach_my_other_device_through_the_list() {
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (_d1, computer, _) = ready_as(&anna, [11; 32], 1).await;
    let (_d2, phone, _) = ready_as(&anna, [11; 32], 1).await;
    let her_key = fresh_key();
    for rt in [&computer, &phone] {
        key_of(rt, &vera, &her_key, 1).await;
    }
    let peer_told = serde_json::json!({ "peer": pk(&vera).as_hex() });
    let verified = |evs: &[UiEvent]| evs.iter().filter(|e| e.name == UI_EVENT_PQ_VERIFIED).map(|e| e.payload.clone()).collect::<Vec<_>>();

    say_match(&computer, &pk(&vera)).await.unwrap();
    let at = computer.pq_peer(&pk(&vera)).await.unwrap().verified_at;
    assert!(at.is_some());
    assert_eq!(verified(&list_goes(&computer, &phone, &anna).await), std::slice::from_ref(&peer_told));
    let view = phone.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!((view.verified_at, view.verified_lost), (at, false));
    assert!(verified(&list_goes(&computer, &phone, &anna).await).is_empty(), "the same list again tells nothing");

    computer.pq_unverify(&pk(&vera)).await.unwrap();
    assert_eq!(verified(&list_goes(&computer, &phone, &anna).await), std::slice::from_ref(&peer_told));
    let view = phone.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!((view.verified_at, view.verified_lost), (None, false), "the taking back came");

    // The phone checks again, after the computer took it back: its list
    // brings the check to the computer, the computer's older word does
    // not undo it on the phone.
    say_match(&phone, &pk(&vera)).await.unwrap();
    assert_eq!(verified(&list_goes(&phone, &computer, &anna).await), [peer_told]);
    assert!(computer.pq_peer(&pk(&vera)).await.unwrap().verified_at.is_some());
    sqlx::query("UPDATE msg_pq_verified SET at = at - 10").execute(computer.store().pool()).await.unwrap();
    pq_verified::put(computer.store(), pk(&vera).as_hex(), "", 1).await.unwrap();
    list_goes(&computer, &phone, &anna).await;
    assert!(phone.pq_peer(&pk(&vera)).await.unwrap().verified_at.is_some(), "an older taking back is left");
    computer.shutdown().await;
    phone.shutdown().await;
}

/// A device of a new account whose protection is ready, on the relay
/// `url` (`crate::testing::log_in_protected`).
async fn protected_on(url: &str) -> (tempfile::TempDir, MessengerRuntime, PubKey) {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    let me = crate::testing::log_in_protected(&rt, &[url]).await.pubkey;
    (dir, rt, me)
}

/// On the network, two people whose devices are ready and hold each
/// other's key: the chat is protected, and both see the one code — each
/// computes it from the record of the other and the record of their own
/// account. A check by the QR of the other's screen stands.
#[tokio::test]
async fn both_people_see_the_same_code_and_the_way_is_hybrid() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_ad, a, anna) = protected_on(&url).await;
    let (_vd, v, vera) = protected_on(&url).await;
    assert!(a.pq_key_ensure(&vera, None).await.unwrap().is_some(), "vera's record from the relay");
    assert!(v.pq_key_ensure(&anna, None).await.unwrap().is_some(), "anna's record from the relay");

    let (at_anna, at_vera) = (a.pq_peer(&vera).await.unwrap(), v.pq_peer(&anna).await.unwrap());
    assert_eq!((at_anna.way, at_vera.way), (PqWay::Hybrid, PqWay::Hybrid));
    assert!(at_anna.code.is_some());
    assert_eq!(at_anna.code, at_vera.code, "one code for the two");
    assert_eq!(at_anna.code_mark, at_vera.code_mark);
    assert_eq!(at_anna.qr, at_vera.qr);
    let (her_key, _) = v.pq_key_of(&vera).await.unwrap().unwrap();
    assert_eq!(at_anna.key.map(|k| k.mark), Some(crate::pqaccount::key_mark_of(&her_key)), "her key as her device holds it");

    // Anna scans the QR on vera's screen: the text vera's code carries.
    let (my_key, _) = a.pq_key_of(&anna).await.unwrap().unwrap();
    let mut vera_x = [0u8; 32];
    hex::decode_to_slice(vera.as_hex(), &mut vera_x).unwrap();
    let mut anna_x = [0u8; 32];
    hex::decode_to_slice(anna.as_hex(), &mut anna_x).unwrap();
    let on_her_screen = SafetyCode::of(&vera_x, &her_key, &anna_x, &my_key).qr();
    a.pq_verify(&vera, Some(&on_her_screen), None).await.unwrap();
    assert!(a.pq_peer(&vera).await.unwrap().verified_at.is_some());
    a.shutdown().await;
    v.shutdown().await;
}

/// №5 of the review of 2026-12-12. Nothing of the person here and no word
/// of the relays yet is «not known», never «no key» (the card said «an
/// older version of Veydan» before any relay answered). The question the
/// card starts behind it ends in the word «none», told once to the page
/// (`pq.peer_key`, `key: false`), and the card says «no key» from then on;
/// the first key of the person is told the same way (`key: true`) and
/// never as a change of the key, and the card reads it.
#[tokio::test]
async fn the_card_says_not_known_until_the_relays_answer_and_hears_the_first_key() {
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (_dir, a, my_key) = ready_as(&anna, [12; 32], 1).await;
    let me = pk(&anna);
    let mut ui = a.ui_events();

    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!((view.way, view.key.clone(), view.code.clone()), (PqWay::Unknown, None, None), "nothing asked yet: not known");
    until_told(&mut ui, UI_EVENT_PQ_PEER_KEY, &serde_json::json!({ "peer": pk(&vera).as_hex(), "key": false })).await;
    assert_eq!(a.pq_peer(&pk(&vera)).await.unwrap().way, PqWay::ClassicalNoKey, "the relays said she has none");

    // The word again, an hour later: nothing new for the page.
    a.pq.none.lock().unwrap().clear();
    a.pq.asked.lock().unwrap().clear();
    a.pq.ensure(&pk(&vera), None, &me).await.unwrap();
    assert!(a.pq.none_known(&pk(&vera), None).await.unwrap(), "asked again");
    assert!(told(&mut ui, UI_EVENT_PQ_PEER_KEY).is_empty(), "only the first word is told");
    assert_eq!(a.pq_peer(&pk(&vera)).await.unwrap().way, PqWay::ClassicalNoKey, "past its hour too");

    // She updates: her first key.
    let her_key = fresh_key();
    let effects = heard(&a, &record(&vera, &content(&her_key, 1), 2_000)).await;
    let emitted: Vec<&UiEvent> = effects.iter().filter_map(|e| if let Effect::Emit(ev) = e { Some(ev) } else { None }).collect();
    assert_eq!(emitted.len(), 1, "{emitted:?}");
    assert_eq!((emitted[0].name.as_str(), &emitted[0].payload), (UI_EVENT_PQ_PEER_KEY, &serde_json::json!({ "peer": pk(&vera).as_hex(), "key": true })));
    let view = a.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!(view.way, PqWay::Hybrid);
    assert_eq!(view.code, Some(code(&anna, &my_key, &vera, &her_key).groups()), "the code is there at once");
    assert!(view.changes.is_empty(), "no line «ключ сменился»");
    a.shutdown().await;
}

/// The card of a person known here only by a chat on a private server
/// asks the home set nothing: the question would tell it whom I talk to on
/// the server (the opening of that chat asks the server). Once the person
/// has a home chat too, the card asks at home as for anybody.
#[tokio::test]
async fn the_card_of_a_peer_of_a_private_chat_only_asks_nothing_at_home() {
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (_dir, a, _key) = ready_as(&anna, [13; 32], 1).await;
    let peer = pk(&vera);
    let s1 = a
        .server_put_private(&crate::private::PrivateServerInput { relay_url: "wss://s1.example".into(), name: Some("S1".into()), ..Default::default() })
        .await
        .unwrap();
    a.chat_open(&format!("{}@{s1}", peer.as_hex())).await.unwrap();
    let asked_at_home = |a: &MessengerRuntime| a.pq.asked.lock().unwrap().contains_key(peer.as_hex());

    a.pq_peer(&peer).await.unwrap();
    // Someone known at home is asked about there, after her: once that
    // question is noted, one about her, made before it, would be too.
    let lena = pk(&Keys::generate());
    a.chat_open(lena.as_hex()).await.unwrap();
    a.pq_peer(&lena).await.unwrap();
    let asked_of = |a: &MessengerRuntime, who: &PubKey| a.pq.asked.lock().unwrap().contains_key(who.as_hex());
    for _ in 0..40 {
        if asked_of(&a, &lena) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(asked_of(&a, &lena), "someone known at home is asked about at home");
    assert!(!asked_at_home(&a), "the home set is not told whom I talk to on the server");

    // A home chat with her as well: the card asks at home.
    a.chat_open(peer.as_hex()).await.unwrap();
    for _ in 0..40 {
        if asked_at_home(&a) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    a.pq.asked.lock().unwrap().clear();
    a.pq.none.lock().unwrap().clear();
    a.pq_peer(&peer).await.unwrap();
    for _ in 0..40 {
        if asked_at_home(&a) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(asked_at_home(&a), "asked at home once she has a home chat");
    a.shutdown().await;
}

/// №5 of the review of 2026-12-12 as it was found, on a relay. Anna's chat
/// with vera is open while vera is on 5.2.x (no record: the relay answers
/// the question of the opening with «none», and a message goes under
/// NIP-44). Vera updates and her record reaches the relay: the subscription
/// of anna's session brings it, the page is told, and the card, the mark of
/// the chat and the code read the key at once — no restart.
#[tokio::test]
async fn a_person_who_updates_brings_the_mark_and_the_code_without_a_restart() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_ad, a, _anna) = protected_on(&url).await;
    let vera = Keys::generate();
    let peer = pk(&vera);
    friends(&a, &peer).await;
    let mut ui = a.ui_events();

    a.chat_open(peer.as_hex()).await.unwrap();
    until_told(&mut ui, UI_EVENT_PQ_PEER_KEY, &serde_json::json!({ "peer": peer.as_hex(), "key": false })).await;
    let sent = a.dm_send_text(peer.as_hex(), "to the old version", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"));
    assert_eq!(a.pq_peer(&peer).await.unwrap().way, PqWay::ClassicalNoKey);
    assert!(!a.pq_chat_mark(&peer).await.unwrap().shown);

    put(&url, &record(&vera, &content(&fresh_key(), 1), SystemClock.now().secs() as u64)).await;
    until_told(&mut ui, UI_EVENT_PQ_PEER_KEY, &serde_json::json!({ "peer": peer.as_hex(), "key": true })).await;
    let view = a.pq_peer(&peer).await.unwrap();
    assert_eq!(view.way, PqWay::Hybrid);
    assert!(view.code.is_some() && view.qr.is_some(), "the safety code is there");
    assert!(a.pq_chat_mark(&peer).await.unwrap().shown, "the shield of the chat");
    assert!(a.pq_key_changes(&peer).await.unwrap().is_empty(), "no line «ключ сменился»");
    a.shutdown().await;
}

/// №9 of the review of 2026-12-12. On a device of mine that is to be
/// confirmed the way says so (`unconfirmed`: what it sends goes under both
/// seals), no code is shown and none is taken. A check made on my
/// confirmed device reaches it with the list and stands quietly while the
/// keys kept are those checked; once the person's key changes after it the
/// device warns like a ready one (`verified_lost`, with when the check was
/// made), and still shows no code.
#[tokio::test]
async fn a_device_to_be_confirmed_says_so_and_warns_of_a_key_changed_after_a_check() {
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (_d1, computer, anna_key) = ready_as(&anna, [13; 32], 1).await;
    let (_d2, phone) = offline_as(&anna).await;
    key_of(&phone, &anna, &anna_key, 1).await;
    assert!(matches!(phone.pq_state().await.unwrap(), PqState::NeedsConfirm { record_gen: 1 }));
    let her_key = fresh_key();
    for rt in [&computer, &phone] {
        key_of(rt, &vera, &her_key, 1).await;
    }
    let view = phone.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!(view.way, PqWay::Unconfirmed);
    assert_eq!((view.code, view.code_mark, view.qr), (None, None, None));
    assert_eq!((view.verified_at, view.verified_lost, view.lost_check_at), (None, false, None));

    say_match(&computer, &pk(&vera)).await.unwrap();
    list_goes(&computer, &phone, &anna).await;
    let checked = pq_verified::get(phone.store(), pk(&vera).as_hex()).await.unwrap().expect("the check came with the list");
    let view = phone.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!((view.verified_at, view.verified_lost, view.lost_check_at), (None, false, None), "the keys are those checked: nothing to warn of, nothing vouched for");

    key_of(&phone, &vera, &fresh_key(), 2).await;
    let view = phone.pq_peer(&pk(&vera)).await.unwrap();
    assert_eq!(view.way, PqWay::Unconfirmed);
    assert_eq!((view.code, view.verified_at, view.verified_lost, view.lost_check_at), (None, None, true, Some(checked.at)));
    assert_eq!(word(phone.pq_verify(&pk(&vera), None, None).await.unwrap_err()), "pq_device_not_ready");
    computer.shutdown().await;
    phone.shutdown().await;
}
