// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A copy of a message that waits in the queue under NIP-44 is sealed
//! anew, hybrid, before it leaves, once this device holds the
//! post-quantum key of its receiver (row 6 of the review of 2026-12-12;
//! internal/messenger-wire.md §0, «Очередь и новый ключ»).
//!
//! A wrap is sealed when its message is made (`crate::pq`): under NIP-44
//! only to a receiver of whom this device held no key and had the word of
//! the relays that there is none, within its hour. The outbox keeps the
//! signed event and tries it again — after a network that was down, after
//! a restart or a wake, days later, at «Повторить» — and the receiver may
//! have got a key meanwhile. So before every try the outbox shows the row
//! to [`DmService::reseal_queued`] (`messenger_ingress::Reseal`, installed
//! by the runtime). A copy of a message of mine — the peer's, or mine to
//! my other devices — whose wrap is a NIP-44 one, to a receiver whose key
//! this device holds now ([`Ask::Held`]: nothing waits, and a question for
//! the key runs behind), is built again from the row: the same rumor (the
//! content, date, receiver, reply and server the row keeps, so the same
//! id) under the hybrid seal, and it takes the place of the old event in
//! the row of the outbox. Anything else leaves as it was, by the same id.
//!
//! **It arrives once.** The receiver keys a message by the id of its rumor
//! (`msg_messages.id`): a second wrap of it, whichever comes first, is a
//! copy, and stores and shows nothing new (`DmService::apply_message`).
//! The old wrap may have reached a relay before (an acceptance whose
//! answer was lost): the receiver then gets both, shows one message, and
//! keeps it classical, for its words travelled that way too. For the same
//! reason the row here keeps how it was sealed: a classical row stays
//! classical (`messages::note_seal`).
//!
//! A rumor that does not come out the same (a row of a build that dated
//! or tagged it otherwise) is not sealed anew: a new id would be a second
//! message, and that copy leaves as it was built. A copy that is to be
//! sealed anew while the keys of the session are not here does not leave
//! until they are. Groups are not here: a message of a group is sealed by
//! the key of the group, whose envelopes are its own care
//! (`messenger_groups::pq`).

use crate::peer::DmPeer;
use crate::pq::Ask;
use crate::service::DmService;
use crate::wrap::{SealTo, Wake};
use messenger_core::outbound::WireEvent;
use messenger_core::{MessengerError, Outbound, PubKey, Result};
use messenger_store::messages::{self as repo, CopyOf};

impl DmService {
    /// The row of the outbox that sends my own copy of the message
    /// `tracking_id` (the peer's is [`DmService::attach_outbox`]): the copy
    /// is sealed anew as the peer's is ([`Self::reseal_queued`]) and goes
    /// again at «Повторить» when it was given up.
    pub async fn attach_outbox_self(&self, tracking_id: &str, local_id: &str) -> Result<()> {
        repo::set_outbox_self_id(&self.store, tracking_id, local_id).await
    }

    /// The row of the outbox that sends my own copy of `message_id`, if
    /// one was named ([`Self::attach_outbox_self`]).
    pub async fn outbox_self_of(&self, message_id: &str) -> Result<Option<String>> {
        repo::outbox_self_id(&self.store, message_id).await
    }

    /// What the row `local_id` of the outbox sends in the place of `out`,
    /// shown before every try (the module's head): `Some` — the copy of a
    /// message of mine sealed anew under the hybrid seal, the same rumor,
    /// and for the peer's copy its id kept as the message's `wire_id`;
    /// `None` — it leaves as it is. An error: it does not leave this time
    /// (the store failed, the keys of the session are not here, the seal
    /// failed), never a NIP-44 wrap to a key held in its place.
    pub async fn reseal_queued(&self, local_id: &str, out: &Outbound) -> Result<Option<Outbound>> {
        // A gift wrap under NIP-44, and nothing else.
        let Some(event) = event_of(out) else { return Ok(None) };
        if event.json["kind"].as_u64() != Some(u64::from(messenger_giftwrap::KIND_GIFT_WRAP)) {
            return Ok(None);
        }
        let Some(content) = event.json["content"].as_str() else { return Ok(None) };
        if messenger_giftwrap::is_hybrid(content) {
            return Ok(None);
        }
        // A copy of a message of mine in a direct chat.
        let Some((row, copy)) = repo::of_outbox(&self.store, local_id).await? else { return Ok(None) };
        if row.direction != repo::DIR_OUT {
            return Ok(None);
        }
        let (Some(peer), Some(me)) = (DmPeer::of_chat(&row.chat_id), PubKey::parse(&row.sender_pubkey)) else { return Ok(None) };
        // Built as the message was (`DmService::publish_pair`): a visible
        // one wakes the peer and answers what it answers, an edit or a
        // taking back wakes nobody.
        let (wake, reply_to) = match row.content_type.as_str() {
            repo::CT_TEXT | repo::CT_MEDIA | repo::CT_CONTACT if !row.is_hidden => (Wake::Peer, row.reply_to_id.as_deref()),
            repo::CT_EDIT | repo::CT_DELETE if row.is_hidden => (Wake::Nobody, None),
            _ => return Ok(None),
        };
        // To whom the copy is: the peer's to the peer (to me in the chat
        // with myself), mine to me; the wrap names the same on its outside.
        let to_me = copy == CopyOf::Mine || peer.key == me;
        let receiver = if to_me { &me } else { &peer.key };
        if receiver_of(event) != Some(receiver.as_hex()) {
            return Ok(None);
        }
        let server = if to_me { None } else { peer.server() };
        let Some(key) = self.pq_directory().key_of(&me, receiver, server, Ask::Held).await? else { return Ok(None) };
        let keys = self.signer.read().unwrap().clone();
        let Some(keys) = keys else {
            return Err(MessengerError::Invalid("the keys of the session are not here: the copy is sealed anew once they are".into()));
        };
        if keys.public_key().to_hex() != me.as_hex() {
            return Ok(None);
        }
        let to = if to_me { SealTo { peer: None, me: Some(key.clone()) } } else { SealTo { peer: Some(key.clone()), me: None } };
        let w = crate::wrap::wrap_as_to(&keys, &peer, &row.envelope_json, row.created_at, reply_to, wake, &to)?;
        if w.rumor_id.as_hex() != row.id {
            eprintln!("messenger dm: a queued copy under NIP-44 to a key held now leaves as it was: its message does not come out as the same rumor");
            return Ok(None);
        }
        let fresh = match copy {
            CopyOf::Peer => w.to_peer,
            CopyOf::Mine => match w.to_self {
                Some(event) => event,
                None => return Ok(None),
            },
        };
        // What stands on the outside of the wrap beside its receiver — the
        // word for the push server, a term the relays keep it for — is what
        // the old one carried, or the copy leaves as it was built: a wrap
        // sealed anew never rings otherwise nor outlives its term.
        if outside_of(event) != outside_of(&fresh) {
            eprintln!("messenger dm: a queued copy under NIP-44 to a key held now leaves as it was: its wrap does not come out with the same outside");
            return Ok(None);
        }
        let Some(resealed) = with_event(out, fresh.clone()) else { return Ok(None) };
        // A copy to my own key that this device will not open itself is
        // named as its own, as when a message is made.
        if to_me {
            self.own_sealed(Some(&key), &[&fresh]).await?;
        }
        if copy == CopyOf::Peer {
            repo::set_wire_id(&self.store, &row.id, fresh.id.as_hex()).await?;
        }
        Ok(Some(resealed))
    }
}

/// The event a request publishes.
fn event_of(out: &Outbound) -> Option<&WireEvent> {
    match out {
        Outbound::PublishToInbox { event, .. } | Outbound::PublishOwn { event } | Outbound::PublishScoped { event, .. } => Some(event),
        _ => None,
    }
}

/// `out` with `event` in the place of its own, to the same place.
fn with_event(out: &Outbound, event: WireEvent) -> Option<Outbound> {
    Some(match out {
        Outbound::PublishToInbox { recipient, hint_relays, .. } => {
            Outbound::PublishToInbox { recipient: recipient.clone(), event, hint_relays: hint_relays.clone() }
        }
        Outbound::PublishOwn { .. } => Outbound::PublishOwn { event },
        Outbound::PublishScoped { scope, .. } => Outbound::PublishScoped { scope: scope.clone(), event },
        _ => return None,
    })
}

/// The tags on the outside of a gift wrap beside its receiver, as written.
fn outside_of(event: &WireEvent) -> Vec<String> {
    let Some(tags) = event.json["tags"].as_array() else { return Vec::new() };
    let mut tags: Vec<String> = tags.iter().filter(|t| t[0] != "p").map(|t| t.to_string()).collect();
    tags.sort();
    tags
}

/// The receiver a gift wrap names on its outside (its `p`).
fn receiver_of(event: &WireEvent) -> Option<&str> {
    event.json["tags"].as_array()?.iter().find(|t| t[0] == "p").and_then(|t| t[1].as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DmService;
    use messenger_contacts::{ContactService, ProfileService};
    use messenger_core::traits::SystemClock;
    use messenger_core::{Context, DmInbound, Effect, EventId, EventSource, RelayUrl, Timestamp};
    use messenger_giftwrap::{is_hybrid, open, KemSecret};
    use messenger_store::{outbox, pq_keys, Store};
    use nostr::nips::nip59::UnwrappedGift;
    use nostr::prelude::{Event, Keys};
    use std::sync::Arc;

    fn kem_of(byte: u8) -> KemSecret {
        veydan_pq::AccountSecret::from_bytes([byte; 32]).kem()
    }

    fn pk(keys: &Keys) -> PubKey {
        PubKey::parse(&keys.public_key().to_hex()).unwrap()
    }

    fn event_in(out: &Outbound) -> Event {
        serde_json::from_value(event_of(out).expect("an event").json.clone()).unwrap()
    }

    async fn service() -> DmService {
        let store = Store::open_in_memory().await.unwrap();
        let profiles = ProfileService::new(store.clone());
        let contacts = ContactService::new(store.clone(), profiles.clone());
        let dm = DmService::new(store, contacts, profiles, Arc::new(SystemClock));
        dm.set_gate(false);
        dm
    }

    /// The record of `who` as a relay brought it: through the ratchet.
    async fn keep(dm: &DmService, who: &Keys, kem: &KemSecret) {
        let id = format!("{:064x}", u64::from(kem.public_key().as_bytes()[0]) * 1_000 + 1);
        pq_keys::apply(dm.store(), pk(who).as_hex(), 1, kem.public_key().as_bytes(), &id, 1_700_000_001, 1_700_000_100).await.unwrap();
    }

    fn hybrid_for(event: &Event, keys: &Keys, kem: &KemSecret) -> bool {
        is_hybrid(&event.content) && open(keys, Some(kem), event).is_ok() && open(keys, None, event).is_err()
    }

    fn classic_for(event: &Event, keys: &Keys) -> bool {
        !is_hybrid(&event.content) && UnwrappedGift::from_gift_wrap(keys, event).is_ok()
    }

    /// The id of the rumor a wrap carries, opened by its receiver.
    fn rumor_in(event: &Event, keys: &Keys, kem: Option<&KemSecret>) -> String {
        let mut rumor = open(keys, kem, event).unwrap().rumor;
        rumor.ensure_id();
        rumor.id.unwrap().to_hex()
    }

    /// A wrap as the ingress hands it to the chats (as `crate::pq`'s tests).
    fn inbound_of(keys: &Keys, kem: Option<&KemSecret>, event: &Event) -> DmInbound {
        let opened = open(keys, kem, event).expect("opens");
        let mut rumor = opened.rumor.clone();
        rumor.ensure_id();
        let tagged = |kind: &str| rumor.tags.iter().filter(|t| t.kind() == kind).filter_map(|t| t.as_slice().get(1).cloned()).collect::<Vec<_>>();
        DmInbound {
            envelope: messenger_core::inbound::Envelope {
                wire_id: EventId::parse(&event.id.to_hex()).unwrap(),
                source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
                wire_created_at: Timestamp(event.created_at.as_secs() as i64),
            },
            rumor_id: EventId::parse(&rumor.id.unwrap().to_hex()).unwrap(),
            sender: PubKey::parse(&opened.sender.to_hex()).unwrap(),
            recipients: tagged("p").iter().filter_map(|p| PubKey::parse(p)).collect(),
            created_at: Timestamp(rumor.created_at.as_secs() as i64),
            content: rumor.content.clone(),
            reply_to: tagged("e").first().and_then(|e| EventId::parse(e)),
            rumor_kind: rumor.kind.as_u16(),
            srv: None,
            hybrid: opened.hybrid,
        }
    }

    fn shown(effects: &[Effect]) -> usize {
        effects.iter().filter(|e| matches!(e, Effect::Emit(u) if u.name == crate::UI_EVENT_DM_MESSAGE)).count()
    }

    /// The rows of bob's device: he sent nothing, so all came to him.
    async fn incoming(dm: &DmService) -> i64 {
        repo::count_all(dm.store()).await.unwrap()
    }

    /// Queues both copies of `sent` as the runtime does (`publish_prepared`).
    async fn queue(dm: &DmService, sent: &crate::Prepared, n: u32) -> (String, String) {
        let (peer, mine) = (format!("peer-{n}"), format!("mine-{n}"));
        outbox::enqueue(dm.store(), &peer, &sent.to_peer, 1_000, Some(4_600)).await.unwrap();
        dm.attach_outbox(&sent.tracking_id, &peer).await.unwrap();
        outbox::enqueue(dm.store(), &mine, sent.to_self.as_ref().unwrap(), 1_000, Some(4_600)).await.unwrap();
        dm.attach_outbox_self(&sent.tracking_id, &mine).await.unwrap();
        (peer, mine)
    }

    /// Row 6 of the review of 2026-12-12: a message that went into the
    /// queue under NIP-44, while no key of bob was held, leaves hybrid once
    /// his key is here — the same rumor, so bob shows it once, whichever of
    /// the two wraps reached him, and both; my own copy follows the key of
    /// my account the same way.
    #[tokio::test]
    async fn a_queued_nip44_copy_leaves_hybrid_once_the_key_is_held_and_arrives_once() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let (alice_kem, bob_kem) = (kem_of(1), kem_of(2));
        let dm = service().await;
        dm.set_signer(Some(alice.clone()));
        let sent = dm.prepare_text(&alice, pk(&bob), "while bob had no key", None).await.unwrap();
        let old = event_in(&sent.to_peer);
        assert!(classic_for(&old, &bob));
        let (peer_row, my_row) = queue(&dm, &sent, 1).await;
        assert_eq!(dm.outbox_self_of(&sent.message.id).await.unwrap().as_deref(), Some(my_row.as_str()));

        // No key yet: both leave as they are.
        assert!(dm.reseal_queued(&peer_row, &sent.to_peer).await.unwrap().is_none());
        assert!(dm.reseal_queued(&my_row, sent.to_self.as_ref().unwrap()).await.unwrap().is_none());

        // Bob's key came: his copy leaves hybrid, the same rumor, to the same place.
        keep(&dm, &bob, &bob_kem).await;
        let resealed = dm.reseal_queued(&peer_row, &sent.to_peer).await.unwrap().expect("sealed anew");
        let new = event_in(&resealed);
        assert!(hybrid_for(&new, &bob, &bob_kem));
        assert_eq!(rumor_in(&new, &bob, Some(&bob_kem)), sent.message.id);
        assert_eq!(rumor_in(&old, &bob, None), sent.message.id);
        match (&sent.to_peer, &resealed) {
            (Outbound::PublishToInbox { recipient: a, hint_relays: h, .. }, Outbound::PublishToInbox { recipient: b, hint_relays: k, .. }) => {
                assert_eq!((a, h), (b, k));
            }
            other => panic!("{other:?}"),
        }
        let row = repo::get(dm.store(), &sent.message.id).await.unwrap().unwrap();
        assert_eq!(row.wire_id.as_deref(), Some(new.id.to_hex().as_str()), "the message names the wrap that leaves");
        // Sealed anew already: as it is from then on.
        assert!(dm.reseal_queued(&peer_row, &resealed).await.unwrap().is_none());
        // My copy waits for the key of my account, then follows it.
        assert!(dm.reseal_queued(&my_row, sent.to_self.as_ref().unwrap()).await.unwrap().is_none());
        keep(&dm, &alice, &alice_kem).await;
        let mine = dm.reseal_queued(&my_row, sent.to_self.as_ref().unwrap()).await.unwrap().expect("sealed anew");
        let mine = event_in(&mine);
        assert!(hybrid_for(&mine, &alice, &alice_kem));
        assert_eq!(rumor_in(&mine, &alice, Some(&alice_kem)), sent.message.id);
        // Mine keeps its word: the old wrap may have reached a relay.
        assert_eq!(dm.message(&sent.message.id).await.unwrap().unwrap().seal.as_deref(), Some("classical"));

        // Bob gets one message whichever wraps reach him, in either order.
        let ctx = Context { my_pubkey: pk(&bob), session_started_at: Timestamp(0), clock: Arc::new(SystemClock) };
        for order in [vec![&new], vec![&old, &new], vec![&new, &old]] {
            let at_bob = service().await;
            keep(&at_bob, &alice, &alice_kem).await;
            keep(&at_bob, &bob, &bob_kem).await;
            let mut told = 0;
            for event in &order {
                let kem = if is_hybrid(&event.content) { Some(&bob_kem) } else { None };
                told += shown(&at_bob.apply_inbound(inbound_of(&bob, kem, event), &ctx).await.unwrap());
            }
            assert_eq!((incoming(&at_bob).await, told), (1, 1), "{} wraps", order.len());
            let seal = at_bob.message(&sent.message.id).await.unwrap().unwrap().seal;
            let want = if order.len() == 1 { "hybrid" } else { "classical" };
            assert_eq!(seal.as_deref(), Some(want), "a classical copy that came makes it classical");
        }
    }

    /// An edit queued under NIP-44 leaves hybrid as well; what is not the
    /// copy of a message of mine sealed under NIP-44 leaves as it was.
    #[tokio::test]
    async fn only_a_queued_nip44_copy_of_my_message_is_sealed_anew() {
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let bob_kem = kem_of(2);
        let dm = service().await;
        dm.set_signer(Some(alice.clone()));
        let sent = dm.prepare_text(&alice, pk(&bob), "one", None).await.unwrap();
        let edit = dm.prepare_edit(&alice, &sent.message.id, "one, edited").await.unwrap();
        let (sent_row, _) = queue(&dm, &sent, 1).await;
        let (edit_row, _) = queue(&dm, &edit, 2).await;
        keep(&dm, &bob, &bob_kem).await;
        let resealed = dm.reseal_queued(&edit_row, &edit.to_peer).await.unwrap().expect("the edit is sealed anew");
        let event = event_in(&resealed);
        assert!(hybrid_for(&event, &bob, &bob_kem));
        assert_eq!(rumor_in(&event, &bob, Some(&bob_kem)), edit.tracking_id);

        // Already hybrid: a message made once the key is here.
        let later = dm.prepare_text(&alice, pk(&bob), "two", None).await.unwrap();
        let (later_row, _) = queue(&dm, &later, 3).await;
        assert!(is_hybrid(&event_in(&later.to_peer).content));
        assert!(dm.reseal_queued(&later_row, &later.to_peer).await.unwrap().is_none());
        // A row of the outbox that is no message's, or no gift wrap.
        assert!(dm.reseal_queued("nobody's", &sent.to_peer).await.unwrap().is_none());
        let profile = Outbound::PublishOwn { event: WireEvent { id: EventId::parse(&"c".repeat(64)).unwrap(), json: serde_json::json!({ "kind": 0, "content": "{}" }) } };
        assert!(dm.reseal_queued(&sent_row, &profile).await.unwrap().is_none());
        // A copy to somebody else than its row's receiver.
        let to_carol = dm.prepare_text(&alice, pk(&carol), "carol", None).await.unwrap();
        assert!(dm.reseal_queued(&sent_row, &to_carol.to_peer).await.unwrap().is_none());
        // The keys of another account: nothing is sealed in its name.
        dm.set_signer(Some(carol.clone()));
        assert!(dm.reseal_queued(&sent_row, &sent.to_peer).await.unwrap().is_none());
        // No keys of the session: it does not leave until they are here.
        dm.set_signer(None);
        assert!(dm.reseal_queued(&sent_row, &sent.to_peer).await.is_err());
        dm.set_signer(Some(alice.clone()));
        assert!(dm.reseal_queued(&sent_row, &sent.to_peer).await.unwrap().is_some());
        // A wrap with something on its outside the one built anew would
        // not carry (a term the relays keep it for): as it was built.
        let Outbound::PublishToInbox { recipient, event, hint_relays } = &sent.to_peer else { panic!("to the inbox of bob") };
        let mut json = event.json.clone();
        json["tags"].as_array_mut().unwrap().push(serde_json::json!(["expiration", "1900000000"]));
        let with_term = Outbound::PublishToInbox { recipient: recipient.clone(), event: WireEvent { id: event.id.clone(), json }, hint_relays: hint_relays.clone() };
        assert!(dm.reseal_queued(&sent_row, &with_term).await.unwrap().is_none());
    }
}
