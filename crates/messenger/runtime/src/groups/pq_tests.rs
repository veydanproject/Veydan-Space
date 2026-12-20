// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The post-quantum care of a private group through the whole runtime,
//! on a local relay: the key records of the members are found (looked
//! for when a key is sealed, followed by a subscription afterwards), the
//! mark «группа защищена» starts with the second holder, is the same on
//! every device, goes off when a member without a key comes in, and
//! comes back by the owner's device alone once that member has one; the
//! notes that carry the keys travel in hybrid wraps, which a second
//! device without the secret of the account keeps until it is confirmed.
//! The rules themselves are tested in `messenger-groups`
//! (`scenarios::pq`).

use crate::pqkeys::PqState;
use crate::MessengerRuntime;
use messenger_core::traits::RelayState;
use messenger_core::{MessengerConfig, PubKey, Transport};
use messenger_groups::{GroupKind, GroupPq, GroupPqView, UI_EVENT_GROUP_PQ};
use messenger_testkit::MemorySecretStore;
use nostr::key::Keys;
use nostr::prelude::ToBech32;
use std::sync::Arc;
use std::time::Duration;

macro_rules! until {
    ($what:expr, $check:expr) => {{
        let mut held = false;
        for _ in 0..400 {
            if $check {
                held = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(held, "{}", $what);
    }};
}

/// A device of a new account on the relay `url`, its session running.
async fn device(url: &str) -> (tempfile::TempDir, MessengerRuntime, PubKey) {
    device_of(url, &Keys::generate().secret_key().to_bech32().unwrap()).await
}

/// A device of the account `nsec` on the relay `url`, its session running.
async fn device_of(url: &str, nsec: &str) -> (tempfile::TempDir, MessengerRuntime, PubKey) {
    let (dir, rt, me, _) = device_in(url, nsec).await;
    (dir, rt, me)
}

/// [`device_of`] with the box of its secrets, to spoil.
async fn device_in(
    url: &str,
    nsec: &str,
) -> (
    tempfile::TempDir,
    MessengerRuntime,
    PubKey,
    Arc<MemorySecretStore>,
) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemorySecretStore::unlocked());
    let rt = MessengerRuntime::start(
        MessengerConfig::new(dir.path().join("messenger")),
        store.clone(),
    )
    .await
    .unwrap();
    rt.relays().add_user(url, None).await.unwrap();
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(nsec).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let pool = rt.relays().pool().await;
    until!("the local relay is reached", pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected));
    let me = rt.session_pubkey().await.unwrap();
    (dir, rt, me, store)
}

async fn view(rt: &MessengerRuntime, group: &str) -> Option<GroupPqView> {
    rt.group_pq_state(group).await.ok()
}

async fn protected(rt: &MessengerRuntime, group: &str) -> bool {
    view(rt, group).await.is_some_and(|v| v.applies && v.protected && v.missing.is_empty())
}

/// `manager` invites `guest`, who accepts and is in.
async fn bring(manager: &MessengerRuntime, guest: &MessengerRuntime, guest_pk: &PubKey, group: &str) {
    manager.group_invite(group, guest_pk.as_hex()).await.unwrap();
    until!("the invitation arrived", !guest.group_invites("in").await.unwrap().is_empty());
    let invite = guest.group_invites("in").await.unwrap().remove(0);
    guest.group_answer_invite(&invite.invite_id, true).await.unwrap();
    until!("the guest is in", guest.group_get(group).await.is_ok_and(|v| v.membership == "joined"));
}

async fn texts(rt: &MessengerRuntime, group: &str) -> Vec<String> {
    rt.dm().messages(&format!("group:{group}"), None, 100).await.unwrap().into_iter().filter(|m| m.content_type == "text").filter_map(|m| m.text).collect()
}

#[tokio::test]
async fn a_private_group_is_protected_from_its_second_holder_on_every_device_goes_unprotected_with_a_member_without_a_key_and_back_once_they_have_one() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_a, alice, _alice_pk) = device(&url).await;
    let (_b, bob, bob_pk) = device(&url).await;
    let (_c, carol, carol_pk) = device(&url).await;
    for rt in [&alice, &bob] {
        rt.identity().pq_create().await.unwrap();
    }
    for rt in [&alice, &bob] {
        until!("the key record is on the relay", rt.pq_state().await.unwrap() == PqState::Ready);
    }

    // A group of one: nothing to show of it.
    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    assert!(view(&alice, &g).await.is_some_and(|v| !v.applies && !v.protected), "{:?}", view(&alice, &g).await);
    // Bob comes in. His key record is heard by the subscription of the
    // members' keys, and alice's device brings the key that protects the
    // group by itself; his device says so once it has it.
    bring(&alice, &bob, &bob_pk, &g).await;
    until!("alice's device says protected", protected(&alice, &g).await);
    until!("bob's device says protected", protected(&bob, &g).await);
    alice.group_send_text(&g, "between us", None).await.unwrap();
    until!("bob reads", texts(&bob, &g).await.contains(&"between us".to_string()));

    // Carol has no key: her admission brings a new key in mixed
    // envelopes, and the mark goes off on every device, naming her.
    let mut told = alice.ui_events();
    bring(&alice, &carol, &carol_pk, &g).await;
    let waits_for_carol = |v: Option<GroupPqView>| v.is_some_and(|v| v.applies && !v.protected && v.missing == vec![carol_pk.as_hex().to_string()]);
    until!("alice's device says unprotected", waits_for_carol(view(&alice, &g).await));
    until!("bob's device says unprotected", waits_for_carol(view(&bob, &g).await));
    until!("carol's device says unprotected", view(&carol, &g).await.is_some_and(|v| v.applies && !v.protected));
    let mut said = Vec::new();
    while let Ok(ev) = told.try_recv() {
        if ev.name == UI_EVENT_GROUP_PQ {
            said.push(ev.payload["protected"].as_bool().unwrap());
        }
    }
    assert!(said.contains(&false), "the page of the owner was told: {said:?}");
    alice.group_send_text(&g, "welcome", None).await.unwrap();
    until!("carol reads what is said with her in", texts(&carol, &g).await.contains(&"welcome".to_string()));
    assert!(!texts(&carol, &g).await.contains(&"between us".to_string()), "the protected key was not in her welcome");

    // She turns the protection on: the owner's device hears of her record
    // by its subscription and brings a key for the three by itself.
    carol.identity().pq_create().await.unwrap();
    until!("carol's record is on the relay", carol.pq_state().await.unwrap() == PqState::Ready);
    for (who, rt) in [("alice", &alice), ("bob", &bob), ("carol", &carol)] {
        until!(format!("{who}'s device says protected again"), protected(rt, &g).await);
    }
    carol.group_send_text(&g, "protected again", None).await.unwrap();
    for rt in [&alice, &bob] {
        until!("the others read her", texts(rt, &g).await.contains(&"protected again".to_string()));
    }
    for rt in [alice, bob, carol] {
        rt.shutdown().await;
    }
}

/// The keys of a protected group reach a newcomer in hybrid wraps: a
/// second device of his account, which has no secret yet, opens none of
/// them, knows no group and keeps them (`msg_pq_pending`); confirmed, it
/// takes the group and its keys from what waited.
#[tokio::test]
async fn the_wraps_that_bring_a_protected_group_wait_on_a_device_without_the_secret_and_bring_it_once_the_secret_is_installed() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_a, alice, _alice_pk) = device(&url).await;
    let (_c, carol, carol_pk) = device(&url).await;
    let bob_nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let (_b, bob, bob_pk) = device_of(&url, &bob_nsec).await;
    for rt in [&alice, &carol, &bob] {
        rt.identity().pq_create().await.unwrap();
    }
    for rt in [&alice, &carol, &bob] {
        until!("the key record is on the relay", rt.pq_state().await.unwrap() == PqState::Ready);
    }
    // Bob's second device: the account has a key, this device no secret.
    let (_b2, bob2, _) = device_of(&url, &bob_nsec).await;
    until!("the second device is to be confirmed", bob2.pq_state().await.unwrap() == PqState::NeedsConfirm { record_gen: 1 });
    // What the groups hear of it: only a device whose secret is the
    // account's asks for a protected key (`GroupPq::ready`).
    let ready = |rt: &MessengerRuntime| crate::groups::GroupPqBridge::new(rt.pq.clone(), rt.identity.clone());
    assert!(ready(&bob).ready(&bob_pk).await);
    assert!(!ready(&bob2).ready(&bob_pk).await);

    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    bring(&alice, &carol, &carol_pk, &g).await;
    until!("the group is protected", protected(&alice, &g).await && protected(&carol, &g).await);
    alice.group_send_text(&g, "protected words", None).await.unwrap();

    // Bob is let in: his first device takes the group and its protected
    // key from the welcome and reads; the second has only wraps it cannot
    // open.
    bring(&alice, &bob, &bob_pk, &g).await;
    until!("bob's device says protected", protected(&bob, &g).await);
    until!("bob reads what was said under the protected key", texts(&bob, &g).await.contains(&"protected words".to_string()));
    until!("the wraps wait on the second device", bob2.pq_pending().await.unwrap() > 0);
    assert!(bob2.group_get(&g).await.is_err(), "the second device knows no group: it opened no wrap of it");

    // Confirmed by the first: what waited opens, and the group is there.
    let secret = bob.identity().pq().await.unwrap().unwrap().secret.to_bytes();
    bob2.identity().pq_install(*secret, 1).await.unwrap();
    until!("the second device is ready", bob2.pq_state().await.unwrap() == PqState::Ready);
    assert!(ready(&bob2).ready(&bob_pk).await);
    until!("the second device is in the group", bob2.group_get(&g).await.is_ok_and(|v| v.membership == "joined"));
    until!("nothing waits on it", bob2.pq_pending().await.unwrap() == 0);
    until!("it says protected", protected(&bob2, &g).await);
    until!("and reads", texts(&bob2, &g).await.contains(&"protected words".to_string()));
    for rt in [alice, carol, bob, bob2] {
        rt.shutdown().await;
    }
}

/// The secret of a member's device stored but no longer readable (the box
/// does not decrypt it: «no secret» to the groups, row 151 of
/// internal/pq-plan.md): the envelope of a new key sealed to it is kept,
/// waiting for the secret; the secret written again over it moves the
/// change the runtime watches, and the kept envelope opens through the
/// real bridge — the key is taken and what was said under it is read.
#[tokio::test]
async fn an_envelope_kept_while_the_secret_did_not_read_opens_once_the_secret_is_written_again() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay
        .url()
        .await
        .as_str_without_trailing_slash()
        .to_string();
    let (_a, alice, _alice_pk) = device(&url).await;
    let (_b, bob, bob_pk, bob_box) =
        device_in(&url, &Keys::generate().secret_key().to_bech32().unwrap()).await;
    for rt in [&alice, &bob] {
        rt.identity().pq_create().await.unwrap();
    }
    for rt in [&alice, &bob] {
        until!(
            "the key record is on the relay",
            rt.pq_state().await.unwrap() == PqState::Ready
        );
    }
    let g = alice
        .group_create(GroupKind::Private, "Team", "", true, None)
        .await
        .unwrap()
        .id;
    bring(&alice, &bob, &bob_pk, &g).await;
    until!(
        "the group is protected",
        protected(&alice, &g).await && protected(&bob, &g).await
    );

    let secret = bob.identity().pq().await.unwrap().unwrap();
    bob_box.spoil(messenger_identity::PQ_SECRET_REF);
    alice
        .group_act(&g, messenger_groups::OpBody::RotateKey)
        .await
        .unwrap();
    alice
        .group_send_text(&g, "under the new key", None)
        .await
        .unwrap();
    until!(
        "the envelope of the new key waits for the secret",
        view(&bob, &g).await.is_some_and(|v| v.waits_for_secret)
    );
    assert!(!texts(&bob, &g)
        .await
        .contains(&"under the new key".to_string()));

    bob.identity()
        .pq_install_over_unreadable(*secret.secret.to_bytes(), secret.generation)
        .await
        .unwrap();
    until!(
        "the kept envelope opened",
        view(&bob, &g).await.is_some_and(|v| !v.waits_for_secret)
    );
    until!(
        "bob reads what was said under the new key",
        texts(&bob, &g)
            .await
            .contains(&"under the new key".to_string())
    );
    for rt in [alice, bob] {
        rt.shutdown().await;
    }
}

/// The review of the branch, F1: an acceptance whose admission was put
/// off out of the gate and lost with the process is honoured by the next
/// start of the runtime, once its session has a signer and the groups
/// caught up; an acceptance that was not put off is not swept.
#[tokio::test]
async fn an_acceptance_put_off_and_lost_is_honoured_when_the_runtime_starts_again() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let config = || MessengerConfig::new(dir.path().join("messenger"));
    let nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let alice = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    alice.relays().add_user(&url, None).await.unwrap();
    alice.servers_use_own().await.unwrap();
    alice.identity().import_nsec(&nsec).await.unwrap();
    assert!(alice.refresh_signer().await.unwrap());
    let (carol, dave) = (Keys::generate(), Keys::generate());
    let pk = |k: &Keys| PubKey::parse(&k.public_key().to_hex()).unwrap();
    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    // Both accepted; only carol's admission was put off (and lost).
    for who in [&carol, &dave] {
        let invite = alice.group_invite(&g, pk(who).as_hex()).await.unwrap();
        messenger_store::groups::set_invite_status(alice.store(), &invite.invite_id, "accepted").await.unwrap();
    }
    let mark = messenger_groups::service::GroupService::put_off_mark(&g, &pk(&carol));
    messenger_store::settings::set(alice.store(), &mark, "1").await.unwrap();
    alice.shutdown().await;
    drop(alice);

    let alice = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    let members = || async { alice.group_get(&g).await.map(|v| v.members.into_iter().map(|m| m.pubkey).collect::<Vec<_>>()).unwrap_or_default() };
    until!("carol is let in", members().await.contains(&pk(&carol).as_hex().to_string()));
    assert!(!members().await.contains(&pk(&dave).as_hex().to_string()), "what was not put off is not swept");
    until!("the mark is taken off", messenger_store::settings::get(alice.store(), &mark).await.unwrap().is_none());
    alice.shutdown().await;
}

/// The second re-review of the branch, 1: an acceptance put off and lost
/// in a protected group, of somebody who has a key record, is honoured at
/// the next start with the key of the group kept, also when the relay is
/// out of reach as the runtime starts: the sweep waits for the history of
/// the group and looks for the key first; it never lets in «without a key»
/// because nothing was connected yet.
#[tokio::test]
async fn an_acceptance_put_off_and_lost_keeps_the_protected_key_when_the_runtime_starts_again() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&url).await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let config = || MessengerConfig::new(dir.path().join("messenger"));
    let nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let alice = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    alice.relays().add_user(&door.url, None).await.unwrap();
    alice.servers_use_own().await.unwrap();
    alice.identity().import_nsec(&nsec).await.unwrap();
    assert!(alice.refresh_signer().await.unwrap());
    let pool = alice.relays().pool().await;
    until!("the relay is reached", pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected));
    drop(pool);
    // Everybody on the same address of the relay: the group names it.
    let (_b, bob, bob_pk) = device(&door.url).await;
    let (_c, carol, carol_pk) = device(&door.url).await;
    for rt in [&alice, &bob, &carol] {
        rt.identity().pq_create().await.unwrap();
    }
    for rt in [&alice, &bob, &carol] {
        until!("the key record is on the relay", rt.pq_state().await.unwrap() == PqState::Ready);
    }
    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    bring(&alice, &bob, &bob_pk, &g).await;
    until!("the group is protected", protected(&alice, &g).await);
    let key = alice.group_get(&g).await.unwrap().key.unwrap().id;
    let invite = alice.group_invite(&g, carol_pk.as_hex()).await.unwrap();
    messenger_store::groups::set_invite_status(alice.store(), &invite.invite_id, "accepted").await.unwrap();
    let mark = messenger_groups::service::GroupService::put_off_mark(&g, &carol_pk);
    messenger_store::settings::set(alice.store(), &mark, &invite.invite_id).await.unwrap();
    alice.shutdown().await;
    drop(alice);
    // What alice's device learnt of carol's key is gone, and the relay is
    // out of reach as it starts again.
    {
        let store = messenger_store::Store::open(&config()).await.unwrap();
        sqlx::query("DELETE FROM msg_pq_keys WHERE pubkey = ?").bind(carol_pk.as_hex()).execute(store.pool()).await.unwrap();
        store.pool().close().await;
    }
    door.set_open(false);
    let alice = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    until!("the device tried the relay", door.refused() > 0);
    door.set_open(true);
    let members = || async { alice.group_get(&g).await.map(|v| v.members.into_iter().map(|m| m.pubkey).collect::<Vec<_>>()).unwrap_or_default() };
    until!("carol is let in", members().await.contains(&carol_pk.as_hex().to_string()));
    assert_eq!(alice.group_get(&g).await.unwrap().key.unwrap().id, key, "no new key in mixed envelopes");
    until!("the mark is taken off", messenger_store::settings::get(alice.store(), &mark).await.unwrap().is_none());
    for rt in [alice, bob, carol] {
        rt.shutdown().await;
    }
}

/// Row 138 of §11 of internal/pq-plan.md, round 5. The pool hears a
/// live subscription of key records answered to its end at once, and
/// what it brought waits for the ingress: for those moments the device
/// holds no key of a member whose record has just come, and the look
/// for the keys of the members took the answered subscription for the
/// answer — a classical envelope for that member, and a protected group
/// came out with a key in mixed envelopes. The moment itself cannot be
/// held open from a test, so the state it leaves is made as it is: the
/// live subscription names carol (a contact of the owner) and the relay
/// answered it, the relay holds her record, and this device holds no key
/// of hers (her row is taken away once all the relay had sent is in:
/// what it sent after, the record dave makes then, is in). The owner
/// removes bob, which brings a new key for herself and carol: carol is
/// looked for on the relay, the key goes to her in a hybrid envelope and
/// the group stays protected under that very key, not under a second
/// one that mends it.
#[tokio::test]
async fn a_key_of_a_group_goes_hybrid_to_a_member_whose_record_the_subscription_brought_and_this_device_has_not_taken_in() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_a, alice, _alice_pk) = device(&url).await;
    let (_b, bob, bob_pk) = device(&url).await;
    let (_c, carol, carol_pk) = device(&url).await;
    let (_d, dave, dave_pk) = device(&url).await;
    for rt in [&alice, &bob, &carol] {
        rt.identity().pq_create().await.unwrap();
    }
    for rt in [&alice, &bob, &carol] {
        until!("the key record is on the relay", rt.pq_state().await.unwrap() == PqState::Ready);
    }
    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    bring(&alice, &bob, &bob_pk, &g).await;
    bring(&alice, &carol, &carol_pk, &g).await;
    for (who, rt) in [("alice", &alice), ("bob", &bob), ("carol", &carol)] {
        until!(format!("{who}'s device says protected"), protected(rt, &g).await);
    }
    // Carol is a contact of the owner, and so is dave, who has no key
    // record yet: the live subscription of key records names both, and
    // the relay answered it.
    alice.contact_add(carol_pk.as_hex(), None).await.unwrap();
    alice.contact_add(dave_pk.as_hex(), None).await.unwrap();
    let server = alice.groups().server_of(&g).await.unwrap();
    until!("the subscription names carol and the relay answered it", alice.pq.answered(&carol_pk, server.as_deref()).await);
    until!("the subscription names dave and the relay answered it", alice.pq.answered(&dave_pk, server.as_deref()).await);
    // Dave makes his record now: once it is in, all the relay sent
    // before it is in, the record of carol the subscription brought too.
    dave.identity().pq_create().await.unwrap();
    until!("the record of dave came by the subscription", alice.pq_key_of(&dave_pk).await.unwrap().is_some());
    // What the subscription brought of carol is not held, and nothing
    // was asked about her within the hour.
    sqlx::query("DELETE FROM msg_pq_keys WHERE pubkey = ?").bind(carol_pk.as_hex()).execute(alice.store().pool()).await.unwrap();
    alice.pq.not_asked(std::slice::from_ref(&carol_pk), server.as_deref());
    assert!(alice.pq_key_of(&carol_pk).await.unwrap().is_none(), "no key of carol is held here");
    assert!(alice.pq.answered(&carol_pk, server.as_deref()).await, "and the subscription that names her stands answered");

    let before = alice.group_get(&g).await.unwrap().key.unwrap().id;
    alice.group_act(&g, messenger_groups::OpBody::Remove { who: bob_pk.clone() }).await.unwrap();
    let key = alice.group_get(&g).await.unwrap().key.unwrap().id;
    assert_ne!(key, before, "the removal brought a new key");
    assert!(protected(&alice, &g).await, "the new key went to carol in a hybrid envelope: {:?}", view(&alice, &g).await);
    assert!(alice.pq_key_of(&carol_pk).await.unwrap().is_some(), "her record was looked for and taken in");
    until!("carol's device says protected", protected(&carol, &g).await);
    alice.group_send_text(&g, "between the two of us", None).await.unwrap();
    until!("carol reads under the new key", texts(&carol, &g).await.contains(&"between the two of us".to_string()));
    assert_eq!(alice.group_get(&g).await.unwrap().key.unwrap().id, key, "one new key, hybrid from the start");
    for rt in [alice, bob, carol, dave] {
        rt.shutdown().await;
    }
}

/// Refuses at once (`CLOSED blocked:`) every question for the key record
/// of `who` while `on`, counting them.
#[derive(Debug)]
struct RefusingFor {
    who: String,
    on: Arc<std::sync::atomic::AtomicBool>,
    refused: Arc<std::sync::atomic::AtomicUsize>,
}
impl nostr_sdk::local_relay::QueryPolicy for RefusingFor {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut nostr::prelude::Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        use std::sync::atomic::Ordering::SeqCst;
        let pq = filter.kinds.as_ref().is_some_and(|k| k.contains(&nostr::prelude::Kind::from(messenger_core::pqkey::KIND_PQ_KEY)));
        let of = filter.authors.as_ref().is_some_and(|a| a.iter().any(|p| p.to_hex() == self.who));
        let refuse = pq && of && self.on.load(SeqCst);
        if refuse {
            self.refused.fetch_add(1, SeqCst);
        }
        Box::pin(async move {
            if refuse {
                nostr_sdk::local_relay::QueryPolicyResult::Reject { prefix: nostr::message::MachineReadablePrefix::Blocked, message: "not now".into() }
            } else {
                nostr_sdk::local_relay::QueryPolicyResult::Accept
            }
        })
    }
}

/// The third re-review of the branch, 7: the key of the invited looked
/// for before a put-off admission counts only when the relay answered;
/// a relay that let the question go unanswered leaves the admission for
/// later, never «in without a key» in mixed envelopes.
#[tokio::test]
async fn a_put_off_admission_waits_for_an_answer_about_the_key_of_the_invited() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let carol_keys = Keys::generate();
    let (on, refused) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let (o, r, who) = (on.clone(), refused.clone(), carol_keys.public_key().to_hex());
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(RefusingFor { who: who.clone(), on: o.clone(), refused: r.clone() })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let door = crate::testing::Door::to(&url).await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let config = || MessengerConfig::new(dir.path().join("messenger"));
    let nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let alice = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    alice.relays().add_user(&door.url, None).await.unwrap();
    alice.servers_use_own().await.unwrap();
    alice.identity().import_nsec(&nsec).await.unwrap();
    assert!(alice.refresh_signer().await.unwrap());
    let pool = alice.relays().pool().await;
    until!("the relay is reached", pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected));
    drop(pool);
    let (_b, bob, bob_pk) = device(&door.url).await;
    let (_c, carol, carol_pk) = device_of(&door.url, &carol_keys.secret_key().to_bech32().unwrap()).await;
    for rt in [&alice, &bob, &carol] {
        rt.identity().pq_create().await.unwrap();
    }
    for rt in [&alice, &bob, &carol] {
        until!("the key record is on the relay", rt.pq_state().await.unwrap() == PqState::Ready);
    }
    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    bring(&alice, &bob, &bob_pk, &g).await;
    until!("the group is protected", protected(&alice, &g).await);
    let key = alice.group_get(&g).await.unwrap().key.unwrap().id;
    let invite = alice.group_invite(&g, carol_pk.as_hex()).await.unwrap();
    messenger_store::groups::set_invite_status(alice.store(), &invite.invite_id, "accepted").await.unwrap();
    let mark = messenger_groups::service::GroupService::put_off_mark(&g, &carol_pk);
    messenger_store::settings::set(alice.store(), &mark, &invite.invite_id).await.unwrap();
    alice.shutdown().await;
    drop(alice);
    {
        let store = messenger_store::Store::open(&config()).await.unwrap();
        sqlx::query("DELETE FROM msg_pq_keys WHERE pubkey = ?").bind(carol_pk.as_hex()).execute(store.pool()).await.unwrap();
        store.pool().close().await;
    }
    // The relay refuses the question for carol's key as the device starts
    // again; then it answers, and the link falls and comes back.
    on.store(true, SeqCst);
    let alice = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    until!("the key of carol was asked for and refused", refused.load(SeqCst) > 0);
    on.store(false, SeqCst);
    let members = || async { alice.group_get(&g).await.map(|v| v.members.into_iter().map(|m| m.pubkey).collect::<Vec<_>>()).unwrap_or_default() };
    door.cut();
    // The beat of the host carries the catch-up of the groups that the
    // link coming back calls for (`net_beat`).
    until!("carol is let in", {
        alice.net_beat(Duration::from_millis(100), Duration::ZERO).await;
        members().await.contains(&carol_pk.as_hex().to_string())
    });
    assert_eq!(alice.group_get(&g).await.unwrap().key.unwrap().id, key, "no new key in mixed envelopes");
    until!("the mark is taken off", messenger_store::settings::get(alice.store(), &mark).await.unwrap().is_none());
    for rt in [alice, bob, carol] {
        rt.shutdown().await;
    }
}

/// Holds every question for the key record of `who` while `on`: no end
/// of the stored events.
#[derive(Debug)]
struct MuteFor {
    who: String,
    on: Arc<std::sync::atomic::AtomicBool>,
}
impl nostr_sdk::local_relay::QueryPolicy for MuteFor {
    fn admit_query<'a>(
        &'a self,
        filter: &'a mut nostr::prelude::Filter,
        _: &'a std::net::SocketAddr,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
        let pq = filter.kinds.as_ref().is_some_and(|k| k.contains(&nostr::prelude::Kind::from(messenger_core::pqkey::KIND_PQ_KEY)));
        let of = filter.authors.as_ref().is_some_and(|a| a.iter().any(|p| p.to_hex() == self.who));
        Box::pin(async move {
            while pq && of && self.on.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            nostr_sdk::local_relay::QueryPolicyResult::Accept
        })
    }
}

/// A device of the key `nsec` on the relays `urls`, its session running.
async fn device_on(urls: &[&str], nsec: &str) -> (tempfile::TempDir, MessengerRuntime, PubKey) {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
    for url in urls {
        rt.relays().add_user(url, None).await.unwrap();
    }
    rt.servers_use_own().await.unwrap();
    rt.identity().import_nsec(nsec).await.unwrap();
    assert!(rt.refresh_signer().await.unwrap());
    let pool = rt.relays().pool().await;
    until!("the local relays are reached", pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected));
    let me = rt.session_pubkey().await.unwrap();
    (dir, rt, me)
}

/// The fourth re-review of the branch, F2: a put-off admission past a
/// relay of the group that never ends the question for the key of the
/// invited is not put off for good: the relay is counted out of the
/// answers by the rule of the home relays, the question asked again on a
/// timer, and the invited, who has no key record, is let in.
#[tokio::test]
async fn a_put_off_admission_gets_past_a_group_relay_that_never_answers() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let carol_keys = Keys::generate();
    let on = Arc::new(AtomicBool::new(false));
    let (o, who) = (on.clone(), carol_keys.public_key().to_hex());
    let a = messenger_testkit::local_relay().await;
    let a_url = a.url().await.as_str_without_trailing_slash().to_string();
    let m = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(MuteFor { who: who.clone(), on: o.clone() })).await;
    let m_url = m.url().await.as_str_without_trailing_slash().to_string();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecretStore::unlocked());
    let config = || MessengerConfig::new(dir.path().join("messenger"));
    let nsec = Keys::generate().secret_key().to_bech32().unwrap();
    let alice = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    for url in [&a_url, &m_url] {
        alice.relays().add_user(url, None).await.unwrap();
    }
    alice.servers_use_own().await.unwrap();
    alice.identity().import_nsec(&nsec).await.unwrap();
    assert!(alice.refresh_signer().await.unwrap());
    let pool = alice.relays().pool().await;
    until!("the relays are reached", pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected));
    drop(pool);
    let (_b, bob, bob_pk) = device_on(&[&a_url, &m_url], &Keys::generate().secret_key().to_bech32().unwrap()).await;
    let (_c, carol, carol_pk) = device_on(&[&a_url, &m_url], &carol_keys.secret_key().to_bech32().unwrap()).await;
    for rt in [&alice, &bob] {
        rt.identity().pq_create().await.unwrap();
    }
    for rt in [&alice, &bob] {
        until!("the key record is on the relays", rt.pq_state().await.unwrap() == PqState::Ready);
    }
    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    bring(&alice, &bob, &bob_pk, &g).await;
    until!("the group is protected", protected(&alice, &g).await);
    let invite = alice.group_invite(&g, carol_pk.as_hex()).await.unwrap();
    messenger_store::groups::set_invite_status(alice.store(), &invite.invite_id, "accepted").await.unwrap();
    let mark = messenger_groups::service::GroupService::put_off_mark(&g, &carol_pk);
    messenger_store::settings::set(alice.store(), &mark, &invite.invite_id).await.unwrap();
    alice.shutdown().await;
    drop(alice);
    // One relay of the group never ends the question for carol's key as
    // the device starts again.
    on.store(true, SeqCst);
    let alice = MessengerRuntime::start(config(), secrets.clone()).await.unwrap();
    alice.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_millis(900));
    let members = || async { alice.group_get(&g).await.map(|v| v.members.into_iter().map(|m| m.pubkey).collect::<Vec<_>>()).unwrap_or_default() };
    until!("carol is let in", members().await.contains(&carol_pk.as_hex().to_string()));
    until!("the mark is taken off", messenger_store::settings::get(alice.store(), &mark).await.unwrap().is_none());
    on.store(false, SeqCst);
    for rt in [alice, bob, carol] {
        rt.shutdown().await;
    }
}

/// Row 139 of §11 of internal/pq-plan.md, through the runtime, with the
/// notes the module `cloud` really gives (`VaultStatus::note`): alice's
/// device is told its vault opens with the nsec alone (`v1`), then
/// «unknown», then closed (made anew). The pass is made before the answer:
/// the current key is marked; the owner's device brings a new one in hybrid
/// envelopes, protected again on every device. Told again: no new mark.
/// The keys are dated a second or two ahead of the clock (made, joined and
/// upgraded in one second, each operation after the newest): the pass
/// marks them all the same. Then bob, a member, turns sync off after his
/// own vault `v1`: the note of a device bound to nothing (`unknown`,
/// `bound: false`) closes it, the mark goes off on his device and it asks
/// the managers (`group.key.exposed`). The owner's device takes no word
/// for a key younger than a day; the change it brings then is in the
/// scenarios of `messenger-groups` (`words_of_many_members_within_a_day_bring_one_new_key`).
#[tokio::test]
async fn a_group_key_that_sat_in_a_vault_the_nsec_alone_opens_is_changed_once_the_vault_closes() {
    use crate::pqaccount::PqVault;
    use messenger_store::settings;
    let note = |kind: &str, closed: bool, exposed: &[&str], bound: bool| PqVault {
        vault: kind.into(),
        closed,
        exposed: exposed.iter().map(|w| w.to_string()).collect(),
        bound,
        moved_at: 0,
    };
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_a, alice, _alice_pk) = device(&url).await;
    let (_b, bob, bob_pk) = device(&url).await;
    for rt in [&alice, &bob] {
        rt.identity().pq_create().await.unwrap();
    }
    for rt in [&alice, &bob] {
        until!("the key record is on the relay", rt.pq_state().await.unwrap() == PqState::Ready);
    }
    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    bring(&alice, &bob, &bob_pk, &g).await;
    until!("alice's device says protected", protected(&alice, &g).await);
    until!("bob's device says protected", protected(&bob, &g).await);
    let current = |rt: &MessengerRuntime| {
        let store = rt.store().clone();
        let g = g.clone();
        async move {
            let ops = messenger_store::groups::ops(&store, &g).await.unwrap();
            (ops.len(), messenger_store::groups::key_ids(&store, &g).await.unwrap().len())
        }
    };
    let setting = |rt: &MessengerRuntime, key: String| {
        let store = rt.store().clone();
        async move { settings::get(&store, &key).await.unwrap() }
    };
    let exposed = format!("group.{g}.pq.exposed");
    let (ops0, _) = current(&alice).await;

    // Open, then not known: the state says so, nothing is marked.
    alice.pq_vault_noted(&note("v1", false, &["passphrase_v1"], true)).await.unwrap();
    alice.pq_vault_noted(&note("unknown", false, &[], true)).await.unwrap();
    assert_eq!(setting(&alice, "pq.vault_open".into()).await.as_deref(), Some("open"));
    assert_eq!(setting(&alice, exposed.clone()).await, None);
    // Closed: marked before the answer, the pass done.
    alice.pq_vault_noted(&note("v2", true, &[], true)).await.unwrap();
    let k0 = setting(&alice, exposed.clone()).await.expect("the key of now is marked");
    assert_eq!(setting(&alice, "pq.vault_open".into()).await, None, "the pass is done");
    assert!(setting(&alice, "pq.vault_closed_at".into()).await.is_some());
    until!("alice's device brings a new key", current(&alice).await.0 > ops0);
    until!("alice's device says protected again", protected(&alice, &g).await);
    until!("bob's device says protected again", protected(&bob, &g).await);
    // Told again: no new mark, the new key stands.
    alice.pq_vault_noted(&note("v2", true, &[], true)).await.unwrap();
    assert_eq!(setting(&alice, exposed.clone()).await.as_deref(), Some(k0.as_str()));
    assert!(protected(&alice, &g).await);
    let (ops1, _) = current(&alice).await;

    // Bob's own vault, then sync off on his device.
    bob.pq_vault_noted(&note("v1", false, &["passphrase_v1"], true)).await.unwrap();
    bob.pq_vault_noted(&note("unknown", false, &[], false)).await.unwrap();
    assert!(setting(&bob, exposed.clone()).await.is_some(), "bob's copy of the key is marked");
    assert!(!protected(&bob, &g).await, "the mark is off on bob's device");
    until!("bob's device asks the managers", setting(&bob, format!("group.{g}.pq.exposed_told")).await.is_some());
    assert!(protected(&alice, &g).await, "the mark is of the device whose vault it was");
    assert_eq!(current(&alice).await.0, ops1);
    for rt in [alice, bob] {
        rt.shutdown().await;
    }
}

/// Every operation of `group` this device has seen or queued — an event
/// of the journal a relay brought, or one that waits in its outbox —
/// that `is` says yes to, opened with the keys of the group it holds:
/// the operation and the key envelopes beside it.
async fn op_with(rt: &MessengerRuntime, group: &str, is: impl Fn(&messenger_groups::OpBody) -> bool) -> Option<(messenger_groups::Op, Vec<messenger_groups::wire::SecretEnvelope>)> {
    use sqlx::Row;
    fn contents(json: &serde_json::Value, out: &mut Vec<String>) {
        match json {
            serde_json::Value::Object(map) => {
                for (name, value) in map {
                    match value.as_str() {
                        Some(text) if name == "content" => out.push(text.to_string()),
                        _ => contents(value, out),
                    }
                }
            }
            serde_json::Value::Array(list) => list.iter().for_each(|v| contents(v, out)),
            _ => {}
        }
    }
    let keys: Vec<messenger_groups::GroupKey> = rt.groups().export_keys().await.unwrap().into_iter().filter(|(g, _)| g == group).map(|(_, k)| k).collect();
    let mut sealed = Vec::new();
    for sql in ["SELECT raw_json FROM msg_events_raw WHERE kind = 1009", "SELECT outbound_json FROM msg_outbox"] {
        for row in sqlx::query(sql).fetch_all(rt.store().pool()).await.unwrap() {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&row.get::<String, _>(0)) {
                contents(&json, &mut sealed);
            }
        }
    }
    for content in &sealed {
        for key in &keys {
            if let Ok(messenger_groups::wire::Opened::Op { op, envelopes, .. }) = messenger_groups::wire::open(group, key, content) {
                if is(&op.body) {
                    return Some((op, envelopes));
                }
            }
        }
    }
    None
}

/// The gift wraps the relay `url` holds for `whom`, by their ids.
async fn wraps_for(url: &str, whom: &PubKey) -> Vec<nostr::prelude::Event> {
    let pool = messenger_transport::RelayPool::new(None);
    pool.set_relays(vec![messenger_transport::RelayConfig { url: messenger_core::RelayUrl::parse(url).unwrap(), read: true, write: true, api_key: None, server_id: None }])
        .await
        .unwrap();
    until!("the relay is reached to count the wraps", pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected));
    let filter = messenger_core::outbound::Filter(serde_json::json!({ "kinds": [1059], "#p": [whom.as_hex()] }));
    let found = pool.fetch(&filter, &messenger_core::Scope::Own, Duration::from_secs(3)).await.unwrap();
    pool.shutdown().await;
    found.into_iter().map(|j| serde_json::from_value(j).unwrap()).collect()
}

/// Whether the device holds the key `key` of `group`.
async fn holds(rt: &MessengerRuntime, group: &str, key: &messenger_groups::KeyId) -> bool {
    rt.groups().export_keys().await.unwrap().iter().any(|(g, k)| g == group && &k.id() == key)
}

/// The device of the owner of the groups below, which the test stops
/// and starts again over the same store.
struct Owner {
    dir: tempfile::TempDir,
    secrets: Arc<MemorySecretStore>,
}

impl Owner {
    fn config(&self) -> MessengerConfig {
        MessengerConfig::new(self.dir.path().join("messenger"))
    }

    /// The device of a new account on the relay `url`, its session running.
    async fn new(url: &str) -> (Self, MessengerRuntime) {
        Self::of(url, &Keys::generate().secret_key().to_bech32().unwrap()).await
    }

    /// A device of the account `nsec` on the relay `url`, without the
    /// secret of the account, its session running.
    async fn of(url: &str, nsec: &str) -> (Self, MessengerRuntime) {
        let owner = Self { dir: tempfile::tempdir().unwrap(), secrets: Arc::new(MemorySecretStore::unlocked()) };
        let rt = MessengerRuntime::start(owner.config(), owner.secrets.clone()).await.unwrap();
        Self::gaps(&rt);
        rt.relays().add_user(url, None).await.unwrap();
        rt.servers_use_own().await.unwrap();
        rt.identity().import_nsec(nsec).await.unwrap();
        assert!(rt.refresh_signer().await.unwrap());
        Self::reached(&rt).await;
        (owner, rt)
    }

    /// The device started again.
    async fn again(&self) -> MessengerRuntime {
        let rt = MessengerRuntime::start(self.config(), self.secrets.clone()).await.unwrap();
        Self::reached(&rt).await;
        rt
    }

    /// The questions about the record of the own account come back
    /// soon, and no home relay is counted out of them (an hour).
    fn gaps(rt: &MessengerRuntime) {
        rt.pq.set_gaps(Duration::from_millis(300), Duration::from_millis(600), Duration::from_secs(3600));
    }

    async fn reached(rt: &MessengerRuntime) {
        Self::gaps(rt);
        // The loop that asks for a word wanted comes back soon.
        rt.pq.set_word_gaps(Duration::from_millis(100), Duration::from_millis(300), Duration::from_millis(600));
        let pool = rt.relays().pool().await;
        until!("the relay is reached", pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected));
    }
}

/// Carol, a member without a key record of whom the owner's device kept
/// the word «none», turns the protection on while that device is closed,
/// and more than an hour passes: it starts again holding no key of hers
/// and no word about her, on a relay `silence` has just been turned on
/// at — the subscriptions of the new session ask it about her and get no
/// answer to the end.
///
/// The devices of `learn` take her key from the relay before it stops
/// answering.
async fn carol_gets_her_key_while_the_owner_is_away(
    owner: &Owner,
    alice: MessengerRuntime,
    carol: &MessengerRuntime,
    carol_pk: &PubKey,
    silence: &std::sync::atomic::AtomicBool,
    learn: &[(&MessengerRuntime, &PubKey)],
) -> MessengerRuntime {
    alice.shutdown().await;
    drop(alice);
    carol.identity().pq_create().await.unwrap();
    until!("carol's record is on the relay", carol.pq_state().await.unwrap() == PqState::Ready);
    for (rt, me) in learn {
        until!("her key is taken from the relay", {
            let _ = rt.pq.ensure(carol_pk, None, me).await;
            rt.pq_key_of(carol_pk).await.unwrap().is_some()
        });
    }
    {
        let store = messenger_store::Store::open(&owner.config()).await.unwrap();
        let word = format!("{}{}", crate::pqkeys::KEY_NONE, carol_pk.as_hex());
        assert!(messenger_store::settings::get(&store, &word).await.unwrap().is_some(), "the owner's device kept the word «none» about carol");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        messenger_store::settings::set(&store, &word, &(now - crate::pqkeys::ASK_GAP_SECS - 1).to_string()).await.unwrap();
        store.pool().close().await;
    }
    silence.store(true, std::sync::atomic::Ordering::SeqCst);
    let alice = owner.again().await;
    assert!(alice.pq_key_of(carol_pk).await.unwrap().is_none(), "no key of carol is held on the owner's device");
    alice
}

/// Row 138 of §11 of internal/pq-plan.md, round 7: a relay that is
/// connected and says nothing about a member is no word that the member
/// has no key record. The owner removes dave while the relay is mute
/// about carol, whose «none» is more than an hour old and who has got a
/// key since: the removal is made and brings its new key at once, carol
/// gets **no** envelope in it — before, the look that ran out read as
/// «no key» and the key went to her under NIP-44 — the key is owed to
/// her, and the silent look left her not marked as asked. When the relay
/// speaks, her record comes, the key owed reaches her in a hybrid gift
/// wrap, and nothing to her was sealed classically on the way.
#[tokio::test]
async fn a_key_after_a_removal_is_not_sealed_classically_to_a_member_the_relay_is_mute_about_and_reaches_her_hybrid_when_the_word_came() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let carol_keys = Keys::generate();
    let mute = Arc::new(AtomicBool::new(false));
    let (m, who) = (mute.clone(), carol_keys.public_key().to_hex());
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(MuteFor { who: who.clone(), on: m.clone() })).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (owner, alice) = Owner::new(&url).await;
    let (_b, bob, bob_pk) = device(&url).await;
    let (_c, carol, carol_pk) = device_of(&url, &carol_keys.secret_key().to_bech32().unwrap()).await;
    let (_d, dave, dave_pk) = device(&url).await;
    for rt in [&alice, &bob, &dave] {
        rt.identity().pq_create().await.unwrap();
    }
    for rt in [&alice, &bob, &dave] {
        until!("the key record is on the relay", rt.pq_state().await.unwrap() == PqState::Ready);
    }
    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    bring(&alice, &bob, &bob_pk, &g).await;
    bring(&alice, &dave, &dave_pk, &g).await;
    until!("the group of three is protected", protected(&alice, &g).await);
    // Carol has no key record: the relay says so, whole, and she is let
    // in by that word.
    bring(&alice, &carol, &carol_pk, &g).await;
    until!("the group waits for carol", view(&alice, &g).await.is_some_and(|v| !v.protected && v.missing == vec![carol_pk.as_hex().to_string()]));
    alice.group_send_text(&g, "all four", None).await.unwrap();
    until!("carol reads", texts(&carol, &g).await.contains(&"all four".to_string()));

    let alice = carol_gets_her_key_while_the_owner_is_away(&owner, alice, &carol, &carol_pk, &mute, &[]).await;
    let before: std::collections::HashSet<String> = wraps_for(&url, &carol_pk).await.iter().map(|e| e.id.to_hex()).collect();
    let server = alice.groups().server_of(&g).await.unwrap();

    // The removal is not held up: the journal of the owner's device has
    // it, with its new key, when the command returns.
    let old = alice.group_get(&g).await.unwrap().key.unwrap().id;
    alice.group_act(&g, messenger_groups::OpBody::Remove { who: dave_pk.clone() }).await.unwrap();
    assert_ne!(alice.group_get(&g).await.unwrap().key.unwrap().id, old, "the removal brought a new key");
    let (op, envelopes) = op_with(&alice, &g, |b| matches!(b, messenger_groups::OpBody::Remove { .. })).await.expect("the removal waits in the outbox of the owner");
    let of = |who: &PubKey| messenger_groups::wire::envelope_of(who, &envelopes);
    assert!(of(&carol_pk).is_none(), "no envelope for carol while the relay says nothing of her: {:?}", of(&carol_pk).map(messenger_groups::wire::is_hybrid_envelope));
    assert!(of(&bob_pk).is_some_and(messenger_groups::wire::is_hybrid_envelope), "bob, whose key is held, has his hybrid envelope");
    assert!(!op.hybrid, "an operation that left a holder out does not call its key protected");
    assert_eq!(alice.groups().pq_owed(&g).await.unwrap(), vec![carol_pk.as_hex().to_string()], "the key is owed to carol");
    let v = view(&alice, &g).await.unwrap();
    assert!(!v.protected && v.missing == vec![carol_pk.as_hex().to_string()], "the mark is off and names her: {v:?}");
    // The look that ran out left no mark: she is due again for the next.
    let due = alice.pq.asked_now(std::slice::from_ref(&carol_pk), server.as_deref());
    alice.pq.not_asked(std::slice::from_ref(&carol_pk), server.as_deref());
    assert_eq!(due, vec![carol_pk.clone()], "a silent look does not count as asked for an hour");
    let key = op.key.clone().unwrap();
    assert!(!holds(&carol, &g, &key).await, "and carol has not got the key");

    // The relay speaks: her record comes, and the key owed with it.
    mute.store(false, SeqCst);
    until!("carol got the key of the removal", holds(&carol, &g, &key).await);
    until!("nothing is owed any more", alice.groups().pq_owed(&g).await.unwrap().is_empty());
    let since: Vec<nostr::prelude::Event> = wraps_for(&url, &carol_pk).await.into_iter().filter(|e| !before.contains(&e.id.to_hex())).collect();
    assert!(!since.is_empty(), "the key came to her in a gift wrap");
    assert!(since.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "and nothing to carol went under NIP-44");
    let (_, seen) = op_with(&bob, &g, |b| matches!(b, messenger_groups::OpBody::Remove { .. })).await.expect("the removal reached bob");
    assert!(messenger_groups::wire::envelope_of(&carol_pk, &seen).is_none(), "the operation on the relay has no envelope for carol");
    // Every holder has a key now: the owner's device brings the key that
    // protects the group by itself.
    for (who, rt) in [("alice", &alice), ("bob", &bob), ("carol", &carol)] {
        until!(format!("{who}'s device says protected"), protected(rt, &g).await);
    }
    alice.group_send_text(&g, "the three of us", None).await.unwrap();
    until!("carol reads under the protected key", texts(&carol, &g).await.contains(&"the three of us".to_string()));
    for rt in [alice, bob, carol, dave] {
        rt.shutdown().await;
    }
}

/// The same for an admission by a manager, in a group that closes its
/// history (each admission brings a key for every holder). The relay
/// answers nothing whole about carol — it refuses the question, so the
/// link of the owner stays in use for the answer to the invitation; a
/// relay that stalls holds everything behind the question — and eve,
/// invited before, accepts: she is let in, the new key goes to her, to
/// bob and to the owner in hybrid envelopes and to carol in none; when
/// the relay answers, carol gets it in a hybrid gift wrap.
#[tokio::test]
async fn a_key_of_an_admission_is_not_sealed_classically_to_a_member_the_relay_gives_no_answer_about_and_reaches_her_hybrid_when_the_word_came() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let carol_keys = Keys::generate();
    let (on, refused) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let (o, r, who) = (on.clone(), refused.clone(), carol_keys.public_key().to_hex());
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(RefusingFor { who: who.clone(), on: o.clone(), refused: r.clone() })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (owner, alice) = Owner::new(&url).await;
    let (_b, bob, bob_pk) = device(&url).await;
    let (_c, carol, carol_pk) = device_of(&url, &carol_keys.secret_key().to_bech32().unwrap()).await;
    let (_e, eve, eve_pk) = device(&url).await;
    for rt in [&alice, &bob, &eve] {
        rt.identity().pq_create().await.unwrap();
    }
    for rt in [&alice, &bob, &eve] {
        until!("the key record is on the relay", rt.pq_state().await.unwrap() == PqState::Ready);
    }
    let g = alice.group_create(GroupKind::Private, "Team", "", false, None).await.unwrap().id;
    bring(&alice, &bob, &bob_pk, &g).await;
    until!("the group of two is protected", protected(&alice, &g).await);
    bring(&alice, &carol, &carol_pk, &g).await;
    until!("the group waits for carol", view(&alice, &g).await.is_some_and(|v| !v.protected && v.missing == vec![carol_pk.as_hex().to_string()]));
    alice.group_send_text(&g, "the three of us", None).await.unwrap();
    until!("carol reads", texts(&carol, &g).await.contains(&"the three of us".to_string()));
    // Eve is invited while the relay answers: her key is found and held.
    alice.group_invite(&g, eve_pk.as_hex()).await.unwrap();
    until!("the invitation arrived", !eve.group_invites("in").await.unwrap().is_empty());
    assert!(alice.pq_key_of(&eve_pk).await.unwrap().is_some(), "the key of eve is held");

    let alice = carol_gets_her_key_while_the_owner_is_away(&owner, alice, &carol, &carol_pk, &on, &[]).await;
    let before: std::collections::HashSet<String> = wraps_for(&url, &carol_pk).await.iter().map(|e| e.id.to_hex()).collect();

    let invite = eve.group_invites("in").await.unwrap().remove(0);
    eve.group_answer_invite(&invite.invite_id, true).await.unwrap();
    until!("eve is in", eve.group_get(&g).await.is_ok_and(|v| v.membership == "joined"));
    let admits_eve = |b: &messenger_groups::OpBody| matches!(b, messenger_groups::OpBody::Admit { who } if who == &eve_pk);
    until!("the admission reached bob", op_with(&bob, &g, admits_eve).await.is_some());
    let (op, envelopes) = op_with(&bob, &g, admits_eve).await.unwrap();
    let of = |who: &PubKey| messenger_groups::wire::envelope_of(who, &envelopes);
    assert!(of(&carol_pk).is_none(), "no envelope for carol while the relay gives no answer about her: {:?}", of(&carol_pk).map(messenger_groups::wire::is_hybrid_envelope));
    for (name, who) in [("bob", &bob_pk), ("eve", &eve_pk)] {
        assert!(of(who).is_some_and(messenger_groups::wire::is_hybrid_envelope), "{name}, whose key is held, has a hybrid envelope");
    }
    assert!(refused.load(SeqCst) > 0, "the relay was asked about carol and refused");
    assert_eq!(alice.groups().pq_owed(&g).await.unwrap(), vec![carol_pk.as_hex().to_string()], "the key is owed to carol");
    let key = op.key.clone().unwrap();
    assert!(!holds(&carol, &g, &key).await, "and carol has not got the key");

    // The owner's device is closed and started again while the key is
    // owed (round 8): the debt is kept with the group, and the session
    // that starts comes back to it.
    until!("what the admission made left the device", alice.outbox().pending().await.unwrap() == 0);
    alice.shutdown().await;
    drop(alice);
    let alice = owner.again().await;
    assert_eq!(alice.groups().pq_owed(&g).await.unwrap(), vec![carol_pk.as_hex().to_string()], "the key is still owed to carol after the restart");
    assert!(!holds(&carol, &g, &key).await);

    // The relay answers: her record comes, and the key owed with it.
    on.store(false, SeqCst);
    until!("carol got the key of the admission", holds(&carol, &g, &key).await);
    until!("nothing is owed any more", alice.groups().pq_owed(&g).await.unwrap().is_empty());
    let since: Vec<nostr::prelude::Event> = wraps_for(&url, &carol_pk).await.into_iter().filter(|e| !before.contains(&e.id.to_hex())).collect();
    assert!(!since.is_empty(), "the key came to her in a gift wrap");
    assert!(since.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "and nothing to carol went under NIP-44");
    for (who, rt) in [("alice", &alice), ("bob", &bob), ("carol", &carol)] {
        until!(format!("{who}'s device says protected"), protected(rt, &g).await);
    }
    // Eve's device asked for the key records of the members while the
    // relay refused the question that names carol: it goes by the
    // journal, which calls the key protected.
    until!("eve's device says protected", view(&eve, &g).await.is_some_and(|v| v.applies && v.protected));
    for rt in [alice, bob, carol, eve] {
        rt.shutdown().await;
    }
}

/// What the two tests of the welcome to myself start from: the account
/// has the protection on (a device of it holds the secret, the record
/// is on the relay), and another device of it — no secret, never told of
/// the record — runs while the relay refuses every question about that
/// record. It makes a group.
async fn a_group_made_while_the_relay_refuses_the_questions_about_my_own_record(
) -> (nostr_sdk::local_relay::LocalRelay, String, Arc<std::sync::atomic::AtomicBool>, Arc<std::sync::atomic::AtomicUsize>, tempfile::TempDir, MessengerRuntime, Owner, MessengerRuntime, PubKey, String, Keys) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let account = Keys::generate();
    let nsec = account.secret_key().to_bech32().unwrap();
    let (on, refused) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let (o, r, who) = (on.clone(), refused.clone(), account.public_key().to_hex());
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(RefusingFor { who: who.clone(), on: o.clone(), refused: r.clone() })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (home_dir, home, me) = device_of(&url, &nsec).await;
    home.identity().pq_create().await.unwrap();
    until!("the record of the account is on the relay", home.pq_state().await.unwrap() == PqState::Ready);
    on.store(true, SeqCst);
    let (owner, alice) = Owner::of(&url, &nsec).await;
    let g = alice.group_create(GroupKind::Private, "Mine", "", true, None).await.unwrap().id;
    assert!(refused.load(SeqCst) > 0, "the relay was asked about the record of the account and refused");
    assert!(alice.pq_key_of(&me).await.unwrap().is_none(), "this device knows no key of its account");
    (relay, url, on, refused, home_dir, home, owner, alice, me, g, account)
}

/// The ids of the gift wraps the relay holds for `whom`.
async fn wrap_ids(url: &str, whom: &PubKey) -> std::collections::HashSet<String> {
    wraps_for(url, whom).await.iter().map(|e| e.id.to_hex()).collect()
}

/// The notes to the account `account` the relay holds in gift wraps
/// under NIP-44 that name the group `group` — a welcome, a delivery of
/// keys: what they say. The devices of an account write each other other
/// notes in that form (who is here), which carry no key of a group.
async fn under_nip44_of(url: &str, account: &Keys, group: &str) -> Vec<String> {
    let me = PubKey::parse(&account.public_key().to_hex()).unwrap();
    let mut found = Vec::new();
    for e in wraps_for(url, &me).await {
        if messenger_giftwrap::is_hybrid(&e.content) {
            continue;
        }
        let note = messenger_giftwrap::open(account, None::<&messenger_giftwrap::KemSecret>, &e).expect("a wrap under NIP-44 to the account opens with its key");
        if note.rumor.content.contains(group) {
            found.push(note.rumor.content);
        }
    }
    found
}

/// Row 138 of §11 of internal/pq-plan.md, round 8, B2: the welcome to
/// myself at the creation of a group. The device knows nothing of the
/// key of its own account — the relay refuses the question — while the
/// account has one. The creation withholds the key from its own
/// envelope (round 7), and before this round sent the very key to the
/// devices of the account in the welcome to myself, under NIP-44. Now no
/// welcome is made: nothing for my devices leaves the device, the group
/// waits; when the relay answers, the record of the account comes, and
/// the welcome and the key owed go in hybrid wraps — the device that
/// holds the secret gets the group.
#[tokio::test]
async fn the_welcome_to_myself_of_a_new_group_waits_for_the_word_about_my_own_account() {
    use std::sync::atomic::Ordering::SeqCst;
    let (_relay, url, on, _refused, _home_dir, home, _owner, alice, me, g, account) = a_group_made_while_the_relay_refuses_the_questions_about_my_own_record().await;
    assert!(messenger_store::groups::self_welcome(alice.store(), &g).await.unwrap().is_none(), "no welcome to myself is named while nothing is known of my own account");
    assert_eq!(alice.groups().pq_owed(&g).await.unwrap(), vec![me.as_hex().to_string()], "the key is owed to my own devices");
    until!("what the creation made left the device", alice.outbox().pending().await.unwrap() == 0);
    assert_eq!(under_nip44_of(&url, &account, &g).await, Vec::<String>::new(), "no note of the group went to my devices under NIP-44");
    let before = wrap_ids(&url, &me).await;
    assert!(home.group_get(&g).await.is_err(), "the other device has not got the group");

    // The relay answers: the record of the account comes.
    on.store(false, SeqCst);
    until!("the welcome to myself is named", messenger_store::groups::self_welcome(alice.store(), &g).await.unwrap().is_some());
    until!("nothing is owed any more", alice.groups().pq_owed(&g).await.unwrap().is_empty());
    until!("the device that holds the secret has the group", home.group_get(&g).await.is_ok_and(|v| v.membership == "joined"));
    let since: Vec<nostr::prelude::Event> = wraps_for(&url, &me).await.into_iter().filter(|e| !before.contains(&e.id.to_hex())).collect();
    assert!(since.iter().any(|e| messenger_giftwrap::is_hybrid(&e.content)), "the welcome went to the key of the account");
    assert_eq!(under_nip44_of(&url, &account, &g).await, Vec::<String>::new(), "and no note of the group went under NIP-44");
    for rt in [alice, home] {
        rt.shutdown().await;
    }
}

/// Row 138, round 8, B3: the sweep of the start of a session
/// (`welcomes_owed`), which makes the welcome to myself of every group
/// that has none. The group of the test above lost what the device kept
/// of its welcome — as a group joined before the build kept any — and
/// the device starts again, the relay refusing still: before this round
/// the sweep sent the welcome under NIP-44; now it makes none and the
/// group waits, and when the relay answers the welcome goes hybrid.
#[tokio::test]
async fn the_welcome_to_myself_made_at_the_start_of_a_session_waits_for_the_word_about_my_own_account() {
    use std::sync::atomic::Ordering::SeqCst;
    let (_relay, url, on, _refused, _home_dir, home, owner, alice, me, g, account) = a_group_made_while_the_relay_refuses_the_questions_about_my_own_record().await;
    until!("what the creation made left the device", alice.outbox().pending().await.unwrap() == 0);
    alice.shutdown().await;
    drop(alice);
    let waits = format!("group.{g}.pq.welcome_waits");
    {
        let store = messenger_store::Store::open(&owner.config()).await.unwrap();
        messenger_store::settings::delete(&store, &waits).await.unwrap();
        messenger_store::settings::delete(&store, &format!("groups.self_welcome.{g}")).await.unwrap();
        store.pool().close().await;
    }
    let alice = owner.again().await;
    let named = || async { messenger_store::groups::self_welcome(alice.store(), &g).await.unwrap().is_some() };
    until!("the sweep of the start came to the group", named().await || messenger_store::settings::get(alice.store(), &waits).await.unwrap().is_some());
    assert!(!named().await, "no welcome to myself is made while nothing is known of my own account");
    until!("the outbox is empty", alice.outbox().pending().await.unwrap() == 0);
    assert_eq!(under_nip44_of(&url, &account, &g).await, Vec::<String>::new(), "and no note of the group went to my devices under NIP-44");
    let before = wrap_ids(&url, &me).await;

    on.store(false, SeqCst);
    until!("the welcome to myself is named", named().await);
    until!("the device that holds the secret has the group", home.group_get(&g).await.is_ok_and(|v| v.membership == "joined"));
    let since: Vec<nostr::prelude::Event> = wraps_for(&url, &me).await.into_iter().filter(|e| !before.contains(&e.id.to_hex())).collect();
    assert!(since.iter().any(|e| messenger_giftwrap::is_hybrid(&e.content)), "the welcome went to the key of the account");
    assert_eq!(under_nip44_of(&url, &account, &g).await, Vec::<String>::new(), "and no note of the group went under NIP-44");
    for rt in [alice, home] {
        rt.shutdown().await;
    }
}

/// Row 138, round 8, B1: the welcome of an acceptance somebody else
/// honoured first. Carol accepts the owner's invitation while the relay
/// answers nothing about her to the owner's device (her «none» there is
/// more than an hour old, and she has got a key since): the admission is
/// put off and waits. Bob, a manager whose device holds her key, lets
/// her in meanwhile. The task of the owner's device then finds her a
/// member — before this round it sent her a welcome with the keys of
/// the group under NIP-44 there and then; now it waits as the admission
/// did, its mark kept, and when the relay answers the welcome goes in a
/// hybrid wrap.
#[tokio::test]
async fn the_welcome_of_an_acceptance_somebody_else_honoured_first_waits_for_the_word_about_the_invited() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let carol_keys = Keys::generate();
    let (on, refused) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let (o, r, who) = (on.clone(), refused.clone(), carol_keys.public_key().to_hex());
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(RefusingFor { who: who.clone(), on: o.clone(), refused: r.clone() })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (owner, alice) = Owner::new(&url).await;
    let (_b, bob, bob_pk) = device(&url).await;
    let (_c, carol, carol_pk) = device_of(&url, &carol_keys.secret_key().to_bech32().unwrap()).await;
    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    bring(&alice, &bob, &bob_pk, &g).await;
    alice.group_act(&g, messenger_groups::OpBody::SetRole { who: bob_pk.clone(), role: messenger_groups::Role::Admin }).await.unwrap();
    until!("bob manages the group", bob.group_get(&g).await.is_ok_and(|v| v.my_role.as_deref() == Some("admin")));
    // The owner invites carol, of whom the relay says «no record» then.
    alice.group_invite(&g, carol_pk.as_hex()).await.unwrap();
    until!("the owner's invitation arrived", !carol.group_invites("in").await.unwrap().is_empty());
    let from_owner = carol.group_invites("in").await.unwrap().remove(0);

    let alice = carol_gets_her_key_while_the_owner_is_away(&owner, alice, &carol, &carol_pk, &on, &[(&bob, &bob_pk)]).await;
    let before = wrap_ids(&url, &carol_pk).await;
    let mark = messenger_groups::service::GroupService::put_off_mark(&g, &carol_pk);
    carol.group_answer_invite(&from_owner.invite_id, true).await.unwrap();
    until!("the acceptance is put off on the owner's device", messenger_store::settings::get(alice.store(), &mark).await.unwrap().is_some());

    // Bob is faster: he invites her too — his device holds her key — and
    // she accepts.
    bob.group_invite(&g, carol_pk.as_hex()).await.unwrap();
    until!("bob's invitation arrived", !carol.group_invites("in").await.unwrap().is_empty());
    let from_bob = carol.group_invites("in").await.unwrap().remove(0);
    carol.group_answer_invite(&from_bob.invite_id, true).await.unwrap();
    until!("carol is in", carol.group_get(&g).await.is_ok_and(|v| v.membership == "joined"));
    let members = || async { alice.group_get(&g).await.map(|v| v.members.into_iter().map(|m| m.pubkey).collect::<Vec<_>>()).unwrap_or_default() };
    until!("the owner's device has heard that she is in", members().await.contains(&carol_pk.as_hex().to_string()));

    // What the task out of the gate does now, under the lock of the group.
    let keys = alice.groups().signer().unwrap();
    let waits = {
        let lock = alice.groups().lock_of(&g).await;
        let _guard = lock.lock().await;
        alice.groups().admit_accepted(&keys, &g, &carol_pk).await
    };
    assert!(
        matches!(&waits, Err(messenger_core::MessengerError::Transport(e)) if e == messenger_groups::service::ERR_KEY_NOT_ASKED),
        "no welcome while the relay gives no answer about her: {waits:?}"
    );
    assert!(refused.load(SeqCst) > 0, "the relay was asked about carol and refused");
    assert!(messenger_store::settings::get(alice.store(), &mark).await.unwrap().is_some(), "the mark of the acceptance stays");
    until!("the outbox of the owner is empty", alice.outbox().pending().await.unwrap() == 0);
    let since: Vec<nostr::prelude::Event> = wraps_for(&url, &carol_pk).await.into_iter().filter(|e| !before.contains(&e.id.to_hex())).collect();
    assert!(since.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to carol went under NIP-44");
    let so_far = since.len();

    // The relay answers: her record comes, and the welcome goes.
    on.store(false, SeqCst);
    until!("the mark is taken off", messenger_store::settings::get(alice.store(), &mark).await.unwrap().is_none());
    until!("the outbox of the owner is empty", alice.outbox().pending().await.unwrap() == 0);
    let since: Vec<nostr::prelude::Event> = wraps_for(&url, &carol_pk).await.into_iter().filter(|e| !before.contains(&e.id.to_hex())).collect();
    assert!(since.len() > so_far, "the welcome of the owner's device went");
    assert!(since.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "in a hybrid wrap, and nothing under NIP-44");
    for rt in [alice, bob, carol] {
        rt.shutdown().await;
    }
}

/// Row 138, round 8 (a note of the re-check of round 7): since only a
/// whole answer takes the hour of `pq_key_ensure`, a relay that refuses
/// the question was asked again by every call. Within the gap of the
/// notes after a question that went without a whole answer the next
/// call asks nobody, as the look for the holders of a group key does.
#[tokio::test]
async fn a_key_asked_for_into_a_relay_that_refuses_is_not_asked_for_again_at_once() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let peer = Keys::generate();
    let peer_pk = PubKey::parse(&peer.public_key().to_hex()).unwrap();
    let (on, refused) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
    let (o, r, who) = (on.clone(), refused.clone(), peer.public_key().to_hex());
    let relay = messenger_testkit::local_relay_with(move || {
        nostr_sdk::local_relay::LocalRelay::builder().query_policy(RefusingFor { who: who.clone(), on: o.clone(), refused: r.clone() })
    })
    .await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_d, a, me) = device(&url).await;
    assert!(a.pq.ensure(&peer_pk, None, &me).await.unwrap().is_none());
    let asked = refused.load(SeqCst);
    assert!(asked > 0, "the relay was asked and refused");
    assert!(a.pq.ensure(&peer_pk, None, &me).await.unwrap().is_none());
    assert_eq!(refused.load(SeqCst), asked, "not asked again within the gap of the notes");
    // The refusal took no hour: after the gap the relay is asked again.
    a.pq.set_note_gap(Duration::ZERO);
    assert!(a.pq.ensure(&peer_pk, None, &me).await.unwrap().is_none());
    assert!(refused.load(SeqCst) > asked, "asked again after the gap");
    a.shutdown().await;
}

/// Row 188 of §11 of internal/pq-plan.md: a private group of three
/// devices of the app ([`crate::testing::log_in_protected`]) on a local
/// relay — made, a message, a change of its key — goes as Э3 says
/// (internal/messenger-wire.md §2a, «Гибридный конверт группы»): it is
/// protected on every device from its second holder; a removal brings a
/// new key whose operation calls it protected and whose envelopes are all
/// hybrid, one to each holder left and none to the one removed, who holds
/// no such key; what is said under it is read; and every gift wrap that
/// brought the others in is a hybrid one.
#[tokio::test]
async fn a_group_of_devices_of_the_app_is_made_talks_and_changes_its_key_in_hybrid_envelopes() {
    use crate::pqkeys::tests::families::protected_on;
    use messenger_groups::wire::{envelope_of, is_hybrid_envelope};
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (_a, alice, alice_pk) = protected_on(&[&url]).await;
    let (_b, bob, bob_pk) = protected_on(&[&url]).await;
    let (_c, carol, carol_pk) = protected_on(&[&url]).await;
    let g = alice.group_create(GroupKind::Private, "Team", "", true, None).await.unwrap().id;
    bring(&alice, &bob, &bob_pk, &g).await;
    until!("alice's device says protected", protected(&alice, &g).await);
    until!("bob's device says protected", protected(&bob, &g).await);
    alice.group_send_text(&g, "between us", None).await.unwrap();
    until!("bob reads", texts(&bob, &g).await.contains(&"between us".to_string()));
    bring(&alice, &carol, &carol_pk, &g).await;
    for (who, rt) in [("alice", &alice), ("bob", &bob), ("carol", &carol)] {
        until!(format!("{who}'s device says protected"), protected(rt, &g).await);
    }

    alice.group_act(&g, messenger_groups::OpBody::Remove { who: carol_pk.clone() }).await.unwrap();
    let (op, envelopes) = op_with(&alice, &g, |b| matches!(b, messenger_groups::OpBody::Remove { .. })).await.expect("the removal is in the journal of the owner");
    assert!(op.hybrid, "the operation calls its key protected");
    assert!(!envelopes.is_empty() && envelopes.iter().all(is_hybrid_envelope), "every envelope is a hybrid one");
    for holder in [&alice_pk, &bob_pk] {
        assert!(envelope_of(holder, &envelopes).is_some(), "an envelope for each holder left");
    }
    assert!(envelope_of(&carol_pk, &envelopes).is_none(), "none for the one removed");
    let key = op.key.clone().expect("the removal brings a new key");
    until!("bob holds the new key", holds(&bob, &g, &key).await);
    until!("alice's device says protected under it", protected(&alice, &g).await);
    alice.group_send_text(&g, "the two of us", None).await.unwrap();
    until!("bob reads under the new key", texts(&bob, &g).await.contains(&"the two of us".to_string()));
    assert!(!holds(&carol, &g, &key).await, "carol has no key of it");
    for whom in [&bob_pk, &carol_pk] {
        let wraps = wraps_for(&url, whom).await;
        assert!(!wraps.is_empty() && wraps.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing under NIP-44");
    }
    for rt in [alice, bob, carol] {
        rt.shutdown().await;
    }
}
