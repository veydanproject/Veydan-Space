// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The protection turned on by itself (`crate::pqkeys::enable`, decision
//! D27 of internal/pq-plan.md): on a runtime started as the app starts it
//! (`MessengerConfig::with_pq_auto`), by the loop of the session, with no
//! call of a page — on local relays.

use super::quorum::{two_relays, Mute};
use super::*;
use crate::pqaccount::code;
use crate::pqkeys::enable::{
    count_question, far_of, lists_joined, may_ask, relays_named, resolves_inside, Counts, Misses,
    KEY_ACCOUNT_RELAYS, KEY_FAR_MISSES, KEY_HOME_MISSES, KEY_LISTS_MISSES, WORD_SILENT,
    WORD_UNREACHABLE,
};
use messenger_core::SecretStore;
use messenger_identity::{StoredPq, PQ_SECRET_REF};

/// A device of `y` on the home relays `urls`, started as the app starts
/// it when `auto` (the protection turns on by itself), its session not
/// yet running: the gaps of the questions short.
async fn made_ready(urls: &[&str], y: &Keys, auto: bool) -> (tempfile::TempDir, Arc<MemorySecretStore>, MessengerRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let config = MessengerConfig::new(dir.path().join("messenger"));
    let config = if auto { config.with_pq_auto() } else { config };
    let rt = MessengerRuntime::start(config, secrets.clone()).await.unwrap();
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    for url in urls {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    (dir, secrets, rt)
}

/// [`made_ready`], the session running and its relays connected.
async fn started(urls: &[&str], y: &Keys, auto: bool) -> (tempfile::TempDir, MessengerRuntime) {
    let (dir, _, rt) = made_ready(urls, y, auto).await;
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    (dir, rt)
}

fn name_of(url: &str) -> String {
    url.trim_end_matches('/').to_ascii_lowercase()
}

/// Until the page was told `pq.state` with the word `enabling`.
async fn told_enabling(ui: &mut tokio::sync::broadcast::Receiver<UiEvent>, word: &str) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(WAIT_SECS);
    loop {
        match tokio::time::timeout_at(deadline, ui.recv()).await {
            Ok(Ok(ev)) if ev.name == UI_EVENT_PQ_STATE && ev.payload["enabling"] == word => return ev.payload,
            Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(e)) => panic!("the events of the page ended: {e}"),
            Err(_) => panic!("not within {WAIT_SECS} s: the page told that the turning on waits: {word}"),
        }
    }
}

/// An account on a device started as the app starts it gets its secret
/// with nobody asking: the relays say «none», the secret is made, its
/// record published, and the page told. A runtime that was not told to (a
/// bot, a tool) stays as it was; and a second device of the account finds
/// the record and is to be confirmed, with no secret of its own.
#[tokio::test]
async fn the_protection_turns_on_by_itself_and_a_second_device_is_to_be_confirmed() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let me = pk(&y);
    let (_a_dir, _, a) = made_ready(&[&url], &y, true).await;
    let mut ui = a.ui_events();
    assert!(a.refresh_signer().await.unwrap());
    let told = told_until(&mut ui, "ready").await;
    assert!(told.iter().any(|s| s == "unpublished" || s == "ready"), "{told:?}");
    assert_eq!(a.pq_state().await.unwrap(), PqState::Ready);
    let (g, k) = my_key(&a).await;
    assert_eq!(g, 1);
    assert_eq!(records_on(&url, &me).await, vec![(1, k.clone())]);
    let status = a.pq_status().await.unwrap();
    assert_eq!((status.origin, status.enabling, status.holds_secret), (Some("created"), None, true));
    // Made once: the looks after it write nothing.
    let changes = a.identity().pq_changes();
    looked(&a, 4).await;
    assert_eq!(a.identity().pq_changes(), changes);

    // A runtime nobody told to turn it on by itself does not.
    let other = Keys::generate();
    let (_o_dir, plain) = started(&[&url], &other, false).await;
    until("its relays said that the account has no record", || async { plain.pq.answered_now(&pk(&other)) }).await;
    looked(&plain, 4).await;
    assert!(plain.identity().pq().await.unwrap().is_none());
    let status = plain.pq_status().await.unwrap();
    assert_eq!((status.state, status.enabling, status.origin), (PqState::Off, None, None));

    // A second device of the account: the record is found, nothing made.
    let (_b_dir, _, b) = made_ready(&[&url], &y, true).await;
    let mut ui = b.ui_events();
    assert!(b.refresh_signer().await.unwrap());
    told_until(&mut ui, "needs_confirm").await;
    assert_eq!(b.pq_state().await.unwrap(), PqState::NeedsConfirm { record_gen: 1 });
    looked(&b, 4).await;
    assert!(b.identity().pq().await.unwrap().is_none(), "never a second secret");
    let status = b.pq_status().await.unwrap();
    assert_eq!((status.enabling, status.origin), (None, None));
    assert_eq!(records_on(&url, &me).await, vec![(1, k)]);
    for rt in [a, plain, b] {
        rt.shutdown().await;
    }
}

/// Two devices of one account opened at the same moment after the update,
/// each turning the protection on by itself: whether one found the record
/// of the other or both made a secret, they end with one record of the
/// account, one holder and one device to be confirmed.
#[tokio::test]
async fn two_devices_that_turn_it_on_by_themselves_at_once_end_with_one_record() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let me = pk(&y);
    let ((_a_dir, _, a), (_b_dir, _, b)) = (made_ready(&[&url], &y, true).await, made_ready(&[&url], &y, true).await);
    let (on_a, on_b) = tokio::join!(a.refresh_signer(), b.refresh_signer());
    assert!(on_a.unwrap() && on_b.unwrap());
    let confirm = PqState::NeedsConfirm { record_gen: 1 };
    until("one holder and one device to be confirmed", || async {
        let (sa, sb) = (a.pq_state().await.unwrap(), b.pq_state().await.unwrap());
        (sa == PqState::Ready && sb == confirm) || (sb == PqState::Ready && sa == confirm)
    })
    .await;
    let (holder, other) = if a.pq_state().await.unwrap() == PqState::Ready { (&a, &b) } else { (&b, &a) };
    let (_, key) = my_key(holder).await;
    until("the relay holds the record of the holder", || async { records_on(&url, &me).await == vec![(1, key.clone())] }).await;
    looked(holder, 3).await;
    looked(other, 3).await;
    assert_eq!(holder.pq_state().await.unwrap(), PqState::Ready);
    assert_eq!(other.pq_state().await.unwrap(), confirm);
    assert_eq!(records_on(&url, &me).await, vec![(1, key.clone())]);
    // The other made a secret too, or found the record first: if it made
    // one, the key of the holder is the one that stands, and its own
    // secret is where it was.
    if let Some(made) = other.identity().pq().await.unwrap() {
        let own = made.secret.kem().public_key().clone();
        assert!(pq_keys::outranks(key.as_bytes(), own.as_bytes()));
        assert_eq!(other.pq_status().await.unwrap().origin, Some("created"));
    }
    a.shutdown().await;
    b.shutdown().await;
}

/// Without the whole answer of the home relays nothing is made: a home
/// relay that does not answer about the record keeps the device `off`
/// while the session has not counted it out, which the status and the
/// page are told with its name, and the question is put again later, not
/// at every look. Once it answers, the protection turns on.
#[tokio::test]
async fn by_itself_nothing_is_made_while_a_home_relay_is_silent_and_it_is_made_once_it_answers() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, _, rt) = made_ready(&[&a_url, &m_url], &y, true).await;
    // A relay is counted out only after a time this test never reaches.
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_secs(3600));
    let mut ui = rt.ui_events();
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    let told = told_enabling(&mut ui, WORD_SILENT).await;
    assert_eq!(told["state"], "off");
    assert_eq!(told["enabling_relays"], serde_json::json!([name_of(&m_url)]));
    let status = rt.pq_status().await.unwrap();
    assert_eq!((status.state, status.enabling, status.enabling_relays.clone()), (PqState::Off, Some(WORD_SILENT), vec![name_of(&m_url)]));
    assert!(rt.identity().pq().await.unwrap().is_none(), "nothing was made");
    // Put again after its gap, not at every look.
    let before = rt.pq.questions.load(SeqCst);
    looked(&rt, 3).await;
    let put = rt.pq.questions.load(SeqCst) - before;
    assert!(put <= 4, "a question at every look: {put}");
    assert!(rt.identity().pq().await.unwrap().is_none());
    assert!(records_on(&a_url, &pk(&y)).await.is_empty());

    mute.store(false, SeqCst);
    until("turned on once the relay answers", || state_is(&rt, PqState::Ready)).await;
    let status = rt.pq_status().await.unwrap();
    assert_eq!((status.origin, status.enabling, status.enabling_relays.len()), (Some("created"), None, 0));
    rt.shutdown().await;
}

/// No home relay within reach: nothing is asked and nothing made, the
/// status says so, and the protection turns on when the relay connects.
#[tokio::test]
async fn by_itself_it_waits_for_a_relay_and_turns_on_when_one_connects() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&url).await;
    door.set_open(false);
    let y = Keys::generate();
    let (_dir, _, rt) = made_ready(&[&door.url], &y, true).await;
    let mut ui = rt.ui_events();
    assert!(rt.refresh_signer().await.unwrap());
    told_enabling(&mut ui, WORD_UNREACHABLE).await;
    looked(&rt, 3).await;
    let status = rt.pq_status().await.unwrap();
    assert_eq!((status.state, status.enabling), (PqState::Off, Some(WORD_UNREACHABLE)));
    assert!(rt.identity().pq().await.unwrap().is_none());

    door.set_open(true);
    until_within(90, "turned on once the relay is reached", || state_is(&rt, PqState::Ready)).await;
    assert_eq!(records_on(&url, &pk(&y)).await.len(), 1);
    rt.shutdown().await;
}

/// What the device stores as the secret does not read: nothing is made
/// over it by itself (row 61 of §11 of the plan) — it may be the secret
/// of the account, and the way on is a confirmation or a reset, on the
/// word of the person.
#[tokio::test]
async fn by_itself_nothing_is_made_over_a_stored_secret_that_does_not_read() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let (_dir, secrets, rt) = made_ready(&[&url], &y, true).await;
    secrets.put(PQ_SECRET_REF, b"not a secret").await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    looked(&rt, 6).await;
    assert!(matches!(rt.identity().pq_stored().await.unwrap(), StoredPq::Unreadable));
    assert_eq!(secrets.get(PQ_SECRET_REF).await.unwrap().as_deref().map(|b| b.to_vec()), Some(b"not a secret".to_vec()), "what is stored was not written over");
    let status = rt.pq_status().await.unwrap();
    assert_eq!((status.state, status.unreadable, status.enabling, status.origin), (PqState::Off, true, None, None));
    assert!(records_on(&url, &pk(&y)).await.is_empty());
    rt.shutdown().await;
}

/// A home relay that never answers does not keep the account without the
/// protection for ever: the session counts it out by its rule (three
/// questions in a row over the bound, while another relay answers), and
/// the answer of the others is whole without it. Until then the page is
/// told that it is waited for; after, that nothing is.
#[tokio::test]
async fn a_home_relay_that_never_answers_is_counted_out_and_the_protection_turns_on_without_it() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, _, rt) = made_ready(&[&a_url, &m_url], &y, true).await;
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    until_within(90, "turned on without the relay that never answers", || state_is(&rt, PqState::Ready)).await;
    assert!(mute.load(SeqCst), "it never answered");
    let status = rt.pq_status().await.unwrap();
    assert_eq!((status.origin, status.enabling, status.enabling_relays.len()), (Some("created"), None, 0));
    assert_eq!(records_on(&a_url, &pk(&y)).await.len(), 1);
    rt.shutdown().await;
}

/// The status says that the turning on waits only while the loop of a
/// session is at it: not before the first session (a device whose servers
/// are not chosen yet stays there for as long as the person likes), not in
/// silent mode, and not after the session ended. The page that was told a
/// word is told when none stands any more.
#[tokio::test]
async fn nothing_is_said_to_wait_without_a_session_at_it_or_in_silent_mode() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&url).await;
    door.set_open(false);
    let y = Keys::generate();
    let (_dir, _, rt) = made_ready(&[&door.url], &y, true).await;
    // The account is here, no session runs.
    let status = rt.pq_status().await.unwrap();
    assert_eq!((status.state, status.enabling), (PqState::Off, None), "no loop, nothing waits");

    let mut ui = rt.ui_events();
    assert!(rt.refresh_signer().await.unwrap());
    told_enabling(&mut ui, WORD_UNREACHABLE).await;
    assert_eq!(rt.pq_status().await.unwrap().enabling, Some(WORD_UNREACHABLE));

    // Silent mode: nothing is asked, so nothing is waited for.
    rt.relays().set_silent(true).await.unwrap();
    rt.pq.wake();
    let told = told_enabling_null(&mut ui).await;
    assert_eq!(told["state"], "off");
    assert_eq!(rt.pq_status().await.unwrap().enabling, None);
    rt.relays().set_silent(false).await.unwrap();
    rt.pq.wake();
    told_enabling(&mut ui, WORD_UNREACHABLE).await;

    // The session ends: its loop is gone, and so is what it waited for.
    rt.stop_session().await;
    until("the loop of the session ended", || async { rt.pq_status().await.unwrap().enabling.is_none() }).await;
    assert!(rt.identity().pq().await.unwrap().is_none());
    rt.shutdown().await;
}

/// Until the page was told `pq.state` with `enabling: null`.
async fn told_enabling_null(ui: &mut tokio::sync::broadcast::Receiver<UiEvent>) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(WAIT_SECS);
    loop {
        match tokio::time::timeout_at(deadline, ui.recv()).await {
            Ok(Ok(ev)) if ev.name == UI_EVENT_PQ_STATE && ev.payload.get("enabling").is_some_and(|e| e.is_null()) => return ev.payload,
            Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(e)) => panic!("the events of the page ended: {e}"),
            Err(_) => panic!("not within {WAIT_SECS} s: the page told that the turning on waits no more"),
        }
    }
}

/// A record of the account this build does not read (another version) is
/// a record all the same — «seen», never «none»: nothing is made over it,
/// neither by itself nor on the word of the person, who is told that the
/// device is to be confirmed.
#[tokio::test]
async fn a_record_of_the_account_that_does_not_read_is_a_record_and_nothing_is_made() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let me = pk(&y);
    let newer = content(&fresh_key(), 1).replace("\"v\":1", "\"v\":2");
    let at = SystemClock.now().secs() as u64;
    put(&url, &record(&y, &newer, at)).await;

    // By itself.
    let (_dir, _, rt) = made_ready(&[&url], &y, true).await;
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    until("the relay brought the record", || async { rt.pq.own_fact(&me).await == OwnFact::Seen }).await;
    looked(&rt, 8).await;
    assert!(rt.identity().pq().await.unwrap().is_none(), "nothing was made over a record that does not read");
    let status = rt.pq_status().await.unwrap();
    assert_eq!((status.state, status.enabling), (PqState::Off, None));
    // On the word of the person.
    let refused = rt.pq_enable().await.unwrap_err();
    assert_eq!(crate::pqaccount::code_of(&refused), Some(code::NEEDS_CONFIRM), "{refused}");
    assert!(rt.identity().pq().await.unwrap().is_none());
    // And on a runtime that turns nothing on by itself.
    let (_p_dir, plain) = started(&[&url], &y, false).await;
    let refused = plain.pq_enable().await.unwrap_err();
    assert_eq!(crate::pqaccount::code_of(&refused), Some(code::NEEDS_CONFIRM), "{refused}");
    assert!(plain.identity().pq().await.unwrap().is_none());
    assert_eq!(records_on(&url, &me).await, Vec::new(), "the relay holds what it held: no record of version 1");
    rt.shutdown().await;
    plain.shutdown().await;
}

/// A device that was given other relays than the ones the account lives
/// on: its home relay holds the lists of the account (kind 10050) and no
/// record. The relays the account named are asked before «none» is
/// decided, the record is found there, and the device is to be confirmed
/// — and the list of this device was not written over the account's
/// before it was read.
#[tokio::test]
async fn the_relays_the_account_named_are_asked_before_none_is_decided() {
    let (shared, far) = (messenger_testkit::local_relay().await, messenger_testkit::local_relay().await);
    let shared_url = shared.url().await.as_str_without_trailing_slash().to_string();
    let far_url = far.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let me = pk(&y);
    // The account lives on `far`: its record is there, and its inbox list,
    // which the shared relay holds too, names it.
    let key = fresh_key();
    let at = SystemClock.now().secs() as u64 - 100;
    put(&far_url, &record(&y, &content(&key, 1), at)).await;
    let list = EventBuilder::new(Kind::InboxRelays, "")
        .tag(nostr::prelude::Tag::parse(["relay", far_url.as_str()]).unwrap())
        .tag(nostr::prelude::Tag::parse(["relay", shared_url.as_str()]).unwrap())
        .custom_created_at(nostr::types::Timestamp::from_secs(at))
        .finalize(&y)
        .unwrap();
    put(&shared_url, &list).await;

    let (_dir, _, rt) = made_ready(&[&shared_url], &y, true).await;
    let mut ui = rt.ui_events();
    assert!(rt.refresh_signer().await.unwrap());
    told_until(&mut ui, "needs_confirm").await;
    assert_eq!(rt.pq_state().await.unwrap(), PqState::NeedsConfirm { record_gen: 1 });
    looked(&rt, 4).await;
    assert!(rt.identity().pq().await.unwrap().is_none(), "never a second secret");
    assert_eq!(rt.pq_key_of(&me).await.unwrap(), Some((key, 1)));
    assert!(records_on(&shared_url, &me).await.is_empty());
    rt.shutdown().await;
}

/// What this device keeps of the lists of the account is read again when
/// it names nothing or is old — an hour, or dated ahead of the clock —
/// even when it came from a whole answer (round 3 of pq/enable, the lists
/// bound): an account that named no relay then, or named others, may
/// live elsewhere now. Here what is kept names only the home relay; the
/// lists on it now name the relay that holds the record, and the device
/// is to be confirmed instead of making a second secret.
#[tokio::test]
async fn lists_kept_that_name_nothing_or_are_old_are_read_again() {
    let now = SystemClock.now().secs();
    for (case, kept_at, names_home) in [("empty", now, false), ("old", now - 7_200, true), ("ahead", now + 7_200, true)] {
        let (shared, far) = (messenger_testkit::local_relay().await, messenger_testkit::local_relay().await);
        let shared_url = shared.url().await.as_str_without_trailing_slash().to_string();
        let far_url = far.url().await.as_str_without_trailing_slash().to_string();
        let y = Keys::generate();
        let me = pk(&y);
        let at = now as u64 - 100;
        put(&far_url, &record(&y, &content(&fresh_key(), 1), at)).await;
        // Dated after the inbox list this device writes once its lists
        // count (what is kept came from a whole answer): the relay keeps
        // the list of the account, as one another device wrote later.
        put(&shared_url, &list_of(&y, 10050, &[(far_url.as_str(), None)], now as u64 + 600)).await;
        let (_dir, _, rt) = made_ready(&[&shared_url], &y, true).await;
        let relays: Vec<String> = if names_home { vec![name_of(&shared_url)] } else { Vec::new() };
        let kept = serde_json::json!({ "me": me.as_hex(), "relays": relays, "at": kept_at, "whole": true });
        messenger_store::settings::set(rt.store(), KEY_ACCOUNT_RELAYS, &kept.to_string()).await.unwrap();
        assert!(rt.refresh_signer().await.unwrap());
        until("the device settled", || async { matches!(rt.pq_state().await.unwrap(), PqState::Ready | PqState::NeedsConfirm { .. }) }).await;
        assert_eq!(rt.pq_state().await.unwrap(), PqState::NeedsConfirm { record_gen: 1 }, "{case}: the lists were read again");
        assert!(rt.identity().pq().await.unwrap().is_none(), "{case}: never a second secret");
        rt.shutdown().await;
    }
}

/// The relays the inbox list (kind 10050) of `author` on the relay `url`
/// names, by their names; none when the relay holds no such list.
async fn inbox_list_on(url: &str, author: &PubKey) -> Vec<String> {
    let pool = pool_on(url).await;
    let found = pool
        .fetch(
            &filters::relay_lists_of(author),
            &Scope::Own,
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    pool.shutdown().await;
    relays_named(
        &found
            .into_iter()
            .filter(|j| j["kind"].as_u64() == Some(10050))
            .collect::<Vec<_>>(),
        author,
        &[],
    )
}

/// What the device in `dir` keeps of the lists of the account is an hour
/// older than it was: the store is opened while no runtime holds it.
async fn lists_aged(dir: &std::path::Path) {
    let store = messenger_store::Store::open(&MessengerConfig::new(dir.join("messenger")))
        .await
        .unwrap();
    let kept = messenger_store::settings::get(&store, KEY_ACCOUNT_RELAYS)
        .await
        .unwrap()
        .expect("the lists were kept");
    let mut kept: serde_json::Value = serde_json::from_str(&kept).unwrap();
    kept["at"] = (kept["at"].as_i64().unwrap() - 7_200).into();
    messenger_store::settings::set(&store, KEY_ACCOUNT_RELAYS, &kept.to_string())
        .await
        .unwrap();
    store.close().await;
}

/// Round 4 of pq/enable, B. The account lives on a relay that is no home
/// relay of this device, and its inbox list on the home relay says so.
/// The first session reads that list whole, and then publishes the inbox
/// list of this device, which names the home set alone and takes the
/// place of the account's on the home relay; the relay of the account is
/// silent, and the app is closed before it is given up. More than an hour
/// later the lists are due again, and what the home relay holds now is
/// the list of this device itself: read back as «the list of the
/// account» it said that the account lives at home, nothing was asked
/// beyond it, «none» was decided and a second secret made. The relay
/// read once stays asked, the record is found there, and the device is
/// to be confirmed.
#[tokio::test]
async fn the_inbox_list_of_this_device_read_back_does_not_forget_where_the_account_lives() {
    let (_shared, shared_url, _far, far_url, mute) = two_relays(Mute).await;
    let y = Keys::generate();
    let me = pk(&y);
    let key = fresh_key();
    let at = SystemClock.now().secs() as u64 - 100;
    put(&far_url, &record(&y, &content(&key, 1), at)).await;
    put(
        &shared_url,
        &list_of(&y, 10050, &[(far_url.as_str(), None)], at),
    )
    .await;
    mute.store(true, SeqCst);

    let (dir, secrets, rt) = made_ready(&[&shared_url], &y, true).await;
    // The relay of the account is not given up in the time of this test.
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "the inbox list of this device took the place of the account's",
        || async { inbox_list_on(&shared_url, &me).await == vec![name_of(&shared_url)] },
    )
    .await;
    until_within(60, "the relay of the account is waited for", || async {
        rt.pq_status().await.unwrap().enabling_relays == vec![name_of(&far_url)]
    })
    .await;
    assert!(rt.identity().pq().await.unwrap().is_none());
    rt.shutdown().await;
    drop(rt);

    lists_aged(dir.path()).await;
    mute.store(false, SeqCst);
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "the device settled", || async {
        matches!(
            rt.pq_state().await.unwrap(),
            PqState::Ready | PqState::NeedsConfirm { .. }
        )
    })
    .await;
    assert_eq!(
        rt.pq_state().await.unwrap(),
        PqState::NeedsConfirm { record_gen: 1 },
        "the relay of the account stayed asked"
    );
    assert!(
        rt.identity().pq().await.unwrap().is_none(),
        "never a second secret"
    );
    assert_eq!(rt.pq_key_of(&me).await.unwrap(), Some((key, 1)));
    rt.shutdown().await;
}

/// Round 5 of pq/enable, R5-2. The account lives on a relay that is no
/// home relay of this device: its inbox list on the home relay says so,
/// and its NIP-65 list there names six relays more. The first session
/// reads both, publishes the inbox list of this device — which takes the
/// place of the account's on the home relay — and is closed while the
/// relay of the account is silent. More than an hour later the lists are
/// due again, and the home relay gives the NIP-65 list alone (the inbox
/// list there is this device's own, and is not read). Its six relays
/// went ahead of the relay kept from the inbox list, the first six are
/// the ones asked, and «none» was decided without the relay that holds
/// the record. The names of an inbox list stay ahead: that relay is
/// asked, the record is found, and the device is to be confirmed.
#[tokio::test]
async fn the_relay_of_the_inbox_list_kept_stays_ahead_of_a_long_list_read_again() {
    let (_shared, shared_url, _far, far_url, mute) = two_relays(Mute).await;
    let y = Keys::generate();
    let me = pk(&y);
    let key = fresh_key();
    let at = SystemClock.now().secs() as u64 - 100;
    put(&far_url, &record(&y, &content(&key, 1), at)).await;
    // Six relays of the NIP-65 list, none of them within reach: an
    // address nothing listens on.
    let mut others = Vec::new();
    for _ in 0..6 {
        let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        others.push(format!("ws://{}", nobody.local_addr().unwrap()));
    }
    let others: Vec<(&str, Option<&str>)> = others.iter().map(|u| (u.as_str(), None)).collect();
    put(
        &shared_url,
        &list_of(&y, 10050, &[(far_url.as_str(), None)], at),
    )
    .await;
    put(&shared_url, &list_of(&y, 10002, &others, at)).await;
    mute.store(true, SeqCst);

    let (dir, secrets, rt) = made_ready(&[&shared_url], &y, true).await;
    // No relay is given up in the time of this test.
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "the inbox list of this device took the place of the account's",
        || async { inbox_list_on(&shared_url, &me).await == vec![name_of(&shared_url)] },
    )
    .await;
    until_within(60, "the relay of the account is waited for", || async {
        rt.pq_status()
            .await
            .unwrap()
            .enabling_relays
            .contains(&name_of(&far_url))
    })
    .await;
    assert!(rt.identity().pq().await.unwrap().is_none());
    rt.shutdown().await;
    drop(rt);

    lists_aged(dir.path()).await;
    mute.store(false, SeqCst);
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "the device settled", || async {
        matches!(
            rt.pq_state().await.unwrap(),
            PqState::Ready | PqState::NeedsConfirm { .. }
        )
    })
    .await;
    assert_eq!(
        rt.pq_state().await.unwrap(),
        PqState::NeedsConfirm { record_gen: 1 },
        "the relay of the inbox list stayed asked"
    );
    assert!(
        rt.identity().pq().await.unwrap().is_none(),
        "never a second secret"
    );
    assert_eq!(rt.pq_key_of(&me).await.unwrap(), Some((key, 1)));
    rt.shutdown().await;
}

/// Round 5 of pq/enable, R5-2: how what is read of the lists joins what
/// was kept ([`lists_joined`]). The names of an inbox list, kept or read
/// now, stand ahead of those of a NIP-65 list; within a kind what was
/// kept keeps its order and the names read now follow; no name is taken
/// away.
#[test]
fn the_names_of_an_inbox_list_stand_ahead_of_those_of_a_nip65_list_whichever_was_read_last() {
    let n = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        lists_joined(None, (n(&["f"]), n(&["r1", "r2"]))),
        (n(&["f", "r1", "r2"]), 1)
    );
    let kept = n(&["f", "r1", "r2"]);
    // The NIP-65 list alone is read again, longer than what is asked.
    let read = (vec![], n(&["r3", "r4", "r5", "r6", "r7", "r1"]));
    let (named, inbox) = lists_joined(Some((&kept, 1)), read);
    assert_eq!(
        (named.clone(), inbox),
        (n(&["f", "r1", "r2", "r3", "r4", "r5", "r6", "r7"]), 1)
    );
    assert_eq!(
        far_of(
            &named
                .iter()
                .map(|u| format!("wss://{u}.example.com"))
                .collect::<Vec<_>>(),
            &[],
            true
        )[0],
        "wss://f.example.com"
    );
    // A name an inbox list brings now follows those kept of its kind,
    // ahead of every name of a NIP-65 list; one kept from a NIP-65 list
    // that an inbox list names now stands with those of the inbox list.
    assert_eq!(
        lists_joined(Some((&kept, 1)), (n(&["g"]), vec![])),
        (n(&["f", "g", "r1", "r2"]), 2)
    );
    assert_eq!(
        lists_joined(Some((&kept, 1)), (n(&["r2"]), n(&["r1"]))),
        (n(&["f", "r2", "r1"]), 2)
    );
    // Kept before the kinds were told apart: none is known to be of an
    // inbox list, and the order kept stands.
    assert_eq!(
        lists_joined(Some((&kept, 0)), (vec![], n(&["r9"]))),
        (n(&["f", "r1", "r2", "r9"]), 0)
    );
    // The bound: the names of a NIP-65 list never crowd out one of an
    // inbox list.
    let many: Vec<String> = (0..16).map(|i| format!("r{i}")).collect();
    let (named, inbox) = lists_joined(Some((&many, 0)), (n(&["f"]), n(&["more"])));
    assert_eq!((named.len(), named[0].as_str(), inbox), (16, "f", 1));
    assert!(!named.contains(&"more".to_string()) && !named.contains(&"r15".to_string()));
}

/// Round 4 of pq/enable, B. Lists read whole once stay so (wire 2a): a
/// partial answer after them — here one home relay refuses the question
/// — adds the names it brought to them (the relay its inbox list names
/// ahead of the one kept from no inbox list), and
/// neither marks them as never read whole (the inbox list of this device
/// would be held back again in the next session) nor makes them fresh.
///
/// Nothing here goes by which of two things came first. The list of the
/// account is dated after the inbox list this device writes when its
/// session starts (what it keeps came from a whole answer, so that list
/// is not held back): the relay keeps the one of the account, whichever
/// reached it first. And the relay kept from before says nothing about
/// the record until the name the partial answer brought has joined: a
/// reading that came without it decides nothing.
#[tokio::test]
async fn a_partial_answer_after_lists_read_whole_adds_to_them_and_they_stay_whole() {
    let (_quick, quick_url, _slow, slow_url, no_lists) = two_relays(NoLists).await;
    let (_plain, _, _known, known_url, known_mute) = two_relays(Mute).await;
    let (_other, _, _far, far_url, far_mute) = two_relays(Mute).await;
    let y = Keys::generate();
    let me = pk(&y);
    let now = SystemClock.now().secs();
    // Dated after the list of this device: dated before it, the list
    // was replaced on its relay whenever the one of this device got
    // there before the first reading, the name was never read, and
    // «none» was decided on the relay kept from before alone.
    put(
        &quick_url,
        &list_of(&y, 10050, &[(far_url.as_str(), None)], now as u64 + 600),
    )
    .await;
    no_lists.store(true, SeqCst);
    known_mute.store(true, SeqCst);
    far_mute.store(true, SeqCst);

    let (_dir, _, rt) = made_ready(&[&quick_url, &slow_url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    let kept = serde_json::json!({ "me": me.as_hex(), "relays": [name_of(&known_url)], "at": now - 7_200, "whole": true });
    messenger_store::settings::set(rt.store(), KEY_ACCOUNT_RELAYS, &kept.to_string())
        .await
        .unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let kept = || async {
        let kept = messenger_store::settings::get(rt.store(), KEY_ACCOUNT_RELAYS)
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&kept).unwrap()
    };
    until_within(60, "the name the partial answer brought joined", || async {
        kept().await["relays"]
            .as_array()
            .is_some_and(|r| r.len() == 2)
    })
    .await;
    // Both are asked, and only now does the one kept from before
    // answer: the one the partial answer named is silent.
    known_mute.store(false, SeqCst);
    until_within(
        60,
        "the relay the partial answer named is waited for",
        || async { rt.pq_status().await.unwrap().enabling_relays == vec![name_of(&far_url)] },
    )
    .await;
    let kept = kept().await;
    assert_eq!(
        kept["relays"],
        serde_json::json!([name_of(&far_url), name_of(&known_url)])
    );
    assert_eq!(
        (kept["whole"].as_bool(), kept["at"].as_i64()),
        (Some(true), Some(now - 7_200)),
        "whole still, and as old as it was"
    );
    assert!(rt.identity().pq().await.unwrap().is_none());
    rt.shutdown().await;
}

/// Round 4 of pq/enable, B. An inbox list that names exactly the set this
/// device published itself is its own, or says no more than it: it is
/// not a list of the account, whatever its date, and an older one that
/// names another set is.
#[test]
fn the_inbox_list_this_device_published_is_not_a_list_of_the_account() {
    let y = Keys::generate();
    let me = pk(&y);
    let json = |e: Event| serde_json::to_value(&e).unwrap();
    let own = vec![
        "wss://home-b.example.com".to_string(),
        "wss://home-a.example.com".to_string(),
    ];
    let found = vec![
        json(list_of(&y, 10050, &[("wss://far.example.com", None)], 100)),
        json(list_of(
            &y,
            10050,
            &[
                ("wss://Home-A.example.com/", None),
                ("wss://home-b.example.com", None),
            ],
            900,
        )),
    ];
    assert_eq!(relays_named(&found, &me, &own), ["wss://far.example.com"]);
    assert_eq!(relays_named(&found[1..], &me, &own), Vec::<String>::new());
    assert_eq!(
        relays_named(&found, &me, &[]),
        ["wss://home-a.example.com", "wss://home-b.example.com"]
    );
    // One relay more or less is another set.
    assert_eq!(relays_named(&found[1..], &me, &own[..1]).len(), 2);
}

/// A session of the device in `dir` started again, as the app starts it
/// once its secrets are unlocked: no question is given up within one
/// session (the bound is an hour).
///
/// The runtime is started with the secrets locked, and they are unlocked
/// once the gaps of the questions are set: a runtime that finds its key
/// starts the session before it is handed to the test, and a first
/// question that ended before the gaps were set waited the gap of the
/// app, a minute, for the next.
async fn session_again(
    dir: &std::path::Path,
    secrets: &Arc<MemorySecretStore>,
) -> MessengerRuntime {
    let gaps = (
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    let rt = stopped_again(dir, secrets, gaps).await;
    assert!(rt.refresh_signer().await.unwrap(), "the session started");
    rt
}

/// The runtime of the device in `dir` started again with the gaps of
/// the questions `gaps` (first, at most, the bound), its secrets
/// unlocked and its session not started yet: `refresh_signer` starts it
/// ([`session_again`] says why in this order).
async fn stopped_again(
    dir: &std::path::Path,
    secrets: &Arc<MemorySecretStore>,
    gaps: (Duration, Duration, Duration),
) -> MessengerRuntime {
    let config = MessengerConfig::new(dir.join("messenger")).with_pq_auto();
    secrets.set_unlocked(false);
    let rt = MessengerRuntime::start(config, secrets.clone())
        .await
        .unwrap();
    rt.pq.set_gaps(gaps.0, gaps.1, gaps.2);
    secrets.set_unlocked(true);
    rt
}

/// What the store `store` keeps under `key` ([`KEY_LISTS_MISSES`],
/// [`KEY_FAR_MISSES`], [`KEY_HOME_MISSES`]), relay by relay: how many
/// questions the relay left without an answer one after another, when
/// the first was put and when the last that counted.
async fn counts_kept(
    store: &messenger_store::Store,
    key: &str,
) -> HashMap<String, (u64, i64, i64)> {
    let kept = messenger_store::settings::get(store, key).await.unwrap();
    let kept = kept
        .and_then(|k| serde_json::from_str::<serde_json::Value>(&k).ok())
        .unwrap_or_default();
    (kept["relays"].as_object().into_iter().flatten())
        .map(|(url, m)| {
            let (since, last) = (m["since"].as_i64().unwrap(), m["last"].as_i64().unwrap());
            (url.clone(), (m["count"].as_u64().unwrap(), since, last))
        })
        .collect()
}

/// The most questions the store of `rt` counts of one relay under
/// `key`; 0 when it keeps none.
async fn counted(rt: &MessengerRuntime, key: &str) -> u64 {
    let kept = counts_kept(rt.store(), key).await;
    kept.values().map(|m| m.0).max().unwrap_or(0)
}

/// How many it counts of the relay `url`.
async fn counted_of(rt: &MessengerRuntime, key: &str, url: &str) -> u64 {
    let kept = counts_kept(rt.store(), key).await;
    kept.get(&name_of(url)).map_or(0, |m| m.0)
}

/// Whether the store of `rt` counts three questions at least of some
/// relay under `key`, the first of them put at `from` or after, and not
/// after now: counted from nothing in this session.
async fn counted_anew(rt: &MessengerRuntime, key: &str, from: i64) -> bool {
    let kept = counts_kept(rt.store(), key).await;
    let now = now_ms();
    kept.values()
        .any(|m| m.0 >= 3 && (from..=now).contains(&m.1))
}

/// Now, as the counts are dated: milliseconds of the clock of the
/// machine.
fn now_ms() -> i64 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    since.as_millis() as i64
}

/// The questions counted under `key` in the store of the device in
/// `dir`, as if they were put at another time: the first of each relay
/// moved by `since_by` milliseconds, the last that counted by `last_by`.
/// The store is opened while no runtime holds it. What it keeps after.
async fn counts_moved(
    dir: &std::path::Path,
    key: &str,
    since_by: i64,
    last_by: i64,
) -> HashMap<String, (u64, i64, i64)> {
    let store = messenger_store::Store::open(&MessengerConfig::new(dir.join("messenger")))
        .await
        .unwrap();
    let kept = messenger_store::settings::get(&store, key)
        .await
        .unwrap()
        .expect("questions were counted");
    let mut kept: serde_json::Value = serde_json::from_str(&kept).unwrap();
    for m in kept["relays"].as_object_mut().unwrap().values_mut() {
        m["since"] = (m["since"].as_i64().unwrap() + since_by).into();
        m["last"] = (m["last"].as_i64().unwrap() + last_by).into();
    }
    messenger_store::settings::set(&store, key, &kept.to_string())
        .await
        .unwrap();
    let kept = counts_kept(&store, key).await;
    store.close().await;
    kept
}

/// The first of the questions counted under `key` in the store of the
/// device in `dir` was put two hours before it was.
async fn count_aged(dir: &std::path::Path, key: &str) {
    counts_moved(dir, key, -7_200_000, 0).await;
}

/// Round 4 of pq/enable, B2. The home relay answers about the record and
/// never about the lists, and no session lasts long enough to give the
/// lists up (here: the bound is an hour, and each session is closed
/// after a question or two). The questions left without an answer are
/// counted in the store, from one session to the next, so short sessions
/// reach the bound as one long session does: the third finds three
/// questions over more than the bound, goes on without the lists,
/// publishes the inbox list of this device and turns the protection on.
/// A count that began anew with every session never got there.
#[tokio::test]
async fn short_sessions_give_the_lists_up_as_one_long_session_does() {
    let (_plain, _, _relay, url, no_lists) = two_relays(NoLists).await;
    no_lists.store(true, SeqCst);
    let y = Keys::generate();
    let me = pk(&y);
    let (dir, secrets, rt) = made_ready(&[&url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    assert!(rt.refresh_signer().await.unwrap());
    until_within(60, "a question about the lists was counted", || async {
        counted(&rt, KEY_LISTS_MISSES).await >= 1
    })
    .await;
    let first = counted(&rt, KEY_LISTS_MISSES).await;
    assert!(rt.pq.list_held() && rt.identity().pq().await.unwrap().is_none());
    rt.shutdown().await;
    drop(rt);

    let rt = session_again(dir.path(), &secrets).await;
    // On from the count of the first session, to three in all at least.
    until_within(60, "the next session counts on", || async {
        counted(&rt, KEY_LISTS_MISSES).await > first.max(2)
    })
    .await;
    assert!(
        rt.pq.list_held() && rt.identity().pq().await.unwrap().is_none(),
        "the bound is not reached yet"
    );
    rt.shutdown().await;
    drop(rt);

    // The first question was put more than the bound ago.
    count_aged(dir.path(), KEY_LISTS_MISSES).await;
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "turned on without the lists", || {
        state_is(&rt, PqState::Ready)
    })
    .await;
    assert_eq!(rt.pq_status().await.unwrap().origin, Some("created"));
    no_lists.store(false, SeqCst);
    until_within(
        60,
        "the inbox list of this device is on its relay",
        || async { inbox_lists_on(&url, &me).await == 1 },
    )
    .await;
    until_within(
        60,
        "nothing is asked any more, and no count is kept",
        || async { counted(&rt, KEY_LISTS_MISSES).await == 0 },
    )
    .await;
    rt.shutdown().await;
}

/// Row 14 of the review of 2026-12-12. The store of the secrets closes
/// its lock in the middle of a session (a phone that goes to the
/// background): a store that cannot be read says nothing, so nothing of
/// the turning on changes — the questions counted across the sessions are
/// kept and the inbox list stays held back. Before, the failure read as
/// «a secret is stored»: the list went out and the counts were forgotten.
/// Open again, the count goes on from where it was.
#[tokio::test]
async fn a_store_whose_lock_closed_changes_nothing_of_the_turning_on() {
    let (_plain, _, _relay, url, no_lists) = two_relays(NoLists).await;
    no_lists.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, secrets, rt) = made_ready(&[&url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    assert!(rt.refresh_signer().await.unwrap());
    until_within(60, "a question about the lists was counted", || async {
        counted(&rt, KEY_LISTS_MISSES).await >= 1
    })
    .await;
    assert!(rt.pq.list_held() && rt.identity().pq().await.unwrap().is_none());
    let before = counted(&rt, KEY_LISTS_MISSES).await;

    secrets.set_unlocked(false);
    looked(&rt, 3).await;
    assert!(rt.pq.list_held(), "the inbox list is still held back");
    assert!(
        counted(&rt, KEY_LISTS_MISSES).await >= before,
        "the questions counted are kept"
    );

    secrets.set_unlocked(true);
    until_within(60, "the count goes on from where it was", || async {
        counted(&rt, KEY_LISTS_MISSES).await > before
    })
    .await;
    assert!(rt.pq.list_held() && rt.identity().pq().await.unwrap().is_none());
    rt.shutdown().await;
}

/// The follow-up of round 4 of pq/enable. One home relay answers about
/// the record of the account and the other never does, and no session
/// lasts long enough to count it out (here: the bound is an hour, and
/// each session is closed after a question or two). The questions it
/// left without an answer are counted in the store, from one session to
/// the next, so short sessions reach the decision as one long session
/// does: the third finds three questions over more than the bound, and
/// turns the protection on without the relay that never answered. A
/// count that began anew with every session never got there. Once the
/// device is no longer `off`, no count is kept.
#[tokio::test]
async fn short_sessions_with_a_dead_home_relay_reach_the_decision_as_one_long_session_does() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let me = pk(&y);
    let (dir, secrets, rt) = made_ready(&[&a_url, &m_url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "a question the relay did not answer was counted",
        || async { counted(&rt, KEY_HOME_MISSES).await >= 1 },
    )
    .await;
    let first = counted(&rt, KEY_HOME_MISSES).await;
    until_within(60, "the page is told which relay is waited for", || async {
        let status = rt.pq_status().await.unwrap();
        (status.state, status.enabling, status.enabling_relays)
            == (PqState::Off, Some(WORD_SILENT), vec![name_of(&m_url)])
    })
    .await;
    assert!(rt.identity().pq().await.unwrap().is_none());
    rt.shutdown().await;
    drop(rt);

    let rt = session_again(dir.path(), &secrets).await;
    // On from the count of the first session, to three in all at least.
    until_within(60, "the next session counts on", || async {
        counted(&rt, KEY_HOME_MISSES).await > first.max(2)
            && counted(&rt, KEY_LISTS_MISSES).await >= 3
    })
    .await;
    assert!(
        rt.identity().pq().await.unwrap().is_none(),
        "the bound is not reached yet"
    );
    rt.shutdown().await;
    drop(rt);

    // The first question was put more than the bound ago. A relay that
    // is dead answers about nothing: the questions about the lists of
    // the account were counted beside these, by the same questions.
    count_aged(dir.path(), KEY_LISTS_MISSES).await;
    count_aged(dir.path(), KEY_HOME_MISSES).await;
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "turned on without the relay that never answers", || {
        state_is(&rt, PqState::Ready)
    })
    .await;
    assert!(mute.load(SeqCst), "it never answered");
    assert_eq!(rt.pq_status().await.unwrap().origin, Some("created"));
    assert_eq!(records_on(&a_url, &me).await.len(), 1);
    until_within(
        60,
        "nothing is asked any more, and no count is kept",
        || async { counted(&rt, KEY_HOME_MISSES).await == 0 },
    )
    .await;
    rt.shutdown().await;
}

/// The follow-up of round 4 of pq/enable. The home relay that left
/// questions without an answer answers: the questions counted are
/// forgotten at that answer, while the device is still `off` (it waits
/// for a relay the list of the account names, which is silent), and not
/// only once the protection is on.
#[tokio::test]
async fn an_answer_of_the_home_relay_forgets_the_questions_it_left_without_one() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    let (_other, _, _far, far_url, far_mute) = two_relays(Mute).await;
    let y = Keys::generate();
    let at = SystemClock.now().secs() as u64 - 100;
    put(&a_url, &list_of(&y, 10050, &[(far_url.as_str(), None)], at)).await;
    mute.store(true, SeqCst);
    far_mute.store(true, SeqCst);
    let (dir, secrets, rt) = made_ready(&[&a_url, &m_url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "questions the relay did not answer were counted",
        || async { counted(&rt, KEY_HOME_MISSES).await >= 2 },
    )
    .await;
    rt.shutdown().await;
    drop(rt);

    // The home relay answers now; the relay the list names does not.
    mute.store(false, SeqCst);
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "the relay the list names is waited for", || async {
        rt.pq_status().await.unwrap().enabling_relays == vec![name_of(&far_url)]
    })
    .await;
    assert!(rt.identity().pq().await.unwrap().is_none(), "still off");
    assert_eq!(
        counted(&rt, KEY_HOME_MISSES).await,
        0,
        "the answer forgot the questions the home relay left without one"
    );
    rt.shutdown().await;
}

/// The second follow-up of round 4 of pq/enable. The device holds a
/// secret whose record was never published (the session ended between
/// the making of the secret and the publication), one home relay
/// answers and the other never does, and no session lasts long enough
/// to count it out (the bound is an hour; each session is closed after
/// a question or two). The record is signed only on the whole answer of
/// the home set, so by the count of a session alone the device stayed
/// `unpublished` for good. The questions are counted in the store,
/// from one session to the next, as for a device that is `off`: the
/// third session finds three questions over more than the bound,
/// counts the relay out and publishes the record on the answer of the
/// other, as one session that lasted would. Published, no count is
/// kept.
#[tokio::test]
async fn short_sessions_with_a_dead_home_relay_publish_a_record_that_waits_as_one_long_session_does(
) {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let me = pk(&y);
    let (dir, secrets, rt) = made_ready(&[&a_url, &m_url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    // The secret is here, and no record of it anywhere.
    rt.identity().pq_create().await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "a question the relay did not answer was counted",
        || async { counted(&rt, KEY_HOME_MISSES).await >= 1 },
    )
    .await;
    let first = counted(&rt, KEY_HOME_MISSES).await;
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Unpublished);
    rt.shutdown().await;
    drop(rt);

    let rt = session_again(dir.path(), &secrets).await;
    // On from the count of the first session, to three in all at least:
    // a device that is not `off` keeps the count while its record waits.
    until_within(60, "the next session counts on", || async {
        counted(&rt, KEY_HOME_MISSES).await > first.max(2)
    })
    .await;
    assert_eq!(
        rt.pq_state().await.unwrap(),
        PqState::Unpublished,
        "the bound is not reached yet"
    );
    assert!(records_on(&a_url, &me).await.is_empty());
    rt.shutdown().await;
    drop(rt);

    // The first question was put more than the bound ago.
    count_aged(dir.path(), KEY_HOME_MISSES).await;
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "published without the relay that never answers", || {
        state_is(&rt, PqState::Ready)
    })
    .await;
    assert!(mute.load(SeqCst), "it never answered");
    assert_eq!(records_on(&a_url, &me).await.len(), 1);
    until_within(60, "published: no count is kept", || async {
        counted(&rt, KEY_HOME_MISSES).await == 0
    })
    .await;
    rt.shutdown().await;
}

/// Round 4 of pq/enable, B2. An answer forgets the questions counted
/// before it, and the relays the lists name are counted as the lists
/// are. Two sessions count questions about the lists the home relay
/// refuses; then it answers, and the count is forgotten while the device
/// still waits — for the relay the list names, which is silent. Its
/// questions are counted across two sessions as well, and the next one,
/// with the first of them put more than the bound ago, goes on without
/// that relay.
#[tokio::test]
async fn an_answer_forgets_the_questions_counted_and_the_relays_of_the_lists_are_counted_across_sessions(
) {
    let (_plain, _, _home, home_url, no_lists) = two_relays(NoLists).await;
    let (_other, _, _far, far_url, mute) = two_relays(Mute).await;
    let y = Keys::generate();
    let at = SystemClock.now().secs() as u64 - 100;
    put(
        &home_url,
        &list_of(&y, 10050, &[(far_url.as_str(), None)], at),
    )
    .await;
    no_lists.store(true, SeqCst);
    mute.store(true, SeqCst);

    let (dir, secrets, rt) = made_ready(&[&home_url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    assert!(rt.refresh_signer().await.unwrap());
    until_within(60, "questions about the lists were counted", || async {
        counted(&rt, KEY_LISTS_MISSES).await >= 2
    })
    .await;
    rt.shutdown().await;
    drop(rt);

    // The home relay answers about the lists now.
    no_lists.store(false, SeqCst);
    let rt = session_again(dir.path(), &secrets).await;
    until_within(
        60,
        "a question to the relay the list names was counted",
        || async { counted(&rt, KEY_FAR_MISSES).await >= 1 },
    )
    .await;
    assert_eq!(
        counted(&rt, KEY_LISTS_MISSES).await,
        0,
        "the answer forgot the questions about the lists"
    );
    until_within(60, "the relay the list names is waited for", || async {
        rt.pq_status().await.unwrap().enabling_relays == vec![name_of(&far_url)]
    })
    .await;
    assert!(rt.identity().pq().await.unwrap().is_none());
    let first = counted(&rt, KEY_FAR_MISSES).await;
    rt.shutdown().await;
    drop(rt);

    let rt = session_again(dir.path(), &secrets).await;
    // On from the count of the session before, to three in all at least.
    until_within(60, "the next session counts on", || async {
        counted(&rt, KEY_FAR_MISSES).await > first.max(2)
    })
    .await;
    assert!(
        rt.identity().pq().await.unwrap().is_none(),
        "the bound is not reached yet"
    );
    rt.shutdown().await;
    drop(rt);

    count_aged(dir.path(), KEY_FAR_MISSES).await;
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "turned on without the relay that never answers", || {
        state_is(&rt, PqState::Ready)
    })
    .await;
    assert!(mute.load(SeqCst), "it never answered");
    until_within(60, "no count is kept", || async {
        counted(&rt, KEY_FAR_MISSES).await == 0
    })
    .await;
    rt.shutdown().await;
}

/// Round 5 of pq/enable, R5-1: the rule the questions kept in the store
/// are counted by ([`count_question`]), relay by relay, as a session
/// counts its own.
#[test]
fn the_questions_kept_are_counted_relay_by_relay_as_a_session_counts_them() {
    let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let (min, day) = (60_000i64, 24 * 3_600_000i64);
    let (first, bound) = (min, 2 * min);
    let t = 1_800_000_000_000i64;

    // A different relay without an answer at each question, the other
    // not asked (still at its first try: in neither list): each is
    // counted out by the three questions it left itself, and by no
    // question of the other.
    let mut counts = Counts::new();
    let mut met = Vec::new();
    for (i, silent) in ["a", "b", "a", "b", "a", "b"].into_iter().enumerate() {
        let at = t + i as i64 * min;
        met.push(count_question(
            &mut counts,
            &[],
            &names(&[silent]),
            at,
            first,
            bound,
        ));
    }
    assert_eq!(
        met,
        [vec![], vec![], vec![], vec![], names(&["a"]), names(&["b"])]
    );

    // An answer counts the relay from nothing again, and that relay
    // alone; one that was not asked keeps its count and is not among
    // those met.
    let mut counts = Counts::new();
    count_question(&mut counts, &[], &names(&["a", "b", "c"]), t, first, bound);
    count_question(
        &mut counts,
        &[],
        &names(&["a", "b", "c"]),
        t + min,
        first,
        bound,
    );
    let met = count_question(
        &mut counts,
        &names(&["a"]),
        &names(&["b"]),
        t + 2 * min,
        first,
        bound,
    );
    assert_eq!(met, names(&["b"]));
    assert!(!counts.contains_key("a"));
    assert_eq!(
        counts["c"],
        Misses {
            count: 2,
            since: t,
            last: t + min
        }
    );

    // Questions closer to one another than the gap of the first retry
    // are one question.
    let mut counts = Counts::new();
    for at in [t, t + 1_000, t + 2_000, t + 3 * min] {
        assert!(count_question(&mut counts, &[], &names(&["a"]), at, first, bound).is_empty());
    }
    assert_eq!(
        counts["a"],
        Misses {
            count: 2,
            since: t,
            last: t + 3 * min
        }
    );

    // Three questions over less than the bound: not yet.
    let mut counts = Counts::new();
    for at in [t, t + 1_000, t + 2_000] {
        assert!(count_question(&mut counts, &[], &names(&["a"]), at, 1_000, bound).is_empty());
    }
    assert_eq!(
        count_question(&mut counts, &[], &names(&["a"]), t + bound, 1_000, bound),
        names(&["a"])
    );

    // A count whose last question is older than a day is no count; one
    // of a day ago still is.
    let old = |last: i64| {
        Counts::from([(
            "a".to_string(),
            Misses {
                count: 5,
                since: t - 3 * day,
                last,
            },
        )])
    };
    let mut counts = old(t - day - 1);
    assert!(count_question(&mut counts, &[], &names(&["a"]), t, first, bound).is_empty());
    assert_eq!(
        counts["a"],
        Misses {
            count: 1,
            since: t,
            last: t
        }
    );
    let mut counts = old(t - day);
    assert_eq!(
        count_question(&mut counts, &[], &names(&["a"]), t, first, bound),
        names(&["a"])
    );

    // A count dated ahead of the clock is no count either, whether its
    // relay is asked now or not.
    let ahead = |since: i64, last: i64| {
        Counts::from([(
            "a".to_string(),
            Misses {
                count: 5,
                since,
                last,
            },
        )])
    };
    for mut counts in [
        ahead(t - day, t + 1),
        ahead(t + 1, t + 2),
        ahead(t - 1, t - 2),
    ] {
        assert!(count_question(&mut counts, &[], &names(&["a"]), t, first, bound).is_empty());
        assert_eq!(
            counts["a"],
            Misses {
                count: 1,
                since: t,
                last: t
            }
        );
    }
    let mut counts = ahead(t - day, t + 1);
    count_question(&mut counts, &[], &[], t, first, bound);
    assert!(counts.is_empty());
}

/// Round 5 of pq/enable, R5-1. A count kept of a home relay says what
/// that relay did when it was asked, and at the first question of a
/// session a relay that is slow to connect was not asked at all: it is
/// still at its first try. The device counted, in the sessions before,
/// three questions the relay left without an answer over more than the
/// bound — about the record of the account and about its lists. In this
/// session the relay has not connected yet when the first question is
/// put: it is neither counted nor counted out, the lists are not given
/// up, the page is told that it is waited for and nothing is made. Only
/// when its try ended without a connection is it a relay that did not
/// answer, and by the count kept the device goes on without it. Counted
/// out at the first question, the device made a second secret beside the
/// record that relay holds.
#[tokio::test]
async fn a_home_relay_still_at_its_first_try_is_not_counted_out_by_a_count_kept() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let door = crate::testing::Door::to(&m_url).await;
    let y = Keys::generate();
    let me = pk(&y);
    let (dir, secrets, rt) = made_ready(&[&a_url, &door.url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "three questions the relay did not answer were counted",
        || async {
            counted_of(&rt, KEY_HOME_MISSES, &door.url).await >= 3
                && counted_of(&rt, KEY_LISTS_MISSES, &door.url).await >= 3
        },
    )
    .await;
    assert!(
        rt.identity().pq().await.unwrap().is_none(),
        "the bound is not reached yet"
    );
    rt.shutdown().await;
    drop(rt);

    // The first of them was put more than the bound ago; and the relay
    // is slow to connect now: a connection waits at the door for longer
    // than a try lasts.
    let kept = counts_moved(dir.path(), KEY_HOME_MISSES, -7_200_000, 0).await;
    let lists = counts_moved(dir.path(), KEY_LISTS_MISSES, -7_200_000, 0).await;
    door.set_hold(Duration::from_secs(3600));
    let rt = session_again(dir.path(), &secrets).await;
    until_within(
        60,
        "the relay still at its first try is waited for",
        || async {
            let status = rt.pq_status().await.unwrap();
            (status.state, status.enabling, status.enabling_relays)
                == (PqState::Off, Some(WORD_SILENT), vec![name_of(&door.url)])
        },
    )
    .await;
    assert!(
        rt.identity().pq().await.unwrap().is_none(),
        "no secret is made at the first question"
    );
    assert!(records_on(&a_url, &me).await.is_empty());
    assert!(
        rt.pq.list_held(),
        "the lists are not given up while a relay was not asked"
    );
    assert_eq!(
        counts_kept(rt.store(), KEY_HOME_MISSES).await,
        kept,
        "a relay that was not asked is not counted"
    );
    assert_eq!(counts_kept(rt.store(), KEY_LISTS_MISSES).await, lists);

    // Its try ended without a connection: it did not answer now, and by
    // the count kept the device goes on without it.
    until_within(90, "turned on without the relay once its try ended", || {
        state_is(&rt, PqState::Ready)
    })
    .await;
    assert_eq!(rt.pq_status().await.unwrap().origin, Some("created"));
    assert_eq!(records_on(&a_url, &me).await.len(), 1);
    rt.shutdown().await;
}

/// Round 5 of pq/enable, R5-1. The same for a record that waits to be
/// published (`unpublished`): by a count kept, a home relay still at its
/// first try is not counted out, and the record is not signed on the
/// answer of the others — that relay may hold a newer record of the
/// account.
#[tokio::test]
async fn a_home_relay_still_at_its_first_try_does_not_let_a_record_be_published_by_a_count_kept() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let door = crate::testing::Door::to(&m_url).await;
    let y = Keys::generate();
    let me = pk(&y);
    let (dir, secrets, rt) = made_ready(&[&a_url, &door.url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    // The secret is here, and no record of it anywhere.
    rt.identity().pq_create().await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "three questions the relay did not answer were counted",
        || async { counted_of(&rt, KEY_HOME_MISSES, &door.url).await >= 3 },
    )
    .await;
    assert_eq!(
        rt.pq_state().await.unwrap(),
        PqState::Unpublished,
        "the bound is not reached yet"
    );
    rt.shutdown().await;
    drop(rt);

    let kept = counts_moved(dir.path(), KEY_HOME_MISSES, -7_200_000, 0).await;
    door.set_hold(Duration::from_secs(3600));
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "the home relays were asked", || async {
        rt.pq.questions.load(SeqCst) >= 1
    })
    .await;
    looked(&rt, 3).await;
    assert_eq!(
        rt.pq_state().await.unwrap(),
        PqState::Unpublished,
        "no record is signed while a relay was not asked"
    );
    assert!(records_on(&a_url, &me).await.is_empty());
    assert_eq!(
        counts_kept(rt.store(), KEY_HOME_MISSES).await,
        kept,
        "a relay that was not asked is not counted"
    );
    rt.shutdown().await;
}

/// Round 5 of pq/enable, R5-1. A home relay is counted out by the
/// questions it left without an answer itself, never by those another
/// relay left. One home relay is silent in the first session, another
/// in the second (the first answers there, and its count is forgotten),
/// and the first again in the third, long after: it is counted from
/// nothing, and nothing is made. One number for the whole set had three
/// questions over more than the bound by then, and counted out whichever
/// relay was silent at the first question of that session.
#[tokio::test]
async fn a_home_relay_is_counted_out_by_its_own_questions_and_not_by_those_another_left() {
    let (_a, a_url, _m1, one_url, one_mute) = two_relays(Mute).await;
    let (_b, _, _m2, two_url, two_mute) = two_relays(Mute).await;
    let y = Keys::generate();
    one_mute.store(true, SeqCst);
    let (dir, secrets, rt) = made_ready(&[&a_url, &one_url, &two_url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "questions the first relay did not answer were counted",
        || async { counted_of(&rt, KEY_HOME_MISSES, &one_url).await >= 2 },
    )
    .await;
    assert_eq!(counted_of(&rt, KEY_HOME_MISSES, &two_url).await, 0);
    rt.shutdown().await;
    drop(rt);

    // The other one is silent now, and the first answers.
    one_mute.store(false, SeqCst);
    two_mute.store(true, SeqCst);
    let rt = session_again(dir.path(), &secrets).await;
    until_within(
        60,
        "questions the second relay did not answer were counted",
        || async { counted_of(&rt, KEY_HOME_MISSES, &two_url).await >= 2 },
    )
    .await;
    assert_eq!(
        counted_of(&rt, KEY_HOME_MISSES, &one_url).await,
        0,
        "its answer forgot the questions it left"
    );
    assert!(rt.identity().pq().await.unwrap().is_none());
    rt.shutdown().await;
    drop(rt);

    // All of it more than the bound ago; the first is silent again.
    count_aged(dir.path(), KEY_HOME_MISSES).await;
    one_mute.store(true, SeqCst);
    two_mute.store(false, SeqCst);
    let from = now_ms();
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "the first relay is counted from nothing", || {
        counted_anew(&rt, KEY_HOME_MISSES, from)
    })
    .await;
    assert_eq!(
        counted_of(&rt, KEY_HOME_MISSES, &two_url).await,
        0,
        "its answer forgot the questions it left"
    );
    assert!(counted_of(&rt, KEY_HOME_MISSES, &one_url).await >= 3);
    let status = rt.pq_status().await.unwrap();
    assert_eq!(
        (status.state, status.enabling, status.enabling_relays),
        (PqState::Off, Some(WORD_SILENT), vec![name_of(&one_url)])
    );
    assert!(
        rt.identity().pq().await.unwrap().is_none(),
        "three questions of its own over the bound are not there yet"
    );
    rt.shutdown().await;
}

/// Round 6 of pq/enable, R6-1. A home relay drops what it is sent: a
/// connection to it is neither made nor refused, and its first try ends
/// only when the transport gives it up. The app is opened for less than
/// the gap of a question without an answer (here the gap is an hour, and
/// no session of the test lasts to a second question by it). The one
/// question of such a session found the relay at its first try — not
/// asked, not counted — and the next was a gap away: in no session was
/// the relay ever counted, and the device never turned the protection
/// on (`unpublished`: never published its record). A question that only
/// waited for a first try is put again once the try has ended: the
/// relay is counted then, once a session, and the third session — each
/// more than the gap after the one before — goes on without it: the
/// secret is made and its record published, or the record that waited
/// is published.
async fn a_home_relay_that_drops_what_it_is_sent_is_counted_in_sessions_shorter_than_the_gap(
    unpublished: bool,
) {
    let (_a, a_url, _m, m_url, _) = two_relays(Mute).await;
    let door = crate::testing::Door::to(&m_url).await;
    // A connection waits at the door for longer than a try lasts.
    door.set_hold(Duration::from_secs(3600));
    let y = Keys::generate();
    let me = pk(&y);
    let hour = Duration::from_secs(3600);
    let (dir, secrets, rt) = made_ready(&[&a_url, &door.url], &y, true).await;
    rt.pq.set_gaps(hour, hour, hour);
    if unpublished {
        // The secret is here, and no record of it anywhere.
        rt.identity().pq_create().await.unwrap();
    }
    assert!(rt.refresh_signer().await.unwrap());
    let mut rt = rt;
    for session in 1..=2u64 {
        until_within(
            90,
            "the relay was counted once its first try had ended",
            || async {
                counted_of(&rt, KEY_HOME_MISSES, &door.url).await >= session
                    && (unpublished
                        || counted_of(&rt, KEY_LISTS_MISSES, &door.url).await >= session)
            },
        )
        .await;
        match unpublished {
            true => assert_eq!(rt.pq_state().await.unwrap(), PqState::Unpublished),
            false => assert!(rt.identity().pq().await.unwrap().is_none()),
        }
        rt.shutdown().await;
        drop(rt);
        // The next session is more than the gap after this one (and the
        // third more than the bound after the first).
        counts_moved(dir.path(), KEY_HOME_MISSES, -7_200_000, -7_200_000).await;
        if !unpublished {
            counts_moved(dir.path(), KEY_LISTS_MISSES, -7_200_000, -7_200_000).await;
        }
        rt = stopped_again(dir.path(), &secrets, (hour, hour, hour)).await;
        assert!(rt.refresh_signer().await.unwrap());
    }
    match unpublished {
        true => {
            until_within(90, "the third session publishes without the relay", || {
                state_is(&rt, PqState::Ready)
            })
            .await;
            assert_eq!(records_on(&a_url, &me).await.len(), 1);
        }
        // The secret is made, and its record goes in the same session:
        // the relay is counted out of it, and the question of the
        // publication does not wait the gap that a question the loop put
        // before the secret was there (`ask_own`) left without an answer
        // — here an hour, in the app a minute, and a short session ends
        // before either.
        false => {
            until_within(
                90,
                "the third session turns on without the relay and publishes the record",
                || state_is(&rt, PqState::Ready),
            )
            .await;
            assert_eq!(rt.pq_status().await.unwrap().origin, Some("created"));
            assert_eq!(records_on(&a_url, &me).await.len(), 1);
        }
    }
    rt.shutdown().await;
}

#[tokio::test]
async fn short_sessions_count_a_home_relay_that_drops_what_it_is_sent_and_turn_on_without_it() {
    a_home_relay_that_drops_what_it_is_sent_is_counted_in_sessions_shorter_than_the_gap(false)
        .await;
}

#[tokio::test]
async fn short_sessions_count_a_home_relay_that_drops_what_it_is_sent_and_publish_without_it() {
    a_home_relay_that_drops_what_it_is_sent_is_counted_in_sessions_shorter_than_the_gap(true).await;
}

/// Round 6 of pq/enable, R6-4. The secret of this device is made and
/// its record has never been published: it waits for the whole answer
/// of the home set, and one home relay does not answer. The page is
/// told what the publication waits for as it is told of the turning on
/// of a device that is `off` — the same word, the relay by its name, in
/// `pq.state` and in the status — and that nothing is waited for once
/// the record is published. It was told nothing: `unpublished`, and no
/// word of why.
#[tokio::test]
async fn what_a_record_that_waits_to_be_published_waits_for_is_told_as_the_turning_on_tells_it() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (_dir, _, rt) = made_ready(&[&a_url, &m_url], &y, true).await;
    // The relay is not counted out in the time of this test.
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    // The secret is here, and no record of it anywhere.
    rt.identity().pq_create().await.unwrap();
    let mut ui = rt.ui_events();
    assert!(rt.refresh_signer().await.unwrap());
    let told = told_enabling(&mut ui, WORD_SILENT).await;
    assert_eq!(told["state"], "unpublished");
    assert_eq!(
        told["enabling_relays"],
        serde_json::json!([name_of(&m_url)])
    );
    let status = rt.pq_status().await.unwrap();
    assert_eq!(
        (status.state, status.enabling, status.enabling_relays),
        (
            PqState::Unpublished,
            Some(WORD_SILENT),
            vec![name_of(&m_url)]
        )
    );

    // The relay answers: the record is published, and nothing waits.
    mute.store(false, SeqCst);
    until_within(60, "the record is published", || {
        state_is(&rt, PqState::Ready)
    })
    .await;
    let status = rt.pq_status().await.unwrap();
    assert_eq!(
        (status.enabling, status.enabling_relays),
        (None, Vec::new())
    );
    rt.shutdown().await;
}

/// Round 6 of pq/enable, R6-4. The same with no home relay within
/// reach: `relays_unreachable`, as for a device that is `off`.
#[tokio::test]
async fn a_record_that_waits_to_be_published_says_that_no_home_relay_is_within_reach() {
    // An address nothing listens on.
    let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}", nobody.local_addr().unwrap());
    drop(nobody);
    let y = Keys::generate();
    let (_dir, _, rt) = made_ready(&[&url], &y, true).await;
    rt.identity().pq_create().await.unwrap();
    let mut ui = rt.ui_events();
    assert!(rt.refresh_signer().await.unwrap());
    let told = told_enabling(&mut ui, WORD_UNREACHABLE).await;
    assert_eq!(told["state"], "unpublished");
    let status = rt.pq_status().await.unwrap();
    assert_eq!(
        (status.state, status.enabling),
        (PqState::Unpublished, Some(WORD_UNREACHABLE))
    );
    rt.shutdown().await;
}

/// What a count is kept of, in the tests of a count that says nothing
/// any more.
#[derive(Clone, Copy, PartialEq)]
enum CountOf {
    /// A home relay, while the device is `off`.
    HomeOff,
    /// A home relay, while the record of the device waits to be
    /// published.
    HomeUnpublished,
    /// The home relay, about the lists of the account.
    Lists,
    /// A relay the list of the account names.
    Far,
}

/// Round 5 of pq/enable, R5-1. A session counts three questions a relay
/// left without an answer; then what it kept is dated as `since_by` and
/// `last_by` say (milliseconds) — more than a day ago, or ahead of the
/// clock. Such a count is no count: the next session counts the relay
/// from nothing, and does not go on without it on the strength of
/// questions of another time.
async fn a_count_of_another_time_starts_anew(of: CountOf, since_by: i64, last_by: i64) {
    let (_a, a_url, _m, m_url, flag) = match of {
        CountOf::Lists => two_relays(NoLists).await,
        _ => two_relays(Mute).await,
    };
    flag.store(true, SeqCst);
    let y = Keys::generate();
    let me = pk(&y);
    let (home, key): (Vec<&str>, &str) = match of {
        CountOf::HomeOff | CountOf::HomeUnpublished => (vec![&a_url, &m_url], KEY_HOME_MISSES),
        CountOf::Lists => (vec![&m_url], KEY_LISTS_MISSES),
        CountOf::Far => (vec![&a_url], KEY_FAR_MISSES),
    };
    if of == CountOf::Far {
        let at = SystemClock.now().secs() as u64 - 100;
        put(&a_url, &list_of(&y, 10050, &[(m_url.as_str(), None)], at)).await;
    }
    let (dir, secrets, rt) = made_ready(&home, &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    if of == CountOf::HomeUnpublished {
        rt.identity().pq_create().await.unwrap();
    }
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "three questions without an answer were counted",
        || async { counted(&rt, key).await >= 3 },
    )
    .await;
    rt.shutdown().await;
    drop(rt);

    counts_moved(dir.path(), key, since_by, last_by).await;
    let from = now_ms();
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "the relay is counted from nothing", || {
        counted_anew(&rt, key, from)
    })
    .await;
    match of {
        CountOf::HomeUnpublished => {
            assert_eq!(
                rt.pq_state().await.unwrap(),
                PqState::Unpublished,
                "the record is not signed without the relay"
            );
            assert!(records_on(&a_url, &me).await.is_empty());
        }
        _ => {
            assert_eq!(rt.pq_state().await.unwrap(), PqState::Off);
            assert!(
                rt.identity().pq().await.unwrap().is_none(),
                "nothing is made without the relay"
            );
        }
    }
    if of == CountOf::Lists {
        assert!(rt.pq.list_held(), "the lists are not given up");
    }
    rt.shutdown().await;
}

/// More than a day in milliseconds: how far back a count is moved to be
/// one of another time.
const DAY_AGO: i64 = -25 * 3_600_000;

#[tokio::test]
async fn a_count_of_a_home_relay_older_than_a_day_starts_anew() {
    a_count_of_another_time_starts_anew(CountOf::HomeOff, DAY_AGO, DAY_AGO).await;
}

#[tokio::test]
async fn a_count_of_a_home_relay_older_than_a_day_starts_anew_for_a_record_that_waits() {
    a_count_of_another_time_starts_anew(CountOf::HomeUnpublished, DAY_AGO, DAY_AGO).await;
}

#[tokio::test]
async fn a_count_of_the_lists_older_than_a_day_starts_anew() {
    a_count_of_another_time_starts_anew(CountOf::Lists, DAY_AGO, DAY_AGO).await;
}

#[tokio::test]
async fn a_count_of_a_relay_of_the_lists_older_than_a_day_starts_anew() {
    a_count_of_another_time_starts_anew(CountOf::Far, DAY_AGO, DAY_AGO).await;
}

/// A count dated ahead of the clock (the clock of the device was wrong
/// when it was kept) would count nothing until the clock got there, and
/// the relay would be waited for all that time: it is discarded.
#[tokio::test]
async fn a_count_of_a_home_relay_dated_ahead_of_the_clock_is_discarded() {
    a_count_of_another_time_starts_anew(CountOf::HomeOff, 7_200_000, 7_200_000).await;
}

#[tokio::test]
async fn a_count_of_a_home_relay_dated_ahead_of_the_clock_is_discarded_for_a_record_that_waits() {
    a_count_of_another_time_starts_anew(CountOf::HomeUnpublished, 7_200_000, 7_200_000).await;
}

/// Round 6 of pq/enable, R6-5: the same of the lists of the account and
/// of a relay they name, through a session.
#[tokio::test]
async fn a_count_of_the_lists_dated_ahead_of_the_clock_is_discarded() {
    a_count_of_another_time_starts_anew(CountOf::Lists, 7_200_000, 7_200_000).await;
}

#[tokio::test]
async fn a_count_of_a_relay_of_the_lists_dated_ahead_of_the_clock_is_discarded() {
    a_count_of_another_time_starts_anew(CountOf::Far, 7_200_000, 7_200_000).await;
}

/// What the questions counted under `key` in the store of `rt` are
/// counted for (`of`); none when it keeps no count.
async fn counted_for(rt: &MessengerRuntime, key: &str) -> Option<String> {
    let kept = messenger_store::settings::get(rt.store(), key)
        .await
        .unwrap()?;
    let kept: serde_json::Value = serde_json::from_str(&kept).unwrap();
    kept["of"].as_str().map(str::to_string)
}

/// Round 6 of pq/enable, R6-5. A count of the home relays is of one
/// thing: the turning on of a device that is `off`, or the record of one
/// key. A home relay left three questions without an answer over more
/// than the bound — while the device was `off`, or (`another_key`) while
/// the record of the secret it held then waited. Before the next session
/// the device has another secret, whose record was never published: the
/// person turned the protection on, or the secret was made anew. The
/// count that is kept says nothing of this record: the relay is counted
/// from nothing for it, and the record is not signed without the relay
/// on the strength of questions put for something else.
async fn a_count_kept_for_something_else_counts_no_relay_out_of_a_record(another_key: bool) {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let me = pk(&y);
    let gaps = (
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    let (dir, secrets, rt) = made_ready(&[&a_url, &m_url], &y, true).await;
    rt.pq.set_gaps(gaps.0, gaps.1, gaps.2);
    if another_key {
        rt.identity().pq_create().await.unwrap();
    }
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "three questions without an answer were counted",
        || async { counted_of(&rt, KEY_HOME_MISSES, &m_url).await >= 3 },
    )
    .await;
    let was_for = counted_for(&rt, KEY_HOME_MISSES).await.expect("a count");
    assert_eq!(was_for == "off", !another_key);
    rt.shutdown().await;
    drop(rt);
    // The first of them was put more than the bound ago: one question
    // more, and the rule of this count is met.
    count_aged(dir.path(), KEY_HOME_MISSES).await;

    let rt = stopped_again(dir.path(), &secrets, gaps).await;
    match another_key {
        true => drop(rt.identity().pq_install([7u8; 32], 2).await.unwrap()),
        false => drop(rt.identity().pq_create().await.unwrap()),
    }
    let from = now_ms();
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "the relay is counted from nothing for this record, or the record went without it",
        || async {
            let kept = counts_kept(rt.store(), KEY_HOME_MISSES).await;
            kept.get(&name_of(&m_url)).is_some_and(|m| m.1 >= from)
                || rt.pq_state().await.unwrap() == PqState::Ready
        },
    )
    .await;
    assert_eq!(
        rt.pq_state().await.unwrap(),
        PqState::Unpublished,
        "the record is not signed without the relay"
    );
    assert!(records_on(&a_url, &me).await.is_empty());
    let now_for = counted_for(&rt, KEY_HOME_MISSES).await.expect("a count");
    assert!(
        now_for != was_for && now_for != "off",
        "counted for the key of this record"
    );
    assert!(mute.load(SeqCst), "it never answered");
    rt.shutdown().await;
}

#[tokio::test]
async fn a_count_kept_while_off_counts_no_home_relay_out_of_a_record_that_waits() {
    a_count_kept_for_something_else_counts_no_relay_out_of_a_record(false).await;
}

#[tokio::test]
async fn a_count_kept_for_the_record_of_another_key_counts_no_home_relay_out_of_this_one() {
    a_count_kept_for_something_else_counts_no_relay_out_of_a_record(true).await;
}

/// Round 5 of pq/enable, R5-1. A count that was acted on is forgotten,
/// and the next time starts from nothing. The home relay that never
/// answers left three questions about the lists of the account over
/// more than the bound: the lists are given up, the inbox list of this
/// device goes, and no count of them is kept — while the device is
/// still `off` (that relay is not counted out of the question about the
/// record yet). The next session holds its inbox list back again and
/// counts from nothing: it does not give the lists up at its first
/// question because a session before it did.
#[tokio::test]
async fn the_lists_given_up_by_the_count_are_counted_from_nothing_in_the_next_session() {
    let (_a, a_url, _m, m_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let (dir, secrets, rt) = made_ready(&[&a_url, &m_url], &y, true).await;
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "three questions about the lists were counted",
        || async { counted_of(&rt, KEY_LISTS_MISSES, &m_url).await >= 3 },
    )
    .await;
    assert!(rt.pq.list_held());
    rt.shutdown().await;
    drop(rt);

    // The first of them more than the bound ago; those about the record
    // not: the relay is not counted out of that question.
    count_aged(dir.path(), KEY_LISTS_MISSES).await;
    let rt = session_again(dir.path(), &secrets).await;
    until_within(
        60,
        "the lists were given up, and the inbox list of this device goes",
        || async { !rt.pq.list_held() },
    )
    .await;
    assert_eq!(
        counted(&rt, KEY_LISTS_MISSES).await,
        0,
        "acted on: the count is forgotten"
    );
    looked(&rt, 3).await;
    assert_eq!(
        counted(&rt, KEY_LISTS_MISSES).await,
        0,
        "given up for the session: not counted again"
    );
    assert!(
        rt.identity().pq().await.unwrap().is_none(),
        "the home relay is still waited for"
    );
    rt.shutdown().await;
    drop(rt);

    let from = now_ms();
    let rt = session_again(dir.path(), &secrets).await;
    until_within(60, "the lists are counted from nothing", || {
        counted_anew(&rt, KEY_LISTS_MISSES, from)
    })
    .await;
    assert!(
        rt.pq.list_held(),
        "not given up at the first question of the next session"
    );
    assert!(rt.identity().pq().await.unwrap().is_none());
    rt.shutdown().await;
}

/// While a restore or a device link brings the account the protection is
/// not turned on by itself: the secret the account has comes with it or
/// right after. Once the hold is let go, the loop goes on.
#[tokio::test]
async fn nothing_is_made_by_itself_while_the_account_is_being_brought() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let (_dir, _, rt) = made_ready(&[&url], &y, true).await;
    let hold = rt.pq_auto_hold();
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    looked(&rt, 8).await;
    assert!(rt.identity().pq().await.unwrap().is_none(), "nothing is made while the account is being brought");
    let status = rt.pq_status().await.unwrap();
    assert_eq!((status.state, status.enabling), (PqState::Off, None));
    drop(hold);
    until("turned on once the hold was let go", || state_is(&rt, PqState::Ready)).await;
    rt.shutdown().await;
}

/// Refuses every question about relay lists (kinds 10050, 10002) at once
/// (`CLOSED blocked:`) while on; every other question is answered.
#[derive(Debug)]
struct NoLists(Arc<std::sync::atomic::AtomicBool>);
impl nostr_sdk::local_relay::QueryPolicy for NoLists {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let refuse = filter.kinds.as_ref().is_some_and(|k| k.contains(&Kind::InboxRelays)) && self.0.load(SeqCst);
        Box::pin(async move {
            match refuse {
                true => nostr_sdk::local_relay::QueryPolicyResult::Reject { prefix: nostr::message::MachineReadablePrefix::Blocked, message: "no lists served".into() },
                false => nostr_sdk::local_relay::QueryPolicyResult::Accept,
            }
        })
    }
}

/// A relay list of `y`: `kind` 10050 (tags `relay`) or 10002 (tags `r`,
/// each with its marker when it has one), signed at `at`.
fn list_of(y: &Keys, kind: u16, relays: &[(&str, Option<&str>)], at: u64) -> Event {
    let name = if kind == 10050 { "relay" } else { "r" };
    let mut builder = EventBuilder::new(Kind::from(kind), "");
    for (url, marker) in relays {
        let tag: Vec<&str> = [Some(name), Some(*url), *marker].into_iter().flatten().collect();
        builder = builder.tag(nostr::prelude::Tag::parse(tag).unwrap());
    }
    builder.custom_created_at(nostr::types::Timestamp::from_secs(at)).finalize(y).unwrap()
}

/// The inbox lists (kind 10050) of `author` the relay `url` holds.
async fn inbox_lists_on(url: &str, author: &PubKey) -> usize {
    let pool = pool_on(url).await;
    let found = pool.fetch(&filters::relay_lists_of(author), &Scope::Own, Duration::from_secs(3)).await.unwrap();
    pool.shutdown().await;
    found.iter().filter(|j| j["kind"].as_u64() == Some(10050)).count()
}

/// What the lists name does not depend on the order the relays sent them
/// in: the inbox list first — that is where Veydan keeps the record of
/// an account — then the relays the NIP-65 list writes to; of each kind
/// the newest event alone; and a bounded number of them (round 3 of
/// pq/enable, F2).
#[test]
fn of_the_lists_of_the_account_the_inbox_list_comes_first_and_the_newest_of_each_kind_counts() {
    let y = Keys::generate();
    let me = pk(&y);
    let many: Vec<String> = (0..30).map(|i| format!("wss://w{i}.example.com")).collect();
    let mut written: Vec<(&str, Option<&str>)> = many.iter().map(|u| (u.as_str(), None)).collect();
    written[0].1 = Some("read");
    written[1].1 = Some("write");
    let json = |e: Event| serde_json::to_value(&e).unwrap();
    let found = vec![
        // The NIP-65 list came before the inbox list, and an inbox list
        // an old relay still holds before the one that replaced it.
        json(list_of(&y, 10002, &written, 300)),
        json(list_of(&y, 10050, &[("wss://old.example.com", None)], 100)),
        json(list_of(&y, 10050, &[("wss://Inbox-A.example.com/", None), ("wss://inbox-b.example.com", None), ("not an address", None)], 200)),
        // Not of this account: never read.
        json(list_of(&Keys::generate(), 10050, &[("wss://other.example.com", None)], 900)),
    ];
    let named = relays_named(&found, &me, &[]);
    assert_eq!(&named[..3], ["wss://inbox-a.example.com", "wss://inbox-b.example.com", "wss://w1.example.com"]);
    assert_eq!(named.len(), 16, "a bounded number of them");
    assert!(!named.iter().any(|u| u.contains("old.") || u.contains("other.") || u == "wss://w0.example.com"), "{named:?}");
    let mut reversed = found.clone();
    reversed.reverse();
    assert_eq!(
        relays_named(&reversed, &me, &[]),
        named,
        "whatever the order they came in"
    );
}

/// Six relays beyond the home set are asked, the first six that may be: a
/// home relay or an address that is refused among the first named takes
/// the place of none.
#[test]
fn of_the_relays_the_account_named_the_first_six_that_may_be_asked_are() {
    let named: Vec<String> =
        ["wss://home.example.com", "ws://plain.example.com", "wss://10.0.0.7"].into_iter().map(str::to_string).chain((1..=8).map(|i| format!("wss://far{i}.example.com"))).collect();
    let home = vec!["wss://home.example.com".to_string()];
    let far: Vec<String> = (1..=6).map(|i| format!("wss://far{i}.example.com")).collect();
    assert_eq!(far_of(&named, &home, true), far);
}

/// A relay a list named is asked over `wss://` only, and never when it is
/// a host of this machine or of a private network, by its address or by
/// a name only such a network resolves (round 3 of pq/enable, F3).
#[test]
fn a_relay_a_list_named_is_asked_only_over_wss_and_never_inside_a_private_network() {
    for ok in ["wss://relay.example.com", "wss://relay.example.com:7443/path", "wss://8.8.8.8", "wss://[2001:4860:4860::8888]"] {
        assert!(may_ask(ok, true), "{ok}");
    }
    for no in [
        "ws://relay.example.com",
        "https://relay.example.com",
        "wss://user:word@relay.example.com",
        "wss://127.0.0.1",
        "wss://127.1",
        "wss://2130706433",
        "wss://10.1.2.3",
        "wss://172.16.0.1",
        "wss://192.168.1.1:7777",
        "wss://169.254.169.254",
        "wss://100.64.0.1",
        "wss://0.0.0.0",
        "wss://[::1]",
        "wss://[::ffff:10.0.0.1]",
        "wss://[fe80::1]",
        "wss://[fd00::1]",
        "wss://localhost",
        "wss://LOCALHOST.",
        "wss://printer",
        "wss://nas.local",
        "wss://db.internal",
        "wss://router.lan",
        "wss://x.home.arpa",
        "wss://abcdefghijklmnop.onion",
        "not an address",
    ] {
        assert!(!may_ask(no, true), "{no}");
    }
    // The tests' own relays, where the rule of the app is not asked for.
    assert!(may_ask("ws://127.0.0.1:7777", false));
}

/// A relay a list names whose name resolves now, on this machine, to an
/// address of a private network is not asked, however public the name
/// looks: a name may point inside (round 3 of pq/enable, F3). One address
/// inside among those it resolves to is enough. The answer of the
/// resolver is the test's (no name server here); the filter is the one
/// `ask_far` asks by.
#[tokio::test]
async fn a_relay_a_list_names_whose_name_resolves_inside_a_private_network_is_not_asked() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let me = pk(&y);
    let (_dir, _, rt) = made_ready(&[&url], &y, true).await;
    rt.pq.auto.strict.store(true, SeqCst);
    let ip = |a: &str| a.parse::<std::net::IpAddr>().unwrap();
    let names = [
        ("wss://inside.example.com", vec![ip("10.0.0.7")]),
        ("wss://outside.example.com", vec![ip("93.184.216.34")]),
        ("wss://both.example.com", vec![ip("93.184.216.34"), ip("192.168.1.2")]),
        ("wss://ula.example.com", vec![ip("fd12::1")]),
        ("wss://nowhere.example.com", vec![]),
    ];
    rt.pq.auto.resolved.lock().unwrap().extend(names.iter().map(|(n, a)| (n.to_string(), a.clone())));
    let relays: Vec<&str> = names.iter().map(|(n, _)| *n).collect();
    let kept = serde_json::json!({ "me": me.as_hex(), "relays": relays, "at": SystemClock.now().secs(), "whole": true });
    messenger_store::settings::set(rt.store(), KEY_ACCOUNT_RELAYS, &kept.to_string()).await.unwrap();
    assert_eq!(
        rt.pq.far_to_ask(&me, &[]).await,
        (
            vec![
                "wss://outside.example.com".to_string(),
                "wss://nowhere.example.com".to_string()
            ],
            // Not asked, and not dropped: counted as relays that did
            // not answer (round 6 of pq/enable, R6-2).
            vec![
                "wss://inside.example.com".to_string(),
                "wss://both.example.com".to_string(),
                "wss://ula.example.com".to_string()
            ]
        ),
        "a name that resolves to nothing is asked, and counted as a relay that does not answer"
    );
    // The resolver of the machine: an address needs no name server, and
    // the name of this machine resolves inside.
    assert!(resolves_inside("wss://127.0.0.1:7777").await);
    assert!(!resolves_inside("wss://8.8.8.8").await);
    assert!(resolves_inside("wss://localhost").await);
    rt.shutdown().await;
}

/// Round 4 of pq/enable, C. A relay a list names whose host the rule of
/// the bridges names as one of the project's is reached by that rule —
/// through a bridge when one is in use, which resolves the name. The
/// resolver of this machine is not asked about it: the question would
/// tell it, in the clear, of a host the device hides, and whoever
/// answers for it would take the relay out of the question with one
/// private address — «none» decided at once, and a second secret. Here
/// the resolver says «inside» for two names: the one of the project is
/// asked all the same, the other is not. The filter is the one `ask_far`
/// asks by.
#[tokio::test]
async fn a_relay_of_the_project_a_list_names_is_asked_whatever_the_resolver_of_the_machine_says() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay
        .url()
        .await
        .as_str_without_trailing_slash()
        .to_string();
    let y = Keys::generate();
    let me = pk(&y);
    let (_dir, _, rt) = made_ready(&[&url], &y, true).await;
    rt.pq.auto.strict.store(true, SeqCst);
    let net = messenger_vlink::Net::new();
    let hosts = std::collections::BTreeSet::from(["relay.project.example".to_string()]);
    net.configure(messenger_vlink::NetConfig {
        active: false,
        hosts,
        bridges: vec![],
    })
    .await
    .unwrap();
    *rt.pq.auto.net.lock().unwrap() = Some(net);
    let inside = vec!["10.0.0.7".parse::<std::net::IpAddr>().unwrap()];
    let names = ["wss://relay.project.example", "wss://other.example.com"];
    rt.pq
        .auto
        .resolved
        .lock()
        .unwrap()
        .extend(names.iter().map(|n| (n.to_string(), inside.clone())));
    let kept = serde_json::json!({ "me": me.as_hex(), "relays": names, "at": SystemClock.now().secs(), "whole": true });
    messenger_store::settings::set(rt.store(), KEY_ACCOUNT_RELAYS, &kept.to_string())
        .await
        .unwrap();
    assert_eq!(
        rt.pq.far_to_ask(&me, &[]).await,
        (
            vec!["wss://relay.project.example".to_string()],
            vec!["wss://other.example.com".to_string()]
        ),
        "the other one is not asked (and counts as a relay that did not answer)"
    );
    rt.shutdown().await;
}

/// Round 5 of pq/enable, R5-3. The resolver never answers about the
/// first of the relays a list names, and answers at once about the
/// second. The names are asked about at once, each with the whole of
/// the one bound of the look: the second is resolved and asked. Asked
/// one after another, the first took the whole bound, and the second —
/// the relay of the account, as likely as not — was «not answered in
/// time» though nobody had waited for its answer. The answer of the
/// resolver is the test's, given as the resolver of the machine gives
/// its own (not at the first poll); the filter is the one `ask_far`
/// asks by.
#[tokio::test]
async fn a_name_the_resolver_never_answers_about_does_not_take_the_time_of_the_names_after_it() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay
        .url()
        .await
        .as_str_without_trailing_slash()
        .to_string();
    let y = Keys::generate();
    let me = pk(&y);
    let (_dir, _, rt) = made_ready(&[&url], &y, true).await;
    rt.pq.auto.strict.store(true, SeqCst);
    let (stalled, answered, inside) = (
        "wss://stalled.example.com",
        "wss://answered.example.com",
        "wss://inside.example.com",
    );
    rt.pq
        .auto
        .stalled
        .lock()
        .unwrap()
        .insert(stalled.to_string());
    let ip = |a: &str| a.parse::<std::net::IpAddr>().unwrap();
    rt.pq.auto.resolved.lock().unwrap().extend([
        (answered.to_string(), vec![ip("93.184.216.34")]),
        (inside.to_string(), vec![ip("10.0.0.7")]),
    ]);
    let kept = serde_json::json!({ "me": me.as_hex(), "relays": [stalled, answered, inside], "at": SystemClock.now().secs(), "whole": true });
    messenger_store::settings::set(rt.store(), KEY_ACCOUNT_RELAYS, &kept.to_string())
        .await
        .unwrap();
    assert_eq!(
        rt.pq.far_to_ask(&me, &[]).await,
        (
            vec![answered.to_string()],
            vec![stalled.to_string(), inside.to_string()]
        ),
        "the name after the one that never resolves is resolved and asked, and one that resolves inside is still not asked"
    );
    rt.shutdown().await;
}

/// Round 4 of pq/enable, C. The resolver of the machine never answers
/// about the name of a relay a list names. The look does not wait for it
/// longer than its bound (the loop of the session went on standing
/// there), and the relay is neither asked nor dropped: it counts as one
/// that did not answer — the page is told that it is waited for, nothing
/// is made meanwhile, and the device goes on without it only by the
/// count that gives a silent relay up.
#[tokio::test]
async fn a_name_the_resolver_never_answers_about_counts_as_a_relay_that_does_not_answer() {
    let shared = messenger_testkit::local_relay().await;
    let shared_url = shared
        .url()
        .await
        .as_str_without_trailing_slash()
        .to_string();
    let stalled = "wss://stalled.example.com";
    let y = Keys::generate();
    let at = SystemClock.now().secs() as u64 - 100;
    put(&shared_url, &list_of(&y, 10050, &[(stalled, None)], at)).await;
    let (_dir, _, rt) = made_ready(&[&shared_url], &y, true).await;
    // Not given up yet: the bound is an hour.
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    rt.pq.auto.strict.store(true, SeqCst);
    rt.pq
        .auto
        .stalled
        .lock()
        .unwrap()
        .insert(stalled.to_string());
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "the relay whose name does not resolve is waited for",
        || async { rt.pq_status().await.unwrap().enabling_relays == vec![stalled.to_string()] },
    )
    .await;
    until_within(60, "it was asked about three times", || async {
        counted(&rt, KEY_FAR_MISSES).await >= 3
    })
    .await;
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Off);
    assert!(
        rt.identity().pq().await.unwrap().is_none(),
        "«none» is not decided without it at once"
    );

    // The bound of the count passed: given up as any silent relay.
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_millis(900),
    );
    until_within(
        60,
        "decided without the relay whose name does not resolve",
        || state_is(&rt, PqState::Ready),
    )
    .await;
    assert_eq!(rt.pq_status().await.unwrap().origin, Some("created"));
    rt.shutdown().await;
}

/// Round 6 of pq/enable, R6-2. The resolver of the machine answers a
/// private address for the name of the relay the list of the account
/// names — the relay that holds its record, as likely as not, and the
/// answer is whoever's the resolver is: the Wi-Fi of a café, a censor.
/// The relay is not asked, and it is not dropped either: it counts as
/// one that did not answer — the page is told that it is waited for,
/// its questions are counted, nothing is made meanwhile, and the device
/// goes on without it only by the count that gives a silent relay up.
/// Dropped without a count, «none» was decided at the first look.
#[tokio::test]
async fn a_relay_whose_name_resolves_inside_counts_as_a_relay_that_does_not_answer() {
    let shared = messenger_testkit::local_relay().await;
    let shared_url = shared
        .url()
        .await
        .as_str_without_trailing_slash()
        .to_string();
    let inside = "wss://inside.example.com";
    let y = Keys::generate();
    let at = SystemClock.now().secs() as u64 - 100;
    put(&shared_url, &list_of(&y, 10050, &[(inside, None)], at)).await;
    let (_dir, _, rt) = made_ready(&[&shared_url], &y, true).await;
    // Not given up yet: the bound is an hour.
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_secs(3600),
    );
    rt.pq.auto.strict.store(true, SeqCst);
    let private = vec!["10.0.0.7".parse::<std::net::IpAddr>().unwrap()];
    rt.pq
        .auto
        .resolved
        .lock()
        .unwrap()
        .insert(inside.to_string(), private);
    assert!(rt.refresh_signer().await.unwrap());
    until_within(
        60,
        "the relay whose name resolves inside is waited for",
        || async { rt.pq_status().await.unwrap().enabling_relays == vec![inside.to_string()] },
    )
    .await;
    until_within(60, "it was counted three times", || async {
        counted_of(&rt, KEY_FAR_MISSES, inside).await >= 3
    })
    .await;
    assert_eq!(rt.pq_state().await.unwrap(), PqState::Off);
    assert!(
        rt.identity().pq().await.unwrap().is_none(),
        "«none» is not decided without it at once"
    );

    // The bound of the count passed: given up as any silent relay.
    rt.pq.set_gaps(
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_millis(900),
    );
    until_within(
        60,
        "decided without the relay whose name resolves inside",
        || state_is(&rt, PqState::Ready),
    )
    .await;
    assert_eq!(rt.pq_status().await.unwrap().origin, Some("created"));
    rt.shutdown().await;
}

/// The lists count from a whole answer alone. One home relay answers at
/// once and holds no list; the other, which holds the inbox list of the
/// account, has not answered yet: the device waits for it (and says so by
/// its name) — it does not keep «the account named nothing» for good and
/// make a second secret. Once that relay answers, the relay the list
/// names is asked, the record is found there, and the device is to be
/// confirmed. Its own inbox list goes only after the lists were read.
#[tokio::test]
async fn the_lists_of_the_account_are_not_taken_from_a_partial_answer() {
    let (_quick, quick_url, _slow, slow_url, mute) = two_relays(NoLists).await;
    let far = messenger_testkit::local_relay().await;
    let far_url = far.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let me = pk(&y);
    let key = fresh_key();
    let at = SystemClock.now().secs() as u64 - 100;
    put(&far_url, &record(&y, &content(&key, 1), at)).await;
    put(&slow_url, &list_of(&y, 10050, &[(far_url.as_str(), None)], at)).await;
    mute.store(true, SeqCst);

    let (_dir, _, rt) = made_ready(&[&quick_url, &slow_url], &y, true).await;
    // No relay is given up in the time of this test.
    rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_secs(3600));
    let mut ui = rt.ui_events();
    assert!(rt.refresh_signer().await.unwrap());
    let told = told_enabling(&mut ui, WORD_SILENT).await;
    assert_eq!(told["enabling_relays"], serde_json::json!([name_of(&slow_url)]));
    looked(&rt, 3).await;
    assert!(rt.identity().pq().await.unwrap().is_none(), "nothing is made on half an answer");
    assert_eq!(inbox_lists_on(&quick_url, &me).await, 0, "the list of this device waits for the lists of the account");

    mute.store(false, SeqCst);
    until("to be confirmed once the lists were read whole", || state_is(&rt, PqState::NeedsConfirm { record_gen: 1 })).await;
    assert!(rt.identity().pq().await.unwrap().is_none(), "never a second secret");
    assert_eq!(rt.pq_key_of(&me).await.unwrap(), Some((key, 1)));
    rt.shutdown().await;
}

/// The home relays answer about the record and never about the lists: the
/// device does not wait for them for ever. After the count the session
/// gives a silent relay up by — three questions over the bound — it goes
/// on without them: its own inbox list is published, and the protection
/// turns on (round 3 of pq/enable, 5).
#[tokio::test]
async fn lists_that_never_come_hold_neither_the_inbox_list_of_this_device_nor_the_turning_on_for_ever() {
    let (_plain, _, _relay, url, mute) = two_relays(NoLists).await;
    mute.store(true, SeqCst);
    let y = Keys::generate();
    let me = pk(&y);
    let (_dir, _, rt) = made_ready(&[&url], &y, true).await;
    let mut ui = rt.ui_events();
    assert!(rt.refresh_signer().await.unwrap());
    told_enabling(&mut ui, WORD_UNREACHABLE).await;
    assert!(rt.identity().pq().await.unwrap().is_none());
    until_within(90, "turned on without the lists", || state_is(&rt, PqState::Ready)).await;
    assert!(mute.load(SeqCst), "the lists never came");
    assert_eq!(rt.pq_status().await.unwrap().enabling, None);
    mute.store(false, SeqCst);
    until("the inbox list of this device is on its relay", || async { inbox_lists_on(&url, &me).await == 1 }).await;
    rt.shutdown().await;
}

/// By the rule of the app a relay a list names at an address of this
/// machine, over `ws://`, is not asked at all: the device decides without
/// it. (The same list, by the rule of the tests, leads to the record:
/// `the_relays_the_account_named_are_asked_before_none_is_decided`.)
#[tokio::test]
async fn a_relay_inside_a_private_network_that_a_list_names_is_not_asked() {
    let (shared, far) = (messenger_testkit::local_relay().await, messenger_testkit::local_relay().await);
    let shared_url = shared.url().await.as_str_without_trailing_slash().to_string();
    let far_url = far.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let at = SystemClock.now().secs() as u64 - 100;
    put(&far_url, &record(&y, &content(&fresh_key(), 1), at)).await;
    put(&shared_url, &list_of(&y, 10050, &[(far_url.as_str(), None)], at)).await;
    let (_dir, _, rt) = made_ready(&[&shared_url], &y, true).await;
    rt.pq.auto.strict.store(true, SeqCst);
    assert!(rt.refresh_signer().await.unwrap());
    until("decided without the relay that may not be asked", || state_is(&rt, PqState::Ready)).await;
    assert_eq!(rt.pq_status().await.unwrap().origin, Some("created"));
    rt.shutdown().await;
}

/// A relay a list names is never signed in to with the key of the
/// account: one that lets its records be read only after NIP-42 gives no
/// answer, is given up by the count, and the device decides without it.
#[tokio::test]
async fn a_relay_a_list_names_is_never_signed_in_to() {
    let shared = messenger_testkit::local_relay().await;
    let shared_url = shared.url().await.as_str_without_trailing_slash().to_string();
    let closed = messenger_testkit::local_relay_with(|| {
        nostr_sdk::local_relay::LocalRelay::builder().nip42(nostr_sdk::local_relay::LocalRelayBuilderNip42::read())
    })
    .await;
    let closed_url = closed.url().await.as_str_without_trailing_slash().to_string();
    let y = Keys::generate();
    let at = SystemClock.now().secs() as u64 - 100;
    put(&closed_url, &record(&y, &content(&fresh_key(), 1), at)).await;
    put(&shared_url, &list_of(&y, 10050, &[(closed_url.as_str(), None)], at)).await;
    let (_dir, _, rt) = made_ready(&[&shared_url], &y, true).await;
    let mut ui = rt.ui_events();
    assert!(rt.refresh_signer().await.unwrap());
    let told = told_enabling(&mut ui, WORD_SILENT).await;
    assert_eq!(told["enabling_relays"], serde_json::json!([name_of(&closed_url)]));
    until_within(90, "decided without the relay that wants a sign-in", || state_is(&rt, PqState::Ready)).await;
    assert_eq!(rt.pq_status().await.unwrap().origin, Some("created"));
    rt.shutdown().await;
}
