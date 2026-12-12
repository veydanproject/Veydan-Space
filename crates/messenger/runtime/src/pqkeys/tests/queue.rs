// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A message that waits in the queue under NIP-44 leaves hybrid once the
//! key of its receiver is held (row 6 of the review of 2026-12-12;
//! `messenger_dm::DmService::reseal_queued` behind
//! `messenger_ingress::Reseal`): through the real outbox, the real
//! service of the chats and the directory of the runtime, on a local relay.

use super::*;
use messenger_giftwrap::is_hybrid;
use messenger_store::{messages as repo, outbox};

/// The message of the chat with `peer` whose text is `text`.
async fn message_of(rt: &MessengerRuntime, peer: &PubKey, text: &str) -> messenger_dm::MessageView {
    let chat = messenger_store::chats::dm_chat_id(peer.as_hex(), None);
    rt.dm().messages(&chat, None, 100).await.unwrap().into_iter().find(|m| m.text.as_deref() == Some(text)).expect("the message")
}

/// The id of the rumor the wrap `e` carries, opened with `keys` and `kem`.
fn rumor_of(keys: &Keys, kem: Option<&veydan_pq::KemSecret>, e: &Event) -> Option<String> {
    let mut rumor = messenger_giftwrap::open(keys, kem, e).ok()?.rumor;
    rumor.ensure_id();
    Some(rumor.id?.to_hex())
}

/// The event the row `local_id` of the outbox sends.
async fn queued_event(rt: &MessengerRuntime, local_id: &str) -> String {
    match outbox::get(rt.store(), local_id).await.unwrap().unwrap().outbound().unwrap() {
        Outbound::PublishToInbox { event, .. } | Outbound::PublishOwn { event } | Outbound::PublishScoped { event, .. } => event.id.as_hex().to_string(),
        other => panic!("not an event: {other:?}"),
    }
}

/// The case of the review: a message went under NIP-44 while boris had
/// no key, and its wrap reached the relay though the device took it for
/// failed (an answer that was lost); boris's key came; «Повторить»
/// (`MessengerRuntime::dm_retry`, what the command `messenger_dm_retry`
/// calls) sends the same message hybrid, and boris's device, which gets
/// both wraps, shows it once.
#[tokio::test]
async fn a_retry_after_the_key_came_leaves_hybrid_and_the_message_arrives_once() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, boris) = (Keys::generate(), Keys::generate());
    let (_a_dir, a) = device(&url, &anna.secret_key().to_bech32().unwrap()).await;
    a.identity().pq_create().await.unwrap();
    until("anna ready", || state_is(&a, PqState::Ready)).await;
    friends(&a, &pk(&boris)).await;
    let text = "while boris had no key";

    a.dm_send_text(pk(&boris).as_hex(), text, None).await.unwrap();
    until("the NIP-44 wrap on the relay", || async { !wraps_on(&url, &pk(&boris)).await.is_empty() }).await;
    let old = wraps_on(&url, &pk(&boris)).await;
    assert_eq!(old.len(), 1);
    assert!(!is_hybrid(&old[0].content), "boris has no key: NIP-44, as before");
    let sent = message_of(&a, &pk(&boris), text).await;
    assert_eq!(rumor_of(&boris, None, &old[0]).as_deref(), Some(sent.id.as_str()));
    let local = repo::get(a.store(), &sent.id).await.unwrap().unwrap().outbox_local_id.expect("queued");
    until("published", || async { outbox::get(a.store(), &local).await.unwrap().unwrap().state == "published" }).await;
    // The device took it for failed: the answer of the relay was lost.
    outbox::mark_abandoned(a.store(), &local, "expired: no relay accepted").await.unwrap();
    repo::set_status(a.store(), &sent.id, repo::STATUS_FAILED, Some("expired: no relay accepted")).await.unwrap();
    assert_eq!(a.dm().message(&sent.id).await.unwrap().unwrap().status, repo::STATUS_FAILED);

    // Boris's key comes: his record on the relay, brought to anna by the
    // subscription the first send opened.
    let bytes = [7u8; 32];
    let kem = AccountSecret::from_bytes(bytes).kem();
    put(&url, &record(&boris, &content(kem.public_key(), 1), SystemClock.now().secs() as u64)).await;
    until("anna holds the key of boris", || async { a.pq_key_of(&pk(&boris)).await.unwrap().is_some() }).await;

    a.dm_retry(&sent.id).await.unwrap();
    until("the hybrid wrap on the relay", || async { wraps_on(&url, &pk(&boris)).await.len() == 2 }).await;
    let new: Vec<Event> = wraps_since(&url, &pk(&boris), &ids(&old)).await;
    assert_eq!(new.len(), 1);
    assert!(is_hybrid(&new[0].content));
    assert!(messenger_giftwrap::open(&boris, None, &new[0]).is_err(), "not with the nsec alone");
    assert_eq!(rumor_of(&boris, Some(&kem), &new[0]).as_deref(), Some(sent.id.as_str()), "the very message");
    until("sent", || async { a.dm().message(&sent.id).await.unwrap().unwrap().status == repo::STATUS_SENT }).await;
    // The row of the outbox and the message name the new wrap from now on.
    assert_eq!(queued_event(&a, &local).await, new[0].id.to_hex());
    assert_eq!(repo::get(a.store(), &sent.id).await.unwrap().unwrap().wire_id.as_deref(), Some(new[0].id.to_hex().as_str()));

    // Boris's device gets both wraps and shows one message.
    let (_b_dir, b) = device_with_secret(&url, &boris.secret_key().to_bech32().unwrap(), bytes, 1).await;
    let both: Vec<EventId> = [&old[0], &new[0]].iter().map(|e| EventId::parse(&e.id.to_hex()).unwrap()).collect();
    taken(&b, &both).await;
    until("boris reads it", || async { texts(&b, &pk(&anna)).await == vec![text.to_string()] }).await;
    assert_eq!(texts(&b, &pk(&anna)).await, vec![text.to_string()], "once");
    assert_eq!(b.dm().message(&sent.id).await.unwrap().unwrap().seal.as_deref(), Some("classical"), "its words went under NIP-44 too");
    a.shutdown().await;
    b.shutdown().await;
}

/// No «Повторить»: a message queued under NIP-44 while the device was
/// offline leaves hybrid when the network is back, if the key of its
/// receiver came meanwhile — and no NIP-44 wrap of it ever leaves.
#[tokio::test]
async fn a_message_queued_offline_leaves_hybrid_once_the_key_is_held() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, boris) = (Keys::generate(), Keys::generate());
    let (_a_dir, a) = device(&url, &anna.secret_key().to_bech32().unwrap()).await;
    a.identity().pq_create().await.unwrap();
    until("anna ready", || state_is(&a, PqState::Ready)).await;
    friends(&a, &pk(&boris)).await;
    // The relays said boris has no record: the first message goes under NIP-44.
    a.dm_send_text(pk(&boris).as_hex(), "first", None).await.unwrap();
    until("the first on the relay", || async { !wraps_on(&url, &pk(&boris)).await.is_empty() }).await;
    let before = ids(&wraps_on(&url, &pk(&boris)).await);

    // Offline: within the hour of that word the next one is sealed under
    // NIP-44 too, and waits in the queue.
    a.relays().set_silent(true).await.unwrap();
    let text = "written offline";
    a.dm_send_text(pk(&boris).as_hex(), text, None).await.unwrap();
    let queued = message_of(&a, &pk(&boris), text).await;
    let local = repo::get(a.store(), &queued.id).await.unwrap().unwrap().outbox_local_id.expect("queued");
    until("tried and failed", || async { outbox::get(a.store(), &local).await.unwrap().unwrap().attempts >= 1 }).await;
    let first_event = queued_event(&a, &local).await;

    // The record of boris comes (as any relay brings it).
    let kem = AccountSecret::from_bytes([9u8; 32]).kem();
    heard(&a, &record(&boris, &content(kem.public_key(), 1), SystemClock.now().secs() as u64)).await;
    until("anna holds the key of boris", || async { a.pq_key_of(&pk(&boris)).await.unwrap().is_some() }).await;

    // Back online: the queue sends it, sealed anew.
    a.relays().set_silent(false).await.unwrap();
    a.outbox.kick();
    until_within(90, "the message on the relay", || async {
        wraps_since(&url, &pk(&boris), &before).await.iter().any(|e| rumor_of(&boris, Some(&kem), e).as_deref() == Some(queued.id.as_str()))
    })
    .await;
    for e in wraps_since(&url, &pk(&boris), &before).await {
        assert!(is_hybrid(&e.content), "nothing to boris under NIP-44 since his key came");
    }
    assert_ne!(queued_event(&a, &local).await, first_event, "the row holds the new wrap");
    until("sent", || async { a.dm().message(&queued.id).await.unwrap().unwrap().status == repo::STATUS_SENT }).await;
    a.shutdown().await;
}
