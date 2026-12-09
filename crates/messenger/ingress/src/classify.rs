// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Wire event → `Inbound`. Pure with respect to storage; the only input
//! besides the event is what opens gift wraps: the optional signer and,
//! for a wrap whose outer layer is the hybrid one, the post-quantum key of
//! this device (`messenger_giftwrap`).

pub use messenger_core::envelope::{KIND_GROUP_JOURNAL, KIND_GROUP_KEY_PAGE};
use messenger_core::envelope::{KIND_GROUP_TYPING, KIND_OWN_RUMOR, KIND_PEER_NOTE_RUMOR, KIND_TYPING_WRAP, TAG_SERVER};
use messenger_core::inbound::Envelope as WireEnvelope;
/// Re-exported: ingress filters and skips beats by these, the presence
/// crate builds them; both take them from core.
pub use messenger_core::presence::{FOCUS_D, KIND_PRESENCE, PRESENCE_D};
pub use messenger_core::relations::{relations_page, KIND_RELATIONS, RELATIONS_D};
/// Re-exported as the others: the runtime builds the record, ingress reads it.
pub use messenger_core::pqkey::KIND_PQ_KEY;
use messenger_core::{ChannelInbound, DmInbound, EventId, GroupInbound, Inbound, MetaInbound, PubKey, RawEvent, Timestamp};
use messenger_giftwrap::{Kems, Unopened};
use nostr::key::Keys;
use nostr::prelude::*;

pub const KIND_PROFILE: u16 = 0;
pub const KIND_FOLLOWS: u16 = 3;
pub const KIND_GROUP_MESSAGE: u16 = 9;
pub const KIND_DM_RUMOR: u16 = 14;
pub const KIND_GIFT_WRAP: u16 = 1059;
pub const KIND_RELAY_LIST: u16 = 10002;
pub const KIND_DM_RELAYS: u16 = 10050;
pub const CHANNEL_KINDS: &[u16] = &[40, 41, 42, 43, 44, 1111];

/// What a wire event is, or that it is a gift wrap that waits.
// One value per event, taken apart at once by the loop: a box around the
// event would be an allocation for each, to save nothing that is kept.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum Classified {
    Is(Inbound),
    /// A hybrid gift wrap to me that this device cannot open now: it holds
    /// no post-quantum secret, or the one it holds does not open it
    /// (`messenger_giftwrap::Unopened::Sealed`). The ingress keeps it
    /// (`msg_pq_pending`) and tries again when the secret changes.
    Sealed,
}

/// Why [`classify`] ignores a wrap that [`classify_sealed`] calls
/// [`Classified::Sealed`].
pub const REASON_SEALED: &str = "hybrid gift wrap waits for the post-quantum secret";

/// Classify one event. `keys` is the local identity; without it gift wraps
/// are ignored (not an error: the host may be locked). `pq`: the
/// post-quantum keys of this device (`messenger_giftwrap::Kems`: one
/// `Option<&KemSecret>`, or all a device holds, the earlier ones after
/// the key of now), which a hybrid wrap needs beside the
/// keys; a hybrid wrap that does not open is ignored here
/// ([`REASON_SEALED`]) — whoever keeps such wraps asks [`classify_sealed`].
pub fn classify<'a>(raw: &RawEvent, keys: Option<&Keys>, pq: impl Into<Kems<'a>>) -> Inbound {
    match classify_sealed(raw, keys, pq) {
        Classified::Is(inbound) => inbound,
        Classified::Sealed => Inbound::ignored(KIND_GIFT_WRAP, REASON_SEALED),
    }
}

/// [`classify`], telling apart the hybrid gift wrap to me that does not
/// open now ([`Classified::Sealed`]) from what nothing will ever open.
pub fn classify_sealed<'a>(raw: &RawEvent, keys: Option<&Keys>, pq: impl Into<Kems<'a>>) -> Classified {
    classify_noting_earlier(raw, keys, pq).0
}

/// [`classify_sealed`], and whether the gift wrap of a direct message
/// or a note opened with a key of a secret this device held before, not
/// with the key of now (`messenger_giftwrap::Opened::earlier`, decision
/// D21), its rumor dated after that key was replaced here: what the
/// ingress counts (`pq.opened_earlier`). `false` for everything else, a
/// wrap ignored after it opened included.
pub fn classify_noting_earlier<'a>(raw: &RawEvent, keys: Option<&Keys>, pq: impl Into<Kems<'a>>) -> (Classified, bool) {
    let pq = pq.into();
    let event: Event = match serde_json::from_value(raw.json.clone()) {
        Ok(e) => e,
        Err(e) => return (Classified::Is(Inbound::ignored(raw.kind, format!("unparseable event: {e}"))), false),
    };
    if event.verify().is_err() {
        return (Classified::Is(Inbound::ignored(raw.kind, "invalid signature")), false);
    }
    let envelope = WireEnvelope { wire_id: raw.id.clone(), source: raw.source.clone(), wire_created_at: raw.created_at };
    if raw.kind == KIND_GIFT_WRAP {
        let mut earlier = false;
        let classified = classify_gift_wrap(&event, envelope, keys, pq, &mut earlier);
        return (classified, earlier);
    }
    (Classified::Is(classify_other(raw, &event, envelope, keys)), false)
}

/// Everything that is no gift wrap.
fn classify_other(raw: &RawEvent, event: &Event, envelope: WireEnvelope, keys: Option<&Keys>) -> Inbound {
    match raw.kind {
        KIND_TYPING_WRAP => classify_typing_wrap(event, envelope, keys),
        KIND_GROUP_MESSAGE => classify_group(event, envelope, KIND_GROUP_MESSAGE),
        KIND_GROUP_JOURNAL => classify_group(event, envelope, KIND_GROUP_JOURNAL),
        // A page is taken by its id, which the operation it belongs to
        // names under its author's signature: the id is that of the event
        // as verified above, whatever the carrier said it was.
        KIND_GROUP_KEY_PAGE => match EventId::parse(&event.id.to_hex()) {
            Some(wire_id) => classify_group(event, WireEnvelope { wire_id, ..envelope }, KIND_GROUP_KEY_PAGE),
            None => Inbound::ignored(raw.kind, "event id"),
        },
        KIND_GROUP_TYPING => classify_group(event, envelope, KIND_GROUP_TYPING),
        KIND_PROFILE => Inbound::Meta(MetaInbound::Profile {
            author: pk(&event.pubkey),
            created_at: ts(event.created_at),
            content: event.content.clone(),
        }),
        KIND_FOLLOWS => Inbound::Meta(MetaInbound::Follows {
            author: pk(&event.pubkey),
            created_at: ts(event.created_at),
            follows: event
                .tags
                .iter()
                .filter(|t| t.kind() == "p")
                .filter_map(|t| t.as_slice().get(1))
                .filter_map(|s| PubKey::parse(s))
                .collect(),
        }),
        KIND_RELAY_LIST => Inbound::Meta(MetaInbound::RelayList {
            author: pk(&event.pubkey),
            created_at: ts(event.created_at),
            relays: event
                .tags
                .iter()
                .filter(|t| t.kind() == "r")
                .filter_map(|t| {
                    let s = t.as_slice();
                    Some((s.get(1)?.clone(), s.get(2).cloned()))
                })
                .collect(),
            via: raw.source.relay_url().cloned(),
        }),
        KIND_DM_RELAYS => Inbound::Meta(MetaInbound::DmRelays {
            author: pk(&event.pubkey),
            created_at: ts(event.created_at),
            relays: event
                .tags
                .iter()
                .filter(|t| t.kind() == "relay")
                .filter_map(|t| t.as_slice().get(1).cloned())
                .collect(),
            via: raw.source.relay_url().cloned(),
        }),
        KIND_PRESENCE => classify_presence(event),
        KIND_RELATIONS => classify_relations(event, keys),
        // The key record of an account: the signature is checked above and
        // the author is the signer; the content is read by the runtime, which
        // drops a record that does not parse.
        KIND_PQ_KEY => Inbound::Meta(MetaInbound::PqKey {
            author: pk(&event.pubkey),
            id: EventId::parse(&event.id.to_hex()).expect("nostr event ids are 64 hex chars"),
            created_at: ts(event.created_at),
            content: event.content.clone(),
        }),
        k if CHANNEL_KINDS.contains(&k) => Inbound::Channel(ChannelInbound { envelope, kind: k }),
        k => Inbound::ignored(k, "no handler for kind"),
    }
}

/// A gift wrap (kind 1059): opened in either form of its outer layer by
/// `messenger_giftwrap::open`, the one way a wrap is opened. `earlier`
/// is set when it is handed on, a key of before opened it, and its rumor
/// is dated after that key was replaced here (a time not known: not set):
/// a wrap sealed while the key was still the key of now and fetched late
/// is no sign that somebody still seals to it (the review of task 5б,
/// row 84).
fn classify_gift_wrap(event: &Event, envelope: WireEnvelope, keys: Option<&Keys>, pq: Kems<'_>, earlier: &mut bool) -> Classified {
    let ignored = |reason: &str| Classified::Is(Inbound::ignored(KIND_GIFT_WRAP, reason));
    let Some(keys) = keys else {
        return ignored("no signer to open gift wrap");
    };
    let me = keys.public_key();
    let addressed_to_me = event
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .filter_map(|t| t.as_slice().get(1))
        .any(|p| p == &me.to_hex());
    if !addressed_to_me {
        return ignored("gift wrap not addressed to us");
    }
    let unwrapped = match messenger_giftwrap::open(keys, pq, event) {
        Ok(u) => u,
        // Addressed to me and framed as hybrid: kept, not dropped.
        Err(Unopened::Sealed) => return Classified::Sealed,
        Err(Unopened::Refused(_)) => return ignored("gift wrap does not open with our key"),
    };
    let rumor = unwrapped.rumor;
    // A note from one of my devices to the others: only I can seal one.
    let own_note = rumor.kind.as_u16() == KIND_OWN_RUMOR && unwrapped.sender == me;
    // A note from a peer may come from anybody; who may send one is for the
    // DM service to decide, as for a message.
    let peer_note = rumor.kind.as_u16() == KIND_PEER_NOTE_RUMOR;
    if rumor.kind.as_u16() != KIND_DM_RUMOR && !own_note && !peer_note {
        return ignored(&format!("rumor kind {} is not a DM", rumor.kind.as_u16()));
    }
    // The seal is signed by the real sender; the rumor's pubkey must match it,
    // otherwise someone is forging the inner author.
    if rumor.pubkey != unwrapped.sender {
        return ignored("rumor author does not match seal signer");
    }
    // The id of a rumor is the hash of its fields (NIP-01), never the id
    // written beside them: messages are kept and deduplicated by it, so a
    // rumor that claims the id of somebody else's message would take its
    // place in the store before that message comes. With the author inside
    // the hash, and the author the signer of the seal, no other key can
    // own the id of a message. A rumor whose id is not its hash is nobody's.
    if rumor.verify_id().is_err() {
        return ignored("rumor id is not the hash of the rumor");
    }
    let Some(rumor_id) = EventId::parse(&rumor.compute_id().to_hex()) else {
        return ignored("rumor has no id");
    };
    let recipients: Vec<PubKey> = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .filter_map(|t| t.as_slice().get(1))
        .filter_map(|s| PubKey::parse(s))
        .collect();
    let reply_to = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "e")
        .filter_map(|t| t.as_slice().get(1))
        .filter_map(|s| EventId::parse(s))
        .next();
    // The private chat the sender files it under, if any: the DM service
    // takes it only for a server this device has.
    let srv = rumor.tags.iter().filter(|t| t.kind() == TAG_SERVER).filter_map(|t| t.as_slice().get(1)).next().cloned();
    *earlier = unwrapped.earlier && unwrapped.replaced_at.is_some_and(|at| rumor.created_at.as_secs() as i64 > at);
    Classified::Is(Inbound::Dm(DmInbound {
        envelope,
        rumor_id,
        sender: pk(&unwrapped.sender),
        recipients,
        created_at: ts(rumor.created_at),
        content: rumor.content,
        reply_to,
        rumor_kind: rumor.kind.as_u16(),
        srv,
        hybrid: unwrapped.hybrid,
    }))
}

/// The ephemeral wrap of a «typing» to me (`KIND_TYPING_WRAP`): opened by
/// hand, then the checks of a gift wrap, and handed on as the peer note
/// it carries (`KIND_PEER_NOTE_RUMOR`, envelope `typing`), so that the
/// chat takes it where it takes every note of a peer.
fn classify_typing_wrap(event: &Event, envelope: WireEnvelope, keys: Option<&Keys>) -> Inbound {
    let Some(keys) = keys else {
        return Inbound::ignored(KIND_TYPING_WRAP, "no signer to open a typing wrap");
    };
    let me = keys.public_key();
    let addressed_to_me = event.tags.iter().filter(|t| t.kind() == "p").filter_map(|t| t.as_slice().get(1)).any(|p| p == &me.to_hex());
    if !addressed_to_me {
        return Inbound::ignored(KIND_TYPING_WRAP, "typing wrap not addressed to us");
    }
    let (sender, rumor) = match crate::typing::unwrap_typing(keys, event) {
        Ok(opened) => opened,
        Err(e) => return Inbound::ignored(KIND_TYPING_WRAP, format!("typing wrap does not open: {e}")),
    };
    if rumor.kind.as_u16() != KIND_PEER_NOTE_RUMOR {
        return Inbound::ignored(KIND_TYPING_WRAP, format!("rumor kind {} is not a note", rumor.kind.as_u16()));
    }
    if rumor.verify_id().is_err() {
        return Inbound::ignored(KIND_TYPING_WRAP, "rumor id is not the hash of the rumor");
    }
    let Some(rumor_id) = EventId::parse(&rumor.compute_id().to_hex()) else {
        return Inbound::ignored(KIND_TYPING_WRAP, "rumor has no id");
    };
    let recipients: Vec<PubKey> = rumor.tags.iter().filter(|t| t.kind() == "p").filter_map(|t| t.as_slice().get(1)).filter_map(|s| PubKey::parse(s)).collect();
    let srv = rumor.tags.iter().filter(|t| t.kind() == TAG_SERVER).filter_map(|t| t.as_slice().get(1)).next().cloned();
    Inbound::Dm(DmInbound {
        envelope,
        rumor_id,
        sender: pk(&sender),
        recipients,
        created_at: ts(rumor.created_at),
        content: rumor.content,
        reply_to: None,
        rumor_kind: KIND_PEER_NOTE_RUMOR,
        srv,
        hybrid: false,
    })
}

/// A group event (kind 9), a word of the journal of a group
/// (`KIND_GROUP_JOURNAL`), a page of key envelopes (`KIND_GROUP_KEY_PAGE`),
/// or its ephemeral twin (`KIND_GROUP_TYPING`): the same shape, told apart
/// by `kind`.
fn classify_group(event: &Event, envelope: WireEnvelope, kind: u16) -> Inbound {
    let group_id = event
        .tags
        .iter()
        .filter(|t| t.kind() == "h")
        .filter_map(|t| t.as_slice().get(1))
        .next()
        .cloned();
    let Some(group_id) = group_id else {
        return Inbound::ignored(kind, "group message without h tag");
    };
    let key_id = event
        .tags
        .iter()
        .filter(|t| t.kind() == "k")
        .filter_map(|t| t.as_slice().get(1))
        .next()
        .cloned();
    let reply_to = event
        .tags
        .iter()
        .filter(|t| t.kind() == "e")
        .filter_map(|t| t.as_slice().get(1))
        .filter_map(|s| EventId::parse(s))
        .next();
    Inbound::Group(GroupInbound {
        envelope,
        group_id,
        sender: pk(&event.pubkey),
        created_at: ts(event.created_at),
        kind,
        key_id,
        ciphertext: event.content.clone(),
        reply_to,
    })
}

/// A beat or a focus event of our own `d` only: other clients use the same
/// kind for a song or a mood. The expiration is kept as given; the handler
/// decides what a missing one means. A focus event stays sealed: only the
/// presence crate has the key to its content.
fn classify_presence(event: &Event) -> Inbound {
    let d = event.tags.iter().find(|t| t.kind() == "d").and_then(|t| t.as_slice().get(1));
    let expires_at = event
        .tags
        .iter()
        .find(|t| t.kind() == "expiration")
        .and_then(|t| t.as_slice().get(1))
        .and_then(|s| s.parse::<i64>().ok())
        .map(Timestamp);
    let (author, created_at) = (pk(&event.pubkey), ts(event.created_at));
    match d.map(String::as_str) {
        Some(PRESENCE_D) => Inbound::Meta(MetaInbound::Presence { author, created_at, expires_at }),
        Some(FOCUS_D) => Inbound::Meta(MetaInbound::Focus {
            author,
            id: EventId::parse(&event.id.to_hex()).expect("nostr event ids are 64 hex chars"),
            created_at,
            expires_at,
            content: event.content.clone(),
        }),
        _ => Inbound::ignored(KIND_PRESENCE, "presence status of another client"),
    }
}

/// The snapshot of my relations: application data of my own key under
/// our `d` only. The same kind carries other clients' data and the open
/// event of a link code (signed by a key of one procedure); anybody else's
/// list, under our `d` or not, is not mine to read. Without the keys
/// nothing of it can be read, as for a gift wrap.
fn classify_relations(event: &Event, keys: Option<&Keys>) -> Inbound {
    let Some(keys) = keys else {
        return Inbound::ignored(KIND_RELATIONS, "no signer to read application data");
    };
    if event.pubkey != keys.public_key() {
        return Inbound::ignored(KIND_RELATIONS, "application data of another key");
    }
    let Some(page) = event.tags.identifier().and_then(|d| relations_page(&d)) else {
        return Inbound::ignored(KIND_RELATIONS, "application data of another kind");
    };
    Inbound::Meta(MetaInbound::Relations {
        author: pk(&event.pubkey),
        id: EventId::parse(&event.id.to_hex()).expect("nostr event ids are 64 hex chars"),
        created_at: ts(event.created_at),
        page,
        content: event.content.clone(),
    })
}

fn pk(p: &PublicKey) -> PubKey {
    PubKey::parse(&p.to_hex()).expect("nostr public keys are 64 hex chars")
}

fn ts(t: nostr::types::Timestamp) -> Timestamp {
    Timestamp(t.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_core::{EventSource, RelayUrl};
    use nostr::nips::nip17::PrivateDirectMessageBuilder;

    fn raw_of(event: &Event) -> RawEvent {
        RawEvent {
            id: EventId::parse(&event.id.to_hex()).unwrap(),
            kind: event.kind.as_u16(),
            pubkey: PubKey::parse(&event.pubkey.to_hex()).unwrap(),
            created_at: Timestamp(event.created_at.as_secs() as i64),
            json: serde_json::to_value(event).unwrap(),
            source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
        }
    }

    #[test]
    fn dm_gift_wrap_opens_for_the_recipient_only() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let eve = Keys::generate();
        let wrap = PrivateDirectMessageBuilder::new(bob.public_key(), r#"{"v":1,"t":"text","text":"hi"}"#)
            .finalize(&alice)
            .unwrap();
        let raw = raw_of(&wrap);

        match classify(&raw, Some(&bob), None) {
            Inbound::Dm(dm) => {
                assert_eq!(dm.sender.as_hex(), alice.public_key().to_hex());
                assert_eq!(dm.content, r#"{"v":1,"t":"text","text":"hi"}"#);
                assert!(dm.recipients.iter().any(|p| p.as_hex() == bob.public_key().to_hex()));
                assert_eq!(dm.envelope.wire_id, raw.id);
                assert!(dm.created_at.secs() > 0);
                assert!(!dm.hybrid, "a NIP-44 wrap");
            }
            other => panic!("expected Dm, got {other:?}"),
        }
        assert!(matches!(classify(&raw, Some(&eve), None), Inbound::Ignored { .. }), "not addressed to eve");
        assert!(matches!(classify(&raw, None, None), Inbound::Ignored { .. }), "no signer");
    }

    fn kem_of(byte: u8) -> messenger_giftwrap::KemSecret {
        veydan_pq::AccountSecret::from_bytes([byte; 32]).kem()
    }

    /// The opening every reader of a wrap shares: a hybrid wrap to me is
    /// the message it carries with the nsec and the secret of the account
    /// together, waits with the nsec alone or with another secret, and is
    /// nothing at all for somebody else.
    #[test]
    fn a_hybrid_wrap_opens_with_both_keys_waits_with_one_and_is_nothing_for_another() {
        let (alice, bob, eve) = (Keys::generate(), Keys::generate(), Keys::generate());
        let kem = kem_of(1);
        let content = r#"{"v":1,"t":"text","text":"hi"}"#;
        let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, content).tag(Tag::public_key(bob.public_key())).finalize_unsigned(alice.public_key());
        rumor.ensure_id();
        let wrap = messenger_giftwrap::gift_wrap(&alice, &bob.public_key(), Some(kem.public_key()), rumor, vec![]).unwrap();
        let raw = raw_of(&wrap);

        match classify(&raw, Some(&bob), Some(&kem)) {
            Inbound::Dm(dm) => {
                assert_eq!(dm.sender.as_hex(), alice.public_key().to_hex());
                assert_eq!((dm.content.as_str(), dm.rumor_kind), (content, KIND_DM_RUMOR));
                assert_eq!(dm.envelope.wire_id, raw.id);
                assert!(dm.hybrid, "the handlers hear how the wrap came");
            }
            other => panic!("expected Dm, got {other:?}"),
        }
        // The nsec alone, and the nsec with the secret of another generation.
        for held in [None, Some(kem_of(2))] {
            assert!(matches!(classify_sealed(&raw, Some(&bob), held.as_ref()), Classified::Sealed));
            match classify(&raw, Some(&bob), held.as_ref()) {
                Inbound::Ignored { reason, .. } => assert_eq!(reason, REASON_SEALED),
                other => panic!("expected Ignored, got {other:?}"),
            }
        }
        // Not addressed to eve: nothing to wait for, with any key.
        assert!(matches!(classify_sealed(&raw, Some(&eve), Some(&kem)), Classified::Is(Inbound::Ignored { .. })));
        // Locked: nothing is opened and nothing waits.
        assert!(matches!(classify_sealed(&raw, None, Some(&kem)), Classified::Is(Inbound::Ignored { .. })));
        // A «typing» framed as hybrid is nobody's: that kind stays NIP-44.
        let mut note = EventBuilder::new(Kind::from(KIND_PEER_NOTE_RUMOR), r#"{"v":1,"t":"typing","ttl":6}"#)
            .tag(Tag::public_key(bob.public_key()))
            .finalize_unsigned(alice.public_key());
        note.ensure_id();
        let seal = messenger_giftwrap::seal_of(&alice, &bob.public_key(), note).unwrap();
        let typing = messenger_giftwrap::outer(
            &Keys::generate(),
            &bob.public_key(),
            Some(kem.public_key()),
            &seal,
            Kind::from(KIND_TYPING_WRAP),
            vec![Tag::public_key(bob.public_key())],
            nostr::types::Timestamp::now(),
        )
        .unwrap();
        assert!(matches!(classify_sealed(&raw_of(&typing), Some(&bob), Some(&kem)), Classified::Is(Inbound::Ignored { .. })));
    }

    /// A kind 30078 of `author` under `d`.
    fn app_data(author: &Keys, d: &str) -> Event {
        EventBuilder::new(Kind::from(KIND_RELATIONS), "ciphertext").tag(Tag::identifier(d)).finalize(author).unwrap()
    }

    #[test]
    fn the_snapshot_of_my_relations_is_mine_under_our_d_only() {
        let me = Keys::generate();
        let other = Keys::generate();
        match classify(&raw_of(&app_data(&me, RELATIONS_D)), Some(&me), None) {
            Inbound::Meta(MetaInbound::Relations { author, page, content, .. }) => {
                assert_eq!(author.as_hex(), me.public_key().to_hex());
                assert_eq!((page, content.as_str()), (0, "ciphertext"));
            }
            other => panic!("expected the header, got {other:?}"),
        }
        match classify(&raw_of(&app_data(&me, "veydan.relations.v1.7")), Some(&me), None) {
            Inbound::Meta(MetaInbound::Relations { page: 7, .. }) => {}
            other => panic!("expected page 7, got {other:?}"),
        }
        let ignored = |e: &Event, keys: Option<&Keys>| matches!(classify(&raw_of(e), keys, None), Inbound::Ignored { kind: KIND_RELATIONS, .. });
        assert!(ignored(&app_data(&other, RELATIONS_D), Some(&me)), "somebody else's list");
        assert!(ignored(&app_data(&me, "veydan.relations.v1.16"), Some(&me)), "past the last page");
        assert!(ignored(&app_data(&me, &"ab".repeat(32)), Some(&me)), "a link code");
        assert!(ignored(&app_data(&me, RELATIONS_D), None), "no keys to read it");
    }

    /// A rumor of `KIND_OWN_RUMOR` wrapped by `author` to `to`.
    fn own_note(author: &Keys, to: &Keys) -> Event {
        let rumor = EventBuilder::new(Kind::from(KIND_OWN_RUMOR), r#"{"v":1,"t":"own.read","chat":"dm:x","at":1}"#)
            .tag(Tag::public_key(to.public_key()))
            .finalize_unsigned(author.public_key());
        nostr::nips::nip59::GiftWrapBuilder::new(to.public_key(), rumor).finalize(author).unwrap()
    }

    #[test]
    fn notes_between_my_devices_come_from_me_only() {
        let me = Keys::generate();
        let eve = Keys::generate();
        match classify(&raw_of(&own_note(&me, &me)), Some(&me), None) {
            Inbound::Dm(dm) => {
                assert_eq!(dm.rumor_kind, KIND_OWN_RUMOR);
                assert_eq!(dm.sender.as_hex(), me.public_key().to_hex());
            }
            other => panic!("expected Dm, got {other:?}"),
        }
        assert!(matches!(classify(&raw_of(&own_note(&eve, &me)), Some(&me), None), Inbound::Ignored { .. }), "sealed by someone else");
    }

    /// A rumor of `kind` wrapped by `author` to `to`.
    fn rumor_of_kind(kind: u16, author: &Keys, to: &Keys) -> Event {
        let rumor = EventBuilder::new(Kind::from(kind), r#"{"v":1,"t":"receipt.read","at":1}"#)
            .tag(Tag::public_key(to.public_key()))
            .finalize_unsigned(author.public_key());
        nostr::nips::nip59::GiftWrapBuilder::new(to.public_key(), rumor).finalize(author).unwrap()
    }

    #[test]
    fn a_note_from_a_peer_comes_from_anybody_and_nothing_else_does() {
        let me = Keys::generate();
        let stranger = Keys::generate();
        match classify(&raw_of(&rumor_of_kind(KIND_PEER_NOTE_RUMOR, &stranger, &me)), Some(&me), None) {
            Inbound::Dm(dm) => {
                assert_eq!(dm.rumor_kind, KIND_PEER_NOTE_RUMOR);
                assert_eq!(dm.sender.as_hex(), stranger.public_key().to_hex());
                assert_eq!(dm.content, r#"{"v":1,"t":"receipt.read","at":1}"#);
            }
            other => panic!("expected Dm, got {other:?}"),
        }
        assert!(
            matches!(classify(&raw_of(&rumor_of_kind(KIND_OWN_RUMOR, &stranger, &me)), Some(&me), None), Inbound::Ignored { .. }),
            "a note between my devices is still mine only"
        );
        assert!(
            matches!(classify(&raw_of(&rumor_of_kind(15, &stranger, &me)), Some(&me), None), Inbound::Ignored { .. }),
            "any other kind is not a DM"
        );
    }

    /// The ephemeral wrap of a «typing» by `author` to `to`, as
    /// `messenger_dm::wrap::wrap_typing` makes it (the dm crate is not a
    /// dependency here: the same three layers by hand).
    fn typing_wrap(author: &Keys, to: &Keys, rumor_kind: u16) -> Event {
        let mut rumor = EventBuilder::new(Kind::from(rumor_kind), r#"{"v":1,"t":"typing","ttl":6}"#)
            .tag(Tag::public_key(to.public_key()))
            .finalize_unsigned(author.public_key());
        rumor.ensure_id();
        let seal = nostr::nips::nip59::GiftWrapSealBuilder::new(rumor, to.public_key()).finalize(author).unwrap();
        let once = Keys::generate();
        let content = nostr::nips::nip44::encrypt(once.secret_key(), &to.public_key(), seal.as_json(), nostr::nips::nip44::Version::default()).unwrap();
        EventBuilder::new(Kind::from(KIND_TYPING_WRAP), content).tag(Tag::public_key(to.public_key())).finalize(&once).unwrap()
    }

    #[test]
    fn a_typing_wrap_is_the_peer_note_it_carries_and_opens_for_its_receiver_only() {
        let me = Keys::generate();
        let bot = Keys::generate();
        match classify(&raw_of(&typing_wrap(&bot, &me, KIND_PEER_NOTE_RUMOR)), Some(&me), None) {
            Inbound::Dm(dm) => {
                assert_eq!(dm.rumor_kind, KIND_PEER_NOTE_RUMOR);
                assert_eq!(dm.sender.as_hex(), bot.public_key().to_hex());
                assert_eq!(dm.content, r#"{"v":1,"t":"typing","ttl":6}"#);
            }
            other => panic!("expected Dm, got {other:?}"),
        }
        let eve = Keys::generate();
        assert!(matches!(classify(&raw_of(&typing_wrap(&bot, &me, KIND_PEER_NOTE_RUMOR)), Some(&eve), None), Inbound::Ignored { .. }), "not addressed to eve");
        assert!(matches!(classify(&raw_of(&typing_wrap(&bot, &me, KIND_DM_RUMOR)), Some(&me), None), Inbound::Ignored { .. }), "a message under the ephemeral kind is nothing");
        assert!(matches!(classify(&raw_of(&typing_wrap(&bot, &me, KIND_PEER_NOTE_RUMOR)), None, None), Inbound::Ignored { .. }), "no signer, no opening");
    }

    /// A message of `author` to `to` whose rumor is `rumor`, as its wrap.
    fn wrapped(author: &Keys, to: &Keys, rumor: UnsignedEvent) -> Event {
        nostr::nips::nip59::GiftWrapBuilder::new(to.public_key(), rumor).finalize(author).unwrap()
    }

    #[test]
    fn the_id_of_a_rumor_is_its_hash_and_a_claimed_one_is_ignored() {
        let bot = Keys::generate();
        let eve = Keys::generate();
        let me = Keys::generate();
        let message = |author: &Keys, content: &str| {
            EventBuilder::new(Kind::from(KIND_DM_RUMOR), content)
                .tag(Tag::public_key(me.public_key()))
                .custom_created_at(nostr::types::Timestamp::from(1_791_012_345u64))
                .finalize_unsigned(author.public_key())
        };
        // A card of the bot, and the id only the bot's key can give it.
        let card = message(&bot, r#"{"v":1,"t":"recovery.requested","request_id":"9c"}"#);
        let card_id = card.compute_id();
        match classify(&raw_of(&wrapped(&bot, &me, card.clone())), Some(&me), None) {
            Inbound::Dm(dm) => assert_eq!(dm.rumor_id.as_hex(), card_id.to_hex()),
            other => panic!("expected Dm, got {other:?}"),
        }
        // Somebody else claims that id for a rumor of their own, to stand in
        // the store where the card would: not a message at all.
        let mut forged = message(&eve, r#"{"v":1,"t":"delete","target":"x"}"#);
        forged.id = Some(card_id);
        match classify(&raw_of(&wrapped(&eve, &me, forged)), Some(&me), None) {
            Inbound::Ignored { reason, .. } => assert!(reason.contains("hash"), "{reason}"),
            other => panic!("expected Ignored, got {other:?}"),
        }
        // The bot's own rumor under a wrong id is not taken either, and one
        // sent without an id gets the hash.
        let mut wrong = card.clone();
        wrong.id = Some(message(&eve, "x").compute_id());
        assert!(matches!(classify(&raw_of(&wrapped(&bot, &me, wrong)), Some(&me), None), Inbound::Ignored { .. }));
        let mut bare = card;
        bare.id = None;
        match classify(&raw_of(&wrapped(&bot, &me, bare)), Some(&me), None) {
            Inbound::Dm(dm) => assert_eq!(dm.rumor_id.as_hex(), card_id.to_hex()),
            other => panic!("expected Dm, got {other:?}"),
        }
    }

    #[test]
    fn tampered_signature_and_unknown_kinds_are_ignored() {
        let k = Keys::generate();
        let ev = EventBuilder::new(Kind::from(1u16), "note").finalize(&k).unwrap();
        let mut raw = raw_of(&ev);
        assert!(matches!(classify(&raw, None, None), Inbound::Ignored { kind: 1, .. }));
        raw.json["content"] = serde_json::Value::String("changed".into());
        match classify(&raw, None, None) {
            Inbound::Ignored { reason, .. } => assert!(reason.contains("signature")),
            other => panic!("{other:?}"),
        }
    }

    /// The key record goes to the runtime as it is, with its author and
    /// id: the signature is the only check here, and a forged one is dropped.
    #[test]
    fn a_key_record_is_handed_on_with_its_author_and_a_forged_one_is_not() {
        let k = Keys::generate();
        let ev = EventBuilder::new(Kind::from(KIND_PQ_KEY), "{\"v\":1}").finalize(&k).unwrap();
        let mut raw = raw_of(&ev);
        match classify(&raw, None, None) {
            Inbound::Meta(MetaInbound::PqKey { author, id, created_at, content }) => {
                assert_eq!(author.as_hex(), k.public_key().to_hex());
                assert_eq!(id.as_hex(), ev.id.to_hex());
                assert_eq!(created_at.secs(), ev.created_at.as_secs() as i64);
                assert_eq!(content, "{\"v\":1}");
            }
            other => panic!("{other:?}"),
        }
        assert!(crate::r#loop::is_transient(KIND_PQ_KEY), "every copy confirms the key");
        raw.json["content"] = serde_json::Value::String("{\"v\":2}".into());
        assert!(matches!(classify(&raw, None, None), Inbound::Ignored { .. }));
    }

    #[test]
    fn meta_kinds_are_parsed() {
        let k = Keys::generate();
        let follow = Keys::generate();
        let profile = EventBuilder::new(Kind::from(0u16), r#"{"name":"a"}"#).finalize(&k).unwrap();
        assert!(matches!(classify(&raw_of(&profile), None, None), Inbound::Meta(MetaInbound::Profile { .. })));

        let follows = EventBuilder::new(Kind::from(3u16), "")
            .tag(Tag::public_key(follow.public_key()))
            .finalize(&k)
            .unwrap();
        match classify(&raw_of(&follows), None, None) {
            Inbound::Meta(MetaInbound::Follows { follows, .. }) => {
                assert_eq!(follows.len(), 1);
                assert_eq!(follows[0].as_hex(), follow.public_key().to_hex());
            }
            other => panic!("{other:?}"),
        }

        let relays = EventBuilder::new(Kind::from(10002u16), "")
            .tag(Tag::parse(["r", "wss://a.example", "read"]).unwrap())
            .tag(Tag::parse(["r", "wss://b.example"]).unwrap())
            .finalize(&k)
            .unwrap();
        match classify(&raw_of(&relays), None, None) {
            Inbound::Meta(MetaInbound::RelayList { relays, .. }) => {
                assert_eq!(relays.len(), 2);
                assert_eq!(relays[0], ("wss://a.example".to_string(), Some("read".to_string())));
                assert_eq!(relays[1].1, None);
            }
            other => panic!("{other:?}"),
        }
    }

    fn beat(k: &Keys, d: &str, expiration: Option<&str>) -> Event {
        let mut b = EventBuilder::new(Kind::from(KIND_PRESENCE), "")
            .tag(Tag::parse(["d", d]).unwrap())
            .custom_created_at(nostr::types::Timestamp::from(1_759_700_000u64));
        if let Some(e) = expiration {
            b = b.tag(Tag::parse(["expiration", e]).unwrap());
        }
        b.finalize(k).unwrap()
    }

    #[test]
    fn a_presence_beat_of_ours_is_meta_with_its_expiration() {
        let k = Keys::generate();
        match classify(&raw_of(&beat(&k, PRESENCE_D, Some("1759700080"))), None, None) {
            Inbound::Meta(MetaInbound::Presence { author, created_at, expires_at }) => {
                assert_eq!(author.as_hex(), k.public_key().to_hex());
                assert_eq!(created_at, Timestamp(1_759_700_000));
                assert_eq!(expires_at, Some(Timestamp(1_759_700_080)));
            }
            other => panic!("expected Meta::Presence, got {other:?}"),
        }
    }

    #[test]
    fn a_presence_beat_without_a_good_expiration_has_none() {
        let k = Keys::generate();
        for exp in [None, Some("soon"), Some("")] {
            match classify(&raw_of(&beat(&k, PRESENCE_D, exp)), None, None) {
                Inbound::Meta(MetaInbound::Presence { expires_at, .. }) => assert_eq!(expires_at, None, "{exp:?}"),
                other => panic!("expected Meta::Presence, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_status_of_another_client_is_ignored() {
        let k = Keys::generate();
        for d in ["general", "music", ""] {
            assert!(
                matches!(classify(&raw_of(&beat(&k, d, Some("1759700080"))), None, None), Inbound::Ignored { kind: KIND_PRESENCE, .. }),
                "d = {d:?}"
            );
        }
        let no_d = EventBuilder::new(Kind::from(KIND_PRESENCE), "").finalize(&k).unwrap();
        assert!(matches!(classify(&raw_of(&no_d), None, None), Inbound::Ignored { .. }), "no d at all");
    }

    /// The focus event (ROO-1275: `d = veydan-focus`, the chat I am in,
    /// sealed) shares the kind of a beat and is not taken for one, with or
    /// without the keys: it goes to the presence crate as it came, sealed,
    /// with its id, which tells this device's own copy (D2).
    #[test]
    fn a_focus_event_is_not_a_beat() {
        let me = Keys::generate();
        let author = Keys::generate();
        let focus = EventBuilder::new(Kind::from(KIND_PRESENCE), "AhER…sealed…")
            .tag(Tag::parse(["d", FOCUS_D]).unwrap())
            .tag(Tag::parse(["expiration", "1759700080"]).unwrap())
            .custom_created_at(nostr::types::Timestamp::from(1_759_700_000u64))
            .finalize(&author)
            .unwrap();
        for keys in [None, Some(&me)] {
            match classify(&raw_of(&focus), keys, None) {
                Inbound::Meta(MetaInbound::Focus { author: a, id, created_at, expires_at, content }) => {
                    assert_eq!(a.as_hex(), author.public_key().to_hex());
                    assert_eq!(id.as_hex(), focus.id.to_hex());
                    assert_eq!(created_at, Timestamp(1_759_700_000));
                    assert_eq!(expires_at, Some(Timestamp(1_759_700_080)));
                    assert_eq!(content, "AhER…sealed…");
                }
                other => panic!("expected Meta::Focus, got {other:?}"),
            }
        }
        assert!(crate::is_transient(KIND_PRESENCE), "and it is never kept in events_raw");
    }

    /// A page of key envelopes of a group: a group event of its own kind,
    /// known by the id its signature covers and by nothing a carrier says,
    /// since the operation it belongs to names it by that id.
    #[test]
    fn a_page_of_key_envelopes_is_a_group_event_under_the_id_its_signature_covers() {
        let k = Keys::generate();
        let page = EventBuilder::new(Kind::from(KIND_GROUP_KEY_PAGE), "cipher")
            .tag(Tag::parse(["h", "group1"]).unwrap())
            .tag(Tag::parse(["k", "abc"]).unwrap())
            .finalize(&k)
            .unwrap();
        let mut raw = raw_of(&page);
        match classify(&raw, None, None) {
            Inbound::Group(g) => {
                assert_eq!((g.kind, g.group_id.as_str(), g.key_id.as_deref(), g.ciphertext.as_str()), (1010, "group1", Some("abc"), "cipher"));
                assert_eq!(g.envelope.wire_id, raw.id);
            }
            other => panic!("{other:?}"),
        }
        // The carrier names another id: the event's own is taken.
        raw.id = EventId::parse(&"7".repeat(64)).unwrap();
        match classify(&raw, None, None) {
            Inbound::Group(g) => assert_eq!(g.envelope.wire_id.as_hex(), page.id.to_hex()),
            other => panic!("{other:?}"),
        }
        // Another content under the id of the page is no event at all.
        raw.json["content"] = serde_json::json!("another cipher");
        assert!(matches!(classify(&raw, None, None), Inbound::Ignored { kind: 1010, .. }));
        assert!(crate::is_transient(KIND_GROUP_KEY_PAGE), "asked for when needed, never remembered as seen");
    }

    #[test]
    fn group_message_needs_h_tag() {
        let k = Keys::generate();
        let no_h = EventBuilder::new(Kind::from(9u16), "cipher").finalize(&k).unwrap();
        assert!(matches!(classify(&raw_of(&no_h), None, None), Inbound::Ignored { kind: 9, .. }));
        let with_h = EventBuilder::new(Kind::from(9u16), "cipher")
            .tag(Tag::parse(["h", "group1"]).unwrap())
            .tag(Tag::parse(["k", "abc"]).unwrap())
            .finalize(&k)
            .unwrap();
        match classify(&raw_of(&with_h), None, None) {
            Inbound::Group(g) => {
                assert_eq!(g.group_id, "group1");
                assert_eq!(g.key_id.as_deref(), Some("abc"));
                assert_eq!(g.ciphertext, "cipher");
            }
            other => panic!("{other:?}"),
        }
    }
}
