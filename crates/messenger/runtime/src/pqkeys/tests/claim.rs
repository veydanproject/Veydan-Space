// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What the public claim stands on (rows 137 and 138 of §11 of
//! internal/pq-plan.md): the mark of a chat is not shown over a message
//! of the peer that came under NIP-44, and a device of a protected
//! account never writes a message classically because the relays were
//! silent about its receiver. Through the commands of the runtime, on
//! local relays.

use super::quorum::{on_with, two_relays, Mute, Refusing};
use super::*;
use crate::pqaccount::PqMark;
use crate::testing::Door;
use std::sync::atomic::AtomicBool;

/// The message of the chat with `peer` whose text is `text`.
pub(super) async fn message_of(rt: &MessengerRuntime, peer: &PubKey, text: &str) -> Option<messenger_dm::MessageView> {
    let chat = messenger_store::chats::dm_chat_id(peer.as_hex(), None);
    rt.dm().messages(&chat, None, 100).await.unwrap().into_iter().find(|m| m.text.as_deref() == Some(text))
}

/// The next `pq.peer_seal` told to the page.
async fn peer_seal_told(ui: &mut tokio::sync::broadcast::Receiver<UiEvent>) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(WAIT_SECS);
    loop {
        match tokio::time::timeout_at(deadline, ui.recv()).await {
            Ok(Ok(ev)) if ev.name == messenger_dm::UI_EVENT_PQ_PEER_SEAL => return ev.payload,
            Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(e)) => panic!("the events of the page ended: {e}"),
            Err(_) => panic!("not within {WAIT_SECS} s: pq.peer_seal told"),
        }
    }
}

/// Both key records came to this device a minute ago: the mark of a chat
/// speaks of what its peer wrote later than that, and the clocks count
/// seconds.
async fn keys_came_a_minute_ago(rt: &MessengerRuntime) {
    sqlx::query("UPDATE msg_pq_keys SET first_seen_at = first_seen_at - 60").execute(rt.store().pool()).await.unwrap();
}

pub(super) fn refused_as_unknown(sent: &Result<messenger_dm::MessageView>) -> bool {
    matches!(sent, Err(MessengerError::Invalid(code)) if code == messenger_dm::PEER_KEY_UNKNOWN)
}

pub(super) fn refused_as_own_unknown(sent: &Result<messenger_dm::MessageView>) -> bool {
    matches!(sent, Err(MessengerError::Invalid(code)) if code == messenger_dm::OWN_KEY_UNKNOWN)
}

/// The next `pq.peer_word` told to the page.
pub(super) async fn peer_word_told(ui: &mut tokio::sync::broadcast::Receiver<UiEvent>) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3 * WAIT_SECS);
    loop {
        match tokio::time::timeout_at(deadline, ui.recv()).await {
            Ok(Ok(ev)) if ev.name == UI_EVENT_PQ_PEER_WORD => return ev.payload,
            Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(e)) => panic!("the events of the page ended: {e}"),
            Err(_) => panic!("not within {} s: pq.peer_word told", 3 * WAIT_SECS),
        }
    }
}

/// Whether anything for `peer` waits in the outbox of `rt`.
pub(super) async fn waits_for(rt: &MessengerRuntime, peer: &PubKey) -> bool {
    let waiting = messenger_store::outbox::due(rt.store(), i64::MAX / 2, 0).await.unwrap();
    waiting.iter().any(|row| row.outbound_json.contains(peer.as_hex()))
}

/// A device of `y` on the home relays `urls`, its session running, with
/// no secret of the account; the questions about its own record are put
/// again after `gap` and no home relay is counted out (an hour).
async fn new_device(urls: &[&str], y: &Keys, gap: Duration) -> (tempfile::TempDir, MessengerRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    rt.pq.set_gaps(gap, gap * 2, Duration::from_secs(3600));
    rt.pq.set_word_gaps(gap, gap * 2, gap * 4);
    for url in urls {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(&y.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    connected(&*rt.relays().pool().await).await;
    (dir, rt)
}

/// Row 137. Both keys are here and the mark of the chat is shown; a
/// message of the peer that comes under NIP-44 (another device of theirs
/// that does not know my key, a client without the layer) is marked by
/// itself, takes the mark of the chat away and is told to the page; the
/// next one under the hybrid seal gives the mark back. Before the change
/// the mark stayed over the classical message, and nothing said how it
/// came.
#[tokio::test]
async fn a_message_of_the_peer_under_nip44_is_marked_and_takes_the_mark_of_the_chat() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (me, peer) = (pk(&anna), pk(&vera));
    let (_dir, a) = device(&url, &anna.secret_key().to_bech32().unwrap()).await;
    a.identity().pq_create().await.unwrap();
    until("anna ready", || state_is(&a, PqState::Ready)).await;
    friends(&a, &peer).await;
    heard(&a, &record(&vera, &content(&fresh_key(), 1), 1_000)).await;
    assert!(a.pq_chat_protected(&peer).await.unwrap(), "both keys here");
    keys_came_a_minute_ago(&a).await;
    let (_, my_key) = my_key(&a).await;
    let mut ui = a.ui_events();

    wrote(&url, &vera, &me, "under NIP-44", &messenger_dm::SealTo::classic()).await;
    until("anna reads the classical one", || async { message_of(&a, &peer, "under NIP-44").await.is_some() }).await;
    assert_eq!(message_of(&a, &peer, "under NIP-44").await.unwrap().seal.as_deref(), Some("classical"));
    assert_eq!(peer_seal_told(&mut ui).await, serde_json::json!({ "peer": peer.as_hex(), "classical": true }));
    assert!(!a.pq_chat_protected(&peer).await.unwrap(), "the mark is not claimed over it");
    assert_eq!(a.pq_chat_mark(&peer).await.unwrap(), PqMark { protected: false, shown: false, peer_classical: true });
    assert_eq!(
        serde_json::to_value(a.pq_chat_mark(&peer).await.unwrap()).unwrap(),
        serde_json::json!({ "protected": false, "shown": false, "peer_classical": true })
    );

    wrote(&url, &vera, &me, "under both seals", &to_peer(&my_key)).await;
    until("anna reads the hybrid one", || async { message_of(&a, &peer, "under both seals").await.is_some() }).await;
    assert_eq!(message_of(&a, &peer, "under both seals").await.unwrap().seal.as_deref(), Some("hybrid"));
    assert_eq!(peer_seal_told(&mut ui).await, serde_json::json!({ "peer": peer.as_hex(), "classical": false }));
    assert!(a.pq_chat_protected(&peer).await.unwrap(), "the mark is back");
    assert_eq!(a.pq_chat_mark(&peer).await.unwrap(), PqMark { protected: true, shown: true, peer_classical: false });
    // The classical one stays marked.
    assert_eq!(message_of(&a, &peer, "under NIP-44").await.unwrap().seal.as_deref(), Some("classical"));
    a.shutdown().await;
}

/// Row 138. A device that holds the secret of its account and has never
/// seen the key of a peer (a new or a restored one: the memory of the
/// keys seen is each device's own) writes to that peer while the one
/// relay that holds the peer's record does not answer. Before the change
/// the message left under NIP-44 after the patience of the lookup; now
/// it is refused (`pq_peer_key_unknown`), nothing of it is stored and
/// nothing leaves, and once the relay answers the same message goes
/// under the hybrid seal.
#[tokio::test]
async fn a_device_with_the_secret_does_not_write_classically_while_the_relay_that_holds_the_record_is_silent() {
    let (_plain, plain_url, _odd, odd_url, mute) = two_relays(Mute).await;
    let (anna, boris) = (Keys::generate(), Keys::generate());
    let peer = pk(&boris);
    let (_dir, a) = on_with(&[&plain_url, &odd_url], &anna, false, true).await;
    until("anna ready", || state_is(&a, PqState::Ready)).await;
    friends(&a, &peer).await;
    // The record of boris is on the relay that stops answering about keys.
    mute.store(true, SeqCst);
    let key = fresh_key();
    put(&odd_url, &record(&boris, &content(&key, 1), 1_000)).await;
    let before = ids(&wraps_on(&plain_url, &peer).await);

    let made = a.pq.questions.load(SeqCst);
    let refused = a.dm_send_text(peer.as_hex(), "never under NIP-44", None).await;
    assert!(refused_as_unknown(&refused), "{refused:?}");
    assert!(a.pq.questions.load(SeqCst) > made, "the relays were asked");
    assert_eq!(messenger_store::messages::count_all(a.store()).await.unwrap(), 0, "nothing of it is stored");
    let waiting = messenger_store::outbox::due(a.store(), i64::MAX / 2, 0).await.unwrap();
    assert!(waiting.iter().all(|row| !row.outbound_json.contains(peer.as_hex())), "nothing for boris waits to leave");
    assert!(!a.pq.none_known(&peer, None).await.unwrap(), "one relay's «none» beside a silent one is no word");

    // The relay answers again: the very message goes, under both seals.
    mute.store(false, SeqCst);
    let sent = a.dm_send_text(peer.as_hex(), "never under NIP-44", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("hybrid"));
    assert_eq!(a.pq_key_of(&peer).await.unwrap(), Some((key, 1)));
    until("the wrap on the relay", || async { !wraps_since(&plain_url, &peer, &before).await.is_empty() }).await;
    assert!(wraps_since(&plain_url, &peer, &before).await.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to boris under NIP-44");
    a.shutdown().await;
}

/// Row 138, the other side of the rule (decision D5 stands). Somebody
/// who has no key record is written to under NIP-44 once the relays said
/// so, the message says how it went, and that word stands for its hour
/// when the relays cannot be asked, kept across a session too; without
/// it, and without a relay, a message to somebody never met does not
/// leave. Past its hour the word is none (round 6: it stood for a day).
#[tokio::test]
async fn a_peer_the_relays_said_has_no_record_is_written_to_under_nip44_and_nobody_else_without_a_relay() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, carol, dora) = (Keys::generate(), Keys::generate(), Keys::generate());
    let (_dir, a) = on_with(&[&url], &anna, false, true).await;
    until("anna ready", || state_is(&a, PqState::Ready)).await;
    for peer in [&carol, &dora] {
        friends(&a, &pk(peer)).await;
    }

    let sent = a.dm_send_text(pk(&carol).as_hex(), "to somebody without a key", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"), "said with the message (decision D5)");
    assert!(a.pq.none_known(&pk(&carol), None).await.unwrap(), "the relay said there is no record");

    // No relay to ask, and nothing remembered of this session.
    a.relays().set_silent(true).await.unwrap();
    a.pq.none.lock().unwrap().clear();
    a.pq.asked.lock().unwrap().clear();
    let again = a.dm_send_text(pk(&carol).as_hex(), "the word of the relay stands", None).await.unwrap();
    assert_eq!(again.seal.as_deref(), Some("classical"));
    let never_met = a.dm_send_text(pk(&dora).as_hex(), "to somebody never met", None).await;
    assert!(refused_as_unknown(&never_met), "{never_met:?}");
    assert!(message_of(&a, &pk(&dora), "to somebody never met").await.is_none());

    // The word is an hour old: no word any more.
    let slot = format!("{KEY_NONE}{}", pk(&carol).as_hex());
    settings::set(a.store(), &slot, &(now() - ASK_GAP_SECS - 1).to_string()).await.unwrap();
    let stale = a.dm_send_text(pk(&carol).as_hex(), "the word is too old", None).await;
    assert!(refused_as_unknown(&stale), "{stale:?}");
    a.shutdown().await;
}

/// Row 138, the device it names (round 2): a new device of a protected
/// account that has not learned the key record of its account yet. The
/// relay that holds the record does not answer about keys. Before the
/// change such a device was taken for «an account without the
/// protection»: the message left under NIP-44, both copies, after the
/// patience of one question, and at once after the bound of the
/// questions (`fell_back`). Now it is refused (`pq_own_key_unknown`),
/// nothing is stored and nothing leaves; the loop of the session keeps
/// asking, tells the page when the word came (`pq.peer_word`), and the
/// very message then goes under both seals.
#[tokio::test]
async fn a_new_device_that_has_not_learned_its_own_record_writes_nothing_classically_into_the_silence() {
    let (_plain, plain_url, _odd, odd_url, mute) = two_relays(Mute).await;
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (me, peer) = (pk(&anna), pk(&vera));
    let (my_key, her_key) = (fresh_key(), fresh_key());
    put(&odd_url, &record(&anna, &content(&my_key, 1), 1_000)).await;
    put(&plain_url, &record(&vera, &content(&her_key, 1), 1_000)).await;
    mute.store(true, SeqCst);
    let (_dir, b) = new_device(&[&plain_url, &odd_url], &anna, Duration::from_millis(300)).await;
    friends(&b, &peer).await;
    let mut ui = b.ui_events();
    let before = ids(&wraps_on(&plain_url, &peer).await);

    let refused = b.dm_send_text(peer.as_hex(), "never under NIP-44", None).await;
    assert!(refused_as_own_unknown(&refused), "{refused:?}");
    assert!(b.pq.questions.load(SeqCst) > 0, "the relays were asked");
    assert_eq!(messenger_store::messages::count_all(b.store()).await.unwrap(), 0, "nothing of it is stored");
    assert!(!waits_for(&b, &peer).await, "nothing for vera waits to leave");

    // The questions ran past their bound: the device takes the classical
    // form for what it sends by itself (decision D23), and still writes
    // no message of a person on that ground.
    until("the bound of the questions", || async { b.pq.own_classical(&me).await }).await;
    assert_eq!(b.pq.own_fact(&me).await, OwnFact::FellBack);
    let refused = b.dm_send_text(peer.as_hex(), "never under NIP-44", None).await;
    assert!(refused_as_own_unknown(&refused), "{refused:?}");
    assert_eq!(messenger_store::messages::count_all(b.store()).await.unwrap(), 0);
    assert!(!waits_for(&b, &peer).await);
    assert!(wraps_since(&plain_url, &peer, &before).await.is_empty(), "nothing left for vera");

    // The relay answers again: the loop learns the record, the page is
    // told that the message can go, and it goes under both seals.
    mute.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": peer.as_hex(), "key": true }));
    assert_eq!(b.pq_key_of(&me).await.unwrap(), Some((my_key, 1)));
    let sent = b.dm_send_text(peer.as_hex(), "never under NIP-44", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("hybrid"));
    until("the wrap on the relay", || async { !wraps_since(&plain_url, &peer, &before).await.is_empty() }).await;
    assert!(wraps_since(&plain_url, &peer, &before).await.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to vera under NIP-44");
    b.shutdown().await;
}

/// The other side of the same rule (decision D5 stands): an account that
/// has no key record at all writes as a client without the layer does
/// once its home relays said so in this session — to a peer they said
/// has none either. Round 3: its peer goes by the word of the relays as
/// on any other device, since the peer may have a key. Somebody never
/// met is not written to while the relay gives no answer about keys;
/// before the change such an account asked the old way, and the message
/// left under NIP-44 after the patience of one question.
#[tokio::test]
async fn an_account_the_relays_said_has_no_record_goes_by_their_word_about_its_peer_too() {
    let refusing = Arc::new(AtomicBool::new(false));
    let flag = refusing.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Refusing(flag.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, vera, dora) = (Keys::generate(), Keys::generate(), Keys::generate());
    let (me, peer, other) = (pk(&anna), pk(&vera), pk(&dora));
    let (_dir, a) = new_device(&[&url], &anna, Duration::from_millis(300)).await;
    friends(&a, &peer).await;
    let mut ui = a.ui_events();
    let sent = a.dm_send_text(peer.as_hex(), "as before", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"));
    assert_eq!(a.pq.own_fact(&me).await, OwnFact::None, "the relay said so");
    assert_eq!(a.pq.own_word(&me).await.unwrap(), OwnWord::NoRecord, "in this session");
    assert!(a.pq.none_known(&peer, None).await.unwrap(), "and of vera: the relay was asked about her");

    // The relay stops answering about keys: nothing says that dora has none.
    refusing.store(true, SeqCst);
    friends(&a, &other).await;
    let refused = a.dm_send_text(other.as_hex(), "to somebody never met", None).await;
    assert!(refused_as_unknown(&refused), "{refused:?}");
    assert!(message_of(&a, &other, "to somebody never met").await.is_none(), "nothing of it is stored");
    assert!(!waits_for(&a, &other).await, "nothing for dora waits to leave");
    // What the relays said in this session, of my account and of vera, stands.
    let again = a.dm_send_text(peer.as_hex(), "the word stands", None).await.unwrap();
    assert_eq!(again.seal.as_deref(), Some("classical"));

    // The relay answers again: the loop asked behind, the page is told, the message goes.
    refusing.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": other.as_hex(), "key": false }));
    let sent = a.dm_send_text(other.as_hex(), "to somebody never met", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"), "dora has no record (decision D5)");
    a.shutdown().await;
}

/// Row 138, round 3 (the blocker of the re-check of round 2): «none»
/// about my own account is the word of a session, not of the device. X
/// was told that its account has no record and wrote under NIP-44 by
/// it; while X was closed the account got its key on another device. At
/// the next start of X its home relay does not answer about keys:
/// nothing says that the account still has no record, so the message is
/// refused (`pq_own_key_unknown`), nothing is stored and nothing leaves.
/// Before the change the fact kept from the session before answered at
/// once, and every message left under NIP-44 for as long as the relay
/// kept silent. When the relay answers, X learns the key of its account
/// and of its peer, the page is told, and the message goes under both
/// seals.
#[tokio::test]
async fn the_word_none_about_my_account_kept_from_a_session_before_is_no_word() {
    let mute = Arc::new(AtomicBool::new(false));
    let flag = mute.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Mute(flag.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, vera, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
    let (me, peer) = (pk(&anna), pk(&vera));
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let config = || MessengerConfig::new(dir.path().join("messenger"));

    // The first session: the relay says that the account has no record.
    let x = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    x.relays().add_user(&url, None).await.unwrap();
    x.servers_use_own().await.unwrap();
    x.identity().import_nsec(&anna.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(x.refresh_signer().await.unwrap());
    connected(&*x.relays().pool().await).await;
    friends(&x, &pk(&carol)).await;
    let sent = x.dm_send_text(pk(&carol).as_hex(), "as an account without the layer", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"));
    assert_eq!(x.pq.own_fact(&me).await, OwnFact::None, "a whole «none»");
    x.shutdown().await;
    drop(x);

    // The account gets its key on another device, vera has hers, and the
    // relay stops answering about keys.
    let (my_key, her_key) = (fresh_key(), fresh_key());
    put(&url, &record(&anna, &content(&my_key, 1), 1_000)).await;
    put(&url, &record(&vera, &content(&her_key, 1), 1_000)).await;
    mute.store(true, SeqCst);

    // The session of the account starts with the runtime.
    let x = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    x.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_secs(3600));
    x.pq.set_word_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(1200));
    x.refresh_signer().await.unwrap();
    assert_eq!(x.session_pubkey().await, Some(me.clone()));
    connected(&*x.relays().pool().await).await;
    friends(&x, &peer).await;
    let mut ui = x.ui_events();
    let before = ids(&wraps_on(&url, &peer).await);
    assert!(x.pq.own_classical(&me).await, "what the session before was told is still kept");

    let refused = x.dm_send_text(peer.as_hex(), "never under NIP-44", None).await;
    assert!(refused_as_own_unknown(&refused), "{refused:?}");
    assert_eq!(x.pq.own_word(&me).await.unwrap(), OwnWord::Unknown, "no relay answered in this session");
    assert_eq!(messenger_store::messages::count_all(x.store()).await.unwrap(), 1, "the message of the session before, and nothing of this one");
    assert!(!waits_for(&x, &peer).await, "nothing for vera waits to leave");
    assert!(wraps_since(&url, &peer, &before).await.is_empty(), "nothing left for vera");

    // The relay answers: the loop learns the record of the account and
    // asks about vera, the page is told, and the message goes hybrid.
    mute.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": peer.as_hex(), "key": true }));
    assert_eq!(x.pq_key_of(&me).await.unwrap(), Some((my_key, 1)));
    let sent = x.dm_send_text(peer.as_hex(), "never under NIP-44", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("hybrid"));
    until("the wrap on the relay", || async { !wraps_since(&url, &peer, &before).await.is_empty() }).await;
    assert!(wraps_since(&url, &peer, &before).await.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to vera under NIP-44");
    x.shutdown().await;
}

/// Row 138, round 2: one home relay that never answers about keys does
/// not make a first meeting unsendable. A message to somebody never met
/// is refused while the silent relay still counts; the loop keeps asking
/// behind, the relay is counted out by the rule of the home relays, the
/// word of the others stands, the page is told (`pq.peer_word`), and the
/// next send goes — with the relay silent all along. Before the change
/// nothing asked after a refusal: only the sends of the person did, and
/// each waited for the silent relay.
#[tokio::test]
async fn after_a_refusal_the_relays_are_asked_behind_and_the_page_is_told_when_the_word_came() {
    let (_plain, plain_url, _odd, odd_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let (anna, carol) = (Keys::generate(), Keys::generate());
    let peer = pk(&carol);
    let (_dir, a) = on_with(&[&plain_url, &odd_url], &anna, true, true).await;
    a.pq.set_word_gaps(Duration::from_millis(100), Duration::from_millis(300), Duration::from_millis(600));
    friends(&a, &peer).await;
    let mut ui = a.ui_events();

    let refused = a.dm_send_text(peer.as_hex(), "when the word comes", None).await;
    assert!(refused_as_unknown(&refused), "{refused:?}");
    assert_eq!(messenger_store::messages::count_all(a.store()).await.unwrap(), 0);

    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": peer.as_hex(), "key": false }));
    assert!(mute.load(SeqCst), "the relay never answered");
    assert!(a.pq.standings.lock().unwrap().values().any(|s| s.out), "it was counted out");
    assert!(a.pq.wanted.lock().unwrap().is_empty(), "nobody is asked about any more");
    let sent = a.dm_send_text(peer.as_hex(), "when the word comes", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"), "carol has no record (decision D5)");
    a.shutdown().await;
}

/// Row 138, round 2: the home relays are judged by one set of standings.
/// A relay the questions about my own record counted out is not waited
/// for at a first meeting either: the first message to somebody never
/// met goes at once by the word of the others. Before the change the
/// first meeting kept standings of its own, in which that relay was «at
/// its first try», and the message was refused until three more
/// questions over two minutes counted it out again.
#[tokio::test]
async fn a_home_relay_counted_out_for_my_own_record_is_not_waited_for_at_a_first_meeting() {
    let (_plain, plain_url, _odd, odd_url, mute) = two_relays(Mute).await;
    mute.store(true, SeqCst);
    let (anna, dora) = (Keys::generate(), Keys::generate());
    let peer = pk(&dora);
    let (_dir, a) = on_with(&[&plain_url, &odd_url], &anna, true, true).await;
    friends(&a, &peer).await;
    until("the silent relay is counted out", || async { a.pq.standings.lock().unwrap().values().any(|s| s.out) }).await;

    let sent = a.dm_send_text(peer.as_hex(), "to somebody never met", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"));
    assert!(a.pq.none_known(&peer, None).await.unwrap(), "the relays that count said there is no record");
    assert!(mute.load(SeqCst));
    a.shutdown().await;
}

/// A relay that refuses every question for key records at once
/// (`CLOSED blocked:`) and counts them by the author they name: one that
/// never gives a whole answer. (A relay that stalls a question holds the
/// next ones of the connection behind it, so it cannot count them.)
#[derive(Debug)]
struct Closed(Arc<std::sync::Mutex<HashMap<String, usize>>>);
impl nostr_sdk::local_relay::QueryPolicy for Closed {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let pq = filter.kinds.as_ref().is_some_and(|k| k.contains(&Kind::from(KIND_PQ_KEY)));
        if pq {
            for a in filter.authors.iter().flatten() {
                *self.0.lock().unwrap().entry(a.to_hex()).or_default() += 1;
            }
        }
        Box::pin(async move {
            if pq {
                nostr_sdk::local_relay::QueryPolicyResult::Reject { prefix: nostr::message::MachineReadablePrefix::Blocked, message: "kind not served".into() }
            } else {
                nostr_sdk::local_relay::QueryPolicyResult::Accept
            }
        })
    }
}

/// The notes of the channels (`pq_seal_key` with `wait`) keep their way
/// under NIP-44 when a relay gives no answer, and a row of them asks
/// such a relay once, not each: no question is put again while one to
/// the same relays went without a whole answer a moment ago. Before the
/// change every note to somebody new asked, and waited for, the relays
/// anew.
#[tokio::test]
async fn a_row_of_notes_asks_the_relays_that_do_not_answer_once() {
    let plain = messenger_testkit::local_relay().await;
    let plain_url = plain.url().await.as_str_without_trailing_slash().to_string();
    let asked: Arc<std::sync::Mutex<HashMap<String, usize>>> = Arc::default();
    let counter = asked.clone();
    let odd = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Closed(counter.clone()))).await;
    let odd_url = odd.url().await.as_str_without_trailing_slash().to_string();
    let (anna, carol, dora) = (Keys::generate(), Keys::generate(), Keys::generate());
    let (_dir, a) = on_with(&[&plain_url, &odd_url], &anna, false, true).await;
    // Not by the clock: a question left without a whole answer holds the
    // notes after it back for as long as the test says.
    a.pq.set_note_gap(Duration::MAX);
    until("anna has her key", || async { a.pq.own_key(&pk(&anna)).await.unwrap().is_some() }).await;
    let asked_of = |who: &Keys| asked.lock().unwrap().get(&who.public_key().to_hex()).copied().unwrap_or(0);

    assert_eq!(a.pq_seal_key(&pk(&carol), true).await.unwrap(), None, "under NIP-44, as before");
    assert_eq!(asked_of(&carol), 1, "the first note asked the relays");
    assert_eq!(a.pq_seal_key(&pk(&dora), true).await.unwrap(), None);
    assert_eq!(a.pq_seal_key(&pk(&carol), true).await.unwrap(), None);
    assert_eq!((asked_of(&carol), asked_of(&dora)), (1, 0), "the next notes asked the same relays again");
    assert!(a.pq.wanted.lock().unwrap().is_empty(), "a note leaves nobody wanted");
    // The gap over: the next note asks again.
    a.pq.set_note_gap(Duration::ZERO);
    assert_eq!(a.pq_seal_key(&pk(&dora), true).await.unwrap(), None);
    assert_eq!(asked_of(&dora), 1, "past the gap a note asks");
    a.pq.set_note_gap(Duration::MAX);
    // A message of a person is not a note: it asks whatever the gap, and is refused.
    friends(&a, &pk(&dora)).await;
    let refused = a.dm_send_text(pk(&dora).as_hex(), "a message asks", None).await;
    assert!(refused_as_unknown(&refused), "{refused:?}");
    assert!(asked_of(&dora) >= 2);
    a.shutdown().await;
}

/// Row 138, round 3: a note of a channel on a device that has not
/// learned the key record of its own account asks the relays about its
/// receiver all the same, and goes hybrid to the key one of them brings.
/// After round 2 such a device asked nothing (a message would be refused
/// anyway), and the note of a channel, which nothing refuses, left under
/// NIP-44 at once though a relay held the key.
#[tokio::test]
async fn a_note_of_a_channel_asks_for_the_key_of_its_receiver_on_a_device_that_knows_nothing_of_its_own() {
    let (_plain, plain_url, _odd, odd_url, mute) = two_relays(Mute).await;
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (me, peer) = (pk(&anna), pk(&vera));
    let her_key = fresh_key();
    put(&plain_url, &record(&vera, &content(&her_key, 1), 1_000)).await;
    mute.store(true, SeqCst);
    let (_dir, b) = new_device(&[&plain_url, &odd_url], &anna, Duration::from_millis(300)).await;
    let b = Arc::new(b);
    assert_eq!(b.pq.own_word(&me).await.unwrap(), OwnWord::Unknown, "one home relay says nothing of my record");

    assert_eq!(b.pq_seal_key(&peer, true).await.unwrap(), Some(her_key), "asked, and sealed to the key a relay brought");
    // What must not go under NIP-44 into the silence does not go to my
    // own account either while nothing is known of it.
    let ring = b.pq_keyring();
    let refused = ring.seal_key_by_word(&anna.public_key()).await;
    assert!(matches!(&refused, Err(messenger_giftwrap::SealError::NoWord(code)) if code == messenger_dm::OWN_KEY_UNKNOWN), "{refused:?}");
    b.shutdown().await;
}

/// Row 138, round 4: the wait after a «none» kept from a session before,
/// pinned. X was told that its account has no record; while X was
/// closed the account got its key on another device. X starts again and
/// its home relay is slow: it holds every answer about key records. A
/// message sent now is neither refused at once nor sent by the «none» of
/// before: it waits for the question about its account, one at a time
/// with the loop of the session and bounded by the patience of a
/// question. The relay is let go only once the send is at that
/// question; the answer names the key of the account, the peer is asked
/// about next, and the very send that waited goes under both seals.
///
/// Round 5: nothing but the answer of the relay ends the question here.
/// The patience of a question is set longer than this test waits for
/// anything ([`PqKeys::set_patience`]), and it is set before a question
/// can be put: the device starts behind a shut door, with no relay
/// connected, where nothing is asked. So too in the first session,
/// before its relay is added.
///
/// The flake of 2026-12-09 (`pq_own_key_unknown`): a question behind the
/// shut door that the loaded host took a second over, before the
/// patience was set, began a gap of a minute, and the send was refused
/// at once. No such question begins one now
/// (`a_question_no_relay_could_take_holds_back_no_question_after_the_relay_is_reached`).
/// The send is known to be at its question by its own count: the note
/// of presence to my devices asks the same at the start of the session.
#[tokio::test]
async fn a_send_after_a_kept_none_waits_for_the_answer_of_the_relay_and_goes_by_it() {
    let mute = Arc::new(AtomicBool::new(false));
    let flag = mute.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Mute(flag.clone()))).await;
    let direct = relay.url().await.as_str_without_trailing_slash().to_string();
    let door = Door::to(&direct).await;
    let url = door.url.clone();
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (me, peer) = (pk(&anna), pk(&vera));
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let config = || MessengerConfig::new(dir.path().join("messenger"));

    // The first session: the relay says that neither has a record.
    let x = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    x.pq.set_patience(Duration::from_secs(30 * WAIT_SECS));
    x.relays().add_user(&url, None).await.unwrap();
    x.servers_use_own().await.unwrap();
    x.identity().import_nsec(&anna.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(x.refresh_signer().await.unwrap());
    connected(&*x.relays().pool().await).await;
    friends(&x, &peer).await;
    let sent = x.dm_send_text(peer.as_hex(), "as an account without the layer", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"));
    assert_eq!(x.pq.own_fact(&me).await, OwnFact::None, "a whole «none»");
    // Out before the session ends: a row still queued would be due in the next session.
    until("the message of this session out", || async { !waits_for(&x, &peer).await }).await;
    x.shutdown().await;
    drop(x);

    // Both get their keys, and the relay holds its answers about keys.
    let (my_key, her_key) = (fresh_key(), fresh_key());
    put(&direct, &record(&anna, &content(&my_key, 1), 1_000)).await;
    put(&direct, &record(&vera, &content(&her_key, 1), 1_000)).await;
    let before = ids(&wraps_on(&direct, &peer).await);
    mute.store(true, SeqCst);

    // The session of the account starts with the runtime, behind the
    // shut door: no relay, no question. A question waits for its answer
    // for as long as it takes from here on; then the relay is reached,
    // and the message is sent at once.
    door.set_open(false);
    let x = Arc::new(MessengerRuntime::start(config(), secrets.clone()).await.unwrap());
    x.pq.set_patience(Duration::from_secs(30 * WAIT_SECS));
    x.refresh_signer().await.unwrap();
    assert_eq!(x.session_pubkey().await, Some(me.clone()));
    door.set_open(true);
    connected(&*x.relays().pool().await).await;
    assert!(x.pq.own_classical(&me).await, "what the session before was told is still kept");
    let waits = x.pq.own_waits.load(SeqCst);
    let sender = x.clone();
    let to = peer.clone();
    let send = tokio::spawn(async move { sender.dm_send_text(to.as_hex(), "after the word", None).await });
    until("the send is at the question about its account", || async { x.pq.own_waits.load(SeqCst) > waits || send.is_finished() }).await;
    assert!(!send.is_finished(), "the send did not wait for the relay");
    assert_eq!(messenger_store::messages::count_all(x.store()).await.unwrap(), 1, "the message of the session before, and nothing of this one yet");
    assert!(!waits_for(&x, &peer).await, "nothing for vera waits to leave");

    // The relay answers the question the send waits for.
    mute.store(false, SeqCst);
    let sent = send.await.unwrap().unwrap();
    assert_eq!(sent.seal.as_deref(), Some("hybrid"), "by the word of the relay, not by the «none» of before");
    assert_eq!(x.pq_key_of(&me).await.unwrap(), Some((my_key, 1)));
    until("the wrap on the relay", || async { !wraps_since(&direct, &peer, &before).await.is_empty() }).await;
    assert!(wraps_since(&direct, &peer, &before).await.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to vera under NIP-44");
    x.shutdown().await;
}

/// Row 138, round 4, found by the test above; round 5. The pool hears a
/// live subscription answered to its end at once, and the events it
/// brought before that wait for the ingress: a first meeting that took
/// the subscription for the word of the relays read a record on its way
/// through this device as «none», and the message left under NIP-44 (the
/// test above went classical four times in six). The subscription is
/// never the word about a peer, at the first meeting of a session or an
/// hour after a «none» of it. Here the peer has no record, so what is
/// counted is the question: the first meeting of a session asks, though
/// the subscription names the peer and the relay answered it; within
/// the hour the word of that question stands and nothing is asked; an
/// hour later the relays are asked again.
#[tokio::test]
async fn the_live_subscription_is_never_the_word_of_the_relays_about_a_peer() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (me, peer) = (pk(&anna), pk(&vera));
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let config = || MessengerConfig::new(dir.path().join("messenger"));

    // A session before: a chat with vera, so that the next one follows
    // her key record from its start.
    let x = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    x.relays().add_user(&url, None).await.unwrap();
    x.servers_use_own().await.unwrap();
    x.identity().import_nsec(&anna.secret_key().to_bech32().unwrap()).await.unwrap();
    assert!(x.refresh_signer().await.unwrap());
    connected(&*x.relays().pool().await).await;
    friends(&x, &peer).await;
    x.dm_send_text(peer.as_hex(), "hello", None).await.unwrap();
    x.shutdown().await;
    drop(x);

    let x = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    x.refresh_signer().await.unwrap();
    connected(&*x.relays().pool().await).await;
    until("the subscription names vera and the relay answered it", || x.pq.answered(&peer, None)).await;
    until("the relay answered about my own record", || async { x.pq.own_word(&me).await.unwrap() == OwnWord::NoRecord }).await;
    let slot = PqKeys::lookup_slot(&peer, None);
    assert!(!x.pq.none.lock().unwrap().contains_key(&slot), "no question about vera in this session yet");

    // The counter of the questions is the session's: the questions about
    // my own record and of the loop behind count there too. So a question
    // about vera is «more than before», and «no question about her» is
    // read off her own slot: a whole answer renews the time of her
    // «none», and nothing else writes it.
    let made = x.pq.questions.load(SeqCst);
    assert!(matches!(x.pq.meet(&peer, None, &me).await.unwrap(), Met::NoRecord));
    assert!(x.pq.questions.load(SeqCst) > made, "the relays are asked: what the subscription brought may not be applied yet");
    assert!(x.pq.none.lock().unwrap().contains_key(&slot), "and the question was about her");
    let said = now() - ASK_GAP_SECS / 2;
    x.pq.none.lock().unwrap().insert(slot.clone(), said);
    assert!(matches!(x.pq.meet(&peer, None, &me).await.unwrap(), Met::NoRecord));
    assert_eq!(x.pq.none.lock().unwrap().get(&slot).copied(), Some(said), "within the hour the word of that question stands: nobody asked about her");
    // An hour later: the word of this session is too old to stand by
    // itself, and the subscription, answered all along, does not stand
    // for it.
    x.pq.none.lock().unwrap().insert(slot.clone(), now() - ASK_GAP_SECS - 1);
    assert!(x.pq.answered(&peer, None).await);
    let made = x.pq.questions.load(SeqCst);
    assert!(matches!(x.pq.meet(&peer, None, &me).await.unwrap(), Met::NoRecord));
    assert!(x.pq.questions.load(SeqCst) > made, "the relays are asked again");
    assert!(x.pq.none.lock().unwrap().get(&slot).is_some_and(|at| *at >= now() - ASK_GAP_SECS), "and their whole answer is what renews the word");
    x.shutdown().await;
}

/// The flake of
/// `a_send_after_a_kept_none_waits_for_the_answer_of_the_relay_and_goes_by_it`
/// under load (2026-12-09). A question about the record of my account
/// that no relay could take — none was connected yet — waited for no
/// relay, however long the device took over it, and starts no gap.
/// Before, one that took half its patience (a slow device, a stall at
/// the start of a session) held every question about the account back
/// for [`OWN_ASK_GAP`]: once the relay was reached, the loop did not
/// ask, and a message was refused at once with `pq_own_key_unknown`
/// though the relay would have answered. A patience of nothing stands
/// for the slow device without a clock: any question took half of it.
/// The relay answers a question about one record and refuses the live
/// subscriptions, so the record of the account comes only by a
/// question.
#[tokio::test]
async fn a_question_no_relay_could_take_holds_back_no_question_after_the_relay_is_reached() {
    let on = Arc::new(AtomicBool::new(true));
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(LiveRefused(on.clone()))
    })
    .await;
    let direct = relay
        .url()
        .await
        .as_str_without_trailing_slash()
        .to_string();
    let door = Door::to(&direct).await;
    let (anna, vera) = (Keys::generate(), Keys::generate());
    let (me, peer) = (pk(&anna), pk(&vera));
    let (my_key, her_key) = (fresh_key(), fresh_key());
    put(&direct, &record(&anna, &content(&my_key, 1), 1_000)).await;
    put(&direct, &record(&vera, &content(&her_key, 1), 1_000)).await;

    door.set_open(false);
    let dir = tempfile::tempdir().unwrap();
    let x = MessengerRuntime::start(
        MessengerConfig::new(dir.path().join("messenger")),
        Arc::new(MemorySecretStore::unlocked()),
    )
    .await
    .unwrap();
    x.pq.set_patience(Duration::ZERO);
    // A gap begun here would outlast the test.
    x.pq.set_gaps(
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
    );
    x.relays().add_user(&door.url, None).await.unwrap();
    x.servers_use_own().await.unwrap();
    x.identity()
        .import_nsec(&anna.secret_key().to_bech32().unwrap())
        .await
        .unwrap();
    assert!(x.refresh_signer().await.unwrap());
    friends(&x, &peer).await;
    let refused = x
        .dm_send_text(peer.as_hex(), "before the relay", None)
        .await;
    assert!(
        refused_as_own_unknown(&refused),
        "no relay to ask: {refused:?}"
    );

    x.pq.set_patience(Duration::from_secs(30 * WAIT_SECS));
    door.set_open(true);
    connected(&*x.relays().pool().await).await;
    let sent = x
        .dm_send_text(peer.as_hex(), "after the relay", None)
        .await
        .unwrap();
    assert_eq!(
        sent.seal.as_deref(),
        Some("hybrid"),
        "the relay was asked about my account, and brought its record"
    );
    assert_eq!(x.pq_key_of(&me).await.unwrap(), Some((my_key, 1)));
    x.shutdown().await;
}

/// Refuses (`CLOSED blocked:`) every live question for key records —
/// one without a `limit`, as the subscriptions of the session are —
/// while `on`: the relay has not answered a subscription sent to it
/// again. A question for one record (`limit` 1) is answered.
#[derive(Debug)]
struct LiveRefused(Arc<AtomicBool>);
impl nostr_sdk::local_relay::QueryPolicy for LiveRefused {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let live = filter.kinds.as_ref().is_some_and(|k| k.contains(&Kind::from(KIND_PQ_KEY))) && filter.limit.is_none();
        let refuse = live && self.0.load(SeqCst);
        Box::pin(async move {
            if refuse {
                nostr_sdk::local_relay::QueryPolicyResult::Reject { prefix: nostr::message::MachineReadablePrefix::Blocked, message: "not now".into() }
            } else {
                nostr_sdk::local_relay::QueryPolicyResult::Accept
            }
        })
    }
}

/// Row 138, round 5: a contact gets its key while this device sleeps.
/// The relay said that bob has no record, to a question of this
/// session, and answered the live subscription that names him. The link
/// falls; bob turns the protection on; more than an hour passes; the
/// link is back. The pool still keeps the end the relay said to the
/// subscription before the link fell, and the relay has answered
/// nothing sent to it again: a meeting that took the subscription for
/// the word renewed «none» by itself and the message left under NIP-44
/// to a peer who has a key. Only a whole answer to a question renews
/// «none»: the relay is asked, brings the record, and the message goes
/// under both seals.
#[tokio::test]
async fn a_none_older_than_its_hour_is_asked_again_after_the_link_fell_and_came_back() {
    let on = Arc::new(AtomicBool::new(false));
    let flag = on.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(LiveRefused(flag.clone()))).await;
    let direct = relay.url().await.as_str_without_trailing_slash().to_string();
    let door = Door::to(&direct).await;
    let dir = tempfile::tempdir().unwrap();
    let x = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    crate::testing::log_in_protected(&x, &[&door.url]).await;
    connected(&*x.relays().pool().await).await;
    let bob = Keys::generate();
    let peer = pk(&bob);
    friends(&x, &peer).await;

    let sent = x.dm_send_text(peer.as_hex(), "before the night", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"), "the relay said that bob has no record");
    until("the live subscription names bob and the relay answered it", || x.pq.answered(&peer, None)).await;

    door.set_open(false);
    door.cut();
    until("the link fell", || async { x.relays().pool().await.status().await.relays.iter().all(|r| r.state != RelayState::Connected) }).await;
    let her_key = fresh_key();
    put(&direct, &record(&bob, &content(&her_key, 1), 1_000)).await;
    let slot = PqKeys::lookup_slot(&peer, None);
    x.pq.none.lock().unwrap().insert(slot, now() - ASK_GAP_SECS - 1);
    let before = ids(&wraps_on(&direct, &peer).await);
    on.store(true, SeqCst);
    door.set_open(true);
    connected(&*x.relays().pool().await).await;
    assert!(x.pq.answered(&peer, None).await, "the end the relay said before the link fell is still kept");
    assert!(x.pq_key_of(&peer).await.unwrap().is_none(), "and nothing brought the record of bob yet");

    let sent = x.dm_send_text(peer.as_hex(), "after the night", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("hybrid"), "the relay was asked, and brought the record");
    assert_eq!(x.pq_key_of(&peer).await.unwrap(), Some((her_key, 1)));
    until("the wrap on the relay", || async { !wraps_since(&direct, &peer, &before).await.is_empty() }).await;
    assert!(wraps_since(&direct, &peer, &before).await.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to bob under NIP-44");
    x.shutdown().await;
}

/// Row 138, round 6: a «none» older than its hour is no word. The relay
/// said that bob has no record, and by that word a message and a note
/// of a channel went under NIP-44. More than an hour passes, the link
/// falls, bob turns the protection on, and the link is back to a relay
/// that holds every answer about key records. The question put now gets
/// no answer, and the «none» of before — in this session and as kept —
/// stood for a day: the message left under NIP-44 to a peer who has a
/// key, because a relay was silent. Now both are refused
/// (`pq_peer_key_unknown`), nothing is kept and nothing waits to leave,
/// the loop asks behind; the relay answers, the page is told, and both
/// go under both seals.
#[tokio::test]
async fn a_none_older_than_its_hour_is_no_word_while_the_relays_are_silent() {
    let mute = Arc::new(AtomicBool::new(false));
    let flag = mute.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Mute(flag.clone()))).await;
    let direct = relay.url().await.as_str_without_trailing_slash().to_string();
    let door = Door::to(&direct).await;
    let dir = tempfile::tempdir().unwrap();
    let a = Arc::new(MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap());
    crate::testing::log_in_protected(&a, &[&door.url]).await;
    connected(&*a.relays().pool().await).await;
    a.pq.set_word_gaps(Duration::from_millis(100), Duration::from_millis(300), Duration::from_millis(600));
    let bob = Keys::generate();
    let peer = pk(&bob);
    friends(&a, &peer).await;
    let ring = a.pq_keyring();

    // Within the hour of the word of the relay.
    let sent = a.dm_send_text(peer.as_hex(), "before the night", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"), "the relay said that bob has no record");
    assert_eq!(ring.seal_key_by_word(&bob.public_key()).await.unwrap(), None, "a note of a channel goes by the same word");
    let again = a.dm_send_text(peer.as_hex(), "and once more", None).await.unwrap();
    assert_eq!(again.seal.as_deref(), Some("classical"));
    until("both wraps on the relay", || async { wraps_on(&direct, &peer).await.len() >= 2 }).await;
    // Their rows leave the outbox at the relay's OK, which may come after
    // the wraps are seen there: the cut must not leave one of them due.
    until("nothing before the night waits to leave", || async { !waits_for(&a, &peer).await }).await;

    // The link falls; bob turns the protection on; more than an hour
    // passes, for the word of this session and for the word kept.
    door.set_open(false);
    door.cut();
    until("the link fell", || async { a.relays().pool().await.status().await.relays.iter().all(|r| r.state != RelayState::Connected) }).await;
    let her_key = fresh_key();
    put(&direct, &record(&bob, &content(&her_key, 1), 1_000)).await;
    let slot = PqKeys::lookup_slot(&peer, None);
    let old = now() - ASK_GAP_SECS - 1;
    a.pq.none.lock().unwrap().insert(slot.clone(), old);
    settings::set(a.store(), &format!("{KEY_NONE}{slot}"), &old.to_string()).await.unwrap();
    let before = ids(&wraps_on(&direct, &peer).await);
    let kept = messenger_store::messages::count_all(a.store()).await.unwrap();
    // The link is back, to a relay that holds its answers about keys.
    mute.store(true, SeqCst);
    door.set_open(true);
    connected(&*a.relays().pool().await).await;
    let mut ui = a.ui_events();

    let made = a.pq.questions.load(SeqCst);
    let refused = a.dm_send_text(peer.as_hex(), "after the night", None).await;
    assert!(refused_as_unknown(&refused), "{refused:?}");
    assert!(a.pq.questions.load(SeqCst) > made, "the relay was asked");
    assert_eq!(messenger_store::messages::count_all(a.store()).await.unwrap(), kept, "nothing of it is kept");
    assert!(!waits_for(&a, &peer).await, "nothing for bob waits to leave");
    let refused = ring.seal_key_by_word(&bob.public_key()).await;
    assert!(matches!(&refused, Err(messenger_giftwrap::SealError::NoWord(code)) if code == messenger_dm::PEER_KEY_UNKNOWN), "a note of a channel: {refused:?}");
    assert!(!a.pq.none_known(&peer, None).await.unwrap(), "a «none» older than its hour is no word");

    // The relay answers: the page is told, and both go under both seals.
    mute.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": peer.as_hex(), "key": true }));
    let sent = a.dm_send_text(peer.as_hex(), "after the night", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("hybrid"));
    assert_eq!(ring.seal_key_by_word(&bob.public_key()).await.unwrap(), Some(her_key));
    until("the wrap on the relay", || async { !wraps_since(&direct, &peer, &before).await.is_empty() }).await;
    assert!(wraps_since(&direct, &peer, &before).await.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to bob under NIP-44");
    a.shutdown().await;
}

/// Row 138, round 3: the handover of the keeper of a channel carries the
/// key of the keeper's state, so the key it is sealed to is asked by
/// the word of the relays (`PqKeyring::seal_key_by_word`): while a home
/// relay gives no answer about the next keeper's record there is no key
/// and no «none» either, and the wrap is refused (`SealError::NoWord` with the code of the
/// messages), where a wrap that takes what is held goes under NIP-44. The loop asks behind; once the relays
/// said that the account has no record, the answer is «none», by their
/// word. A key they bring is the answer at once.
#[tokio::test]
async fn the_key_of_a_handover_is_not_none_because_a_relay_was_silent() {
    let (_plain, plain_url, _odd, odd_url, refusing) = two_relays(Refusing).await;
    let (anna, carol, vera) = (Keys::generate(), Keys::generate(), Keys::generate());
    let her_key = fresh_key();
    put(&plain_url, &record(&vera, &content(&her_key, 1), 1_000)).await;
    refusing.store(true, SeqCst);
    let (_dir, a) = on_with(&[&plain_url, &odd_url], &anna, false, true).await;
    let a = Arc::new(a);
    a.pq.set_word_gaps(Duration::from_millis(100), Duration::from_millis(300), Duration::from_millis(600));
    until("anna has her key", || async { a.pq.own_key(&pk(&anna)).await.unwrap().is_some() }).await;
    let ring = a.pq_keyring();
    let mut ui = a.ui_events();

    assert_eq!(ring.seal_key_by_word(&vera.public_key()).await.unwrap(), Some(her_key), "a key a relay brings is the answer");
    assert_eq!(a.pq_seal_key(&pk(&carol), true).await.unwrap(), None, "a wrap that takes what the relays gave in its wait: no key");
    let refused = ring.seal_key_by_word(&carol.public_key()).await;
    assert!(matches!(&refused, Err(messenger_giftwrap::SealError::NoWord(code)) if code == messenger_dm::PEER_KEY_UNKNOWN), "{refused:?}");

    refusing.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": pk(&carol).as_hex(), "key": false }));
    assert_eq!(ring.seal_key_by_word(&carol.public_key()).await.unwrap(), None, "by the word of the relays");
    a.shutdown().await;
}

/// Row 138, round 2: an invitation to a group tells the name, the
/// picture and the relay of the group, so it goes by the same rule as a
/// message. While one home relay gives no answer about the key of the
/// guest the invitation is refused before it is kept; the loop asks
/// behind, the page is told, and the invitation then goes. Before the
/// change it left under NIP-44 at once (`Ask::Held`).
#[tokio::test]
async fn an_invitation_to_a_group_waits_for_the_word_of_the_relays() {
    let (_plain, plain_url, _odd, odd_url, refusing) = two_relays(Refusing).await;
    refusing.store(true, SeqCst);
    let (anna, carol) = (Keys::generate(), Keys::generate());
    let guest = pk(&carol);
    let (_dir, a) = on_with(&[&plain_url, &odd_url], &anna, false, true).await;
    a.pq.set_word_gaps(Duration::from_millis(100), Duration::from_millis(300), Duration::from_millis(600));
    until("anna has her key", || async { a.pq.own_key(&pk(&anna)).await.unwrap().is_some() }).await;
    let group = a.group_create(messenger_groups::GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    let mut ui = a.ui_events();

    let refused = a.group_invite(&group, guest.as_hex()).await;
    assert!(matches!(&refused, Err(MessengerError::Invalid(code)) if code == messenger_dm::PEER_KEY_UNKNOWN), "{refused:?}");
    assert!(a.group_invites("out").await.unwrap().is_empty(), "no invitation is kept");
    assert!(!waits_for(&a, &guest).await, "nothing for carol waits to leave");

    refusing.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": guest.as_hex(), "key": false }));
    a.group_invite(&group, guest.as_hex()).await.unwrap();
    assert_eq!(a.group_invites("out").await.unwrap().len(), 1);
    a.shutdown().await;
}
