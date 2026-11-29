// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! NIP-17 wrapping. One rumor, two gift wraps: one the peer can open, one
//! we can open (self-copy: history on our other devices and after a
//! relogin). Both carry the same rumor, so the rumor id identifies the
//! message everywhere.
//!
//! A wrap says on its outside whether it is worth a push: see
//! [`crate::pushtags`]. The copy for ourselves never is.

use crate::pushtags;
use crate::peer::DmPeer;
use messenger_core::envelope::{KIND_PEER_NOTE_RUMOR, KIND_TYPING_WRAP, TAG_SERVER, TYPING_TTL_SECS};
use messenger_core::outbound::WireEvent;
use messenger_core::{Envelope, EventId, MessengerError, Result};
use nostr::key::Keys;
use nostr::nips::nip44;
use nostr::nips::nip59::{GiftWrapBuilder, GiftWrapSealBuilder};
use nostr::prelude::*;

pub struct Wrapped {
    pub rumor_id: EventId,
    pub to_peer: WireEvent,
    /// `None` when the peer is ourselves (notes to self need one copy), or
    /// for a note to a peer that my devices need not see.
    pub to_self: Option<WireEvent>,
}

/// Is the peer's copy worth waking the peer's phone for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// A message: something for a person to read.
    Peer,
    /// A signal of the protocol: for the peer's app, not for the peer.
    Nobody,
    /// A call: the peer's phone rings now or never. The push server sends
    /// it at once, past the throttle of a chat, and keeps it for a minute,
    /// not a day (`["call", "1"]` on the outside; services/push/spec). The
    /// price: a relay sees that the wrap is a call, not what call.
    Call,
    /// The end of a ringing: a phone that rings for a call from a push,
    /// with the app not up, must hear that the call was taken on another
    /// device, declined, or given up by the caller, or it rings on until
    /// the invitation expires. The push server sends such a wrap at once
    /// too, past the throttle, for a minute, in place of the ringing it
    /// still holds (`["call", "0"]` on the outside); the phone opens it
    /// and stops ringing. For the copy to my own devices of `call.answer`,
    /// `call.decline`, `call.busy` and `call.end`, and for the peer's copy
    /// of `call.end`, `call.decline` and `call.busy`
    /// (`messenger-calls::service`). The price is the same as a call's:
    /// a relay sees that a call ended, not which or how.
    CallEnd,
}

/// `["call", "1"]`: the tag of a call on the outside of a wrap, and
/// `["call", "0"]` the end of one. Spelled here and in
/// `vpush-server::pipeline::classify`; the two must agree.
pub const CALL_TAG: &str = "call";
pub const CALL_RING: &str = "1";
pub const CALL_END: &str = "0";

fn call_tag(value: &str) -> Result<Tag> {
    Tag::parse([CALL_TAG, value]).map_err(crypto)
}

fn crypto(e: impl std::fmt::Display) -> MessengerError {
    MessengerError::Crypto(e.to_string())
}

/// A message to `peer`. The same as [`wrap_as`] with [`Wake::Peer`].
///
/// `peer` is the chat as well as the person (a `&PubKey` is the home
/// chat): the rumor of a private chat carries `["srv", <server id>]`
/// inside the seal ([`TAG_SERVER`]), so the receiver files it under that
/// chat whichever relay it comes by. Every wrap of a direct chat is built
/// here, so no rumor of a private chat leaves without it.
pub fn wrap(keys: &Keys, peer: impl Into<DmPeer>, content: &str, created_at: i64, reply_to: Option<&str>) -> Result<Wrapped> {
    wrap_as(keys, peer, content, created_at, reply_to, Wake::Peer)
}

pub fn wrap_as(
    keys: &Keys,
    peer: impl Into<DmPeer>,
    content: &str,
    created_at: i64,
    reply_to: Option<&str>,
    wake: Wake,
) -> Result<Wrapped> {
    wrap_kind(keys, &peer.into(), Kind::PrivateDirectMessage.as_u16(), content, created_at, reply_to, wake, Some(Wake::Nobody), None)
}

/// A message to `peer` that wakes the peer as a call ([`Wake::Call`]) and
/// is forgotten by the relays at `expiration` (NIP-40, on the outside of
/// both wraps): the invitation to a call, which rings a phone now or not
/// at all. With a self-copy, so my other devices know I called.
pub fn wrap_expiring(keys: &Keys, peer: impl Into<DmPeer>, content: &str, created_at: i64, expiration: i64) -> Result<Wrapped> {
    wrap_kind(keys, &peer.into(), Kind::PrivateDirectMessage.as_u16(), content, created_at, None, Wake::Call, Some(Wake::Nobody), Some(expiration))
}

/// A note to `peer` that is not a message (a receipt, a reaction, a key): a
/// rumor of `KIND_PEER_NOTE_RUMOR` that wakes nobody, on either copy. A copy
/// for myself only when asked: my other devices learn a receipt on their
/// own, a reaction they need. `expiration` (unix seconds) asks the relays,
/// on the outside of both wraps (NIP-40), to forget the note then.
pub fn wrap_note(
    keys: &Keys,
    peer: impl Into<DmPeer>,
    content: &str,
    created_at: i64,
    self_copy: bool,
    expiration: Option<i64>,
) -> Result<Wrapped> {
    wrap_note_as(keys, peer, content, created_at, expiration, Wake::Nobody, self_copy.then_some(Wake::Nobody))
}

/// A note to `peer` ([`wrap_note`]) with a word for the push server on
/// each copy: `peer_wake` on the peer's, `self_copy` on mine (`None`: no
/// copy). For the signals of a call that end a ringing ([`Wake::CallEnd`]):
/// the end of a call, my refusal or busy to the peer (both copies marked:
/// the peer's phone may hold the ringing from a push, my other devices
/// ring), my answer (the peer's copy quiet, since the peer's app that
/// calls is up, mine marked). A note never wakes as a message
/// ([`Wake::Peer`]): it is one of the protocol, and such a word is taken
/// as [`Wake::Nobody`].
pub fn wrap_note_as(
    keys: &Keys,
    peer: impl Into<DmPeer>,
    content: &str,
    created_at: i64,
    expiration: Option<i64>,
    peer_wake: Wake,
    self_copy: Option<Wake>,
) -> Result<Wrapped> {
    let as_note = |wake: Wake| if wake == Wake::Peer { Wake::Nobody } else { wake };
    wrap_kind(keys, &peer.into(), KIND_PEER_NOTE_RUMOR, content, created_at, None, as_note(peer_wake), self_copy.map(as_note), expiration)
}

/// `["srv", <id>]` for a rumor of the private chat on `server`.
fn server_tag(server: Option<&str>) -> Result<Option<Tag>> {
    server.map(|id| Tag::parse([TAG_SERVER, id]).map_err(crypto)).transpose()
}

/// `self_copy`: whether my other devices get a copy, and with what word
/// for the push server on it; the copy of a message or an invitation is
/// quiet ([`Wake::Nobody`]), the copy of a signal that ends a ringing is
/// marked ([`Wake::CallEnd`]).
#[allow(clippy::too_many_arguments)]
fn wrap_kind(
    keys: &Keys,
    peer: &DmPeer,
    kind: u16,
    content: &str,
    created_at: i64,
    reply_to: Option<&str>,
    wake: Wake,
    self_copy: Option<Wake>,
    expiration: Option<i64>,
) -> Result<Wrapped> {
    let receiver = PublicKey::from_hex(peer.key.as_hex()).map_err(crypto)?;
    let me = keys.public_key();
    let mut builder = EventBuilder::new(Kind::from(kind), content)
        .tag(Tag::public_key(receiver))
        .custom_created_at(nostr::types::Timestamp::from_secs(created_at.max(0) as u64));
    if let Some(id) = reply_to {
        builder = builder.tag(Tag::parse(["e", id]).map_err(crypto)?);
    }
    if let Some(tag) = server_tag(peer.server())? {
        builder = builder.tag(tag);
    }
    let mut rumor = builder.finalize_unsigned(me);
    rumor.ensure_id();
    let rumor_id = rumor
        .id
        .and_then(|id| EventId::parse(&id.to_hex()))
        .ok_or_else(|| MessengerError::Crypto("rumor has no id".into()))?;

    let expiration = expiration.map(|at| Tag::expiration(nostr::types::Timestamp::from_secs(at.max(0) as u64)));
    let seal = |to: PublicKey, wake: Wake| -> Result<WireEvent> {
        let mut outside = Vec::new();
        match wake {
            Wake::Peer => {}
            Wake::Nobody => outside.push(pushtags::silent_tag()?),
            Wake::Call => outside.push(call_tag(CALL_RING)?),
            Wake::CallEnd => outside.push(call_tag(CALL_END)?),
        }
        outside.extend(expiration.clone());
        let gift = GiftWrapBuilder::new(to, rumor.clone()).extra_tags(outside);
        wire(gift.finalize(keys).map_err(crypto)?)
    };
    // A note to oneself is one's own copy, and nothing else: quiet.
    let to_peer = seal(receiver, if receiver == me { Wake::Nobody } else { wake })?;
    let to_self = match self_copy {
        Some(wake) if receiver != me => Some(seal(me, wake)?),
        _ => None,
    };
    Ok(Wrapped { rumor_id, to_peer, to_self })
}

/// A note for my other devices: a rumor of `KIND_OWN_RUMOR`, sealed and
/// wrapped to my own key, never worth a push.
pub fn wrap_own(keys: &Keys, content: &str, created_at: i64) -> Result<WireEvent> {
    wrap_own_on(keys, content, created_at, None)
}

/// A note for my other devices about something of `server` (a private
/// chat read or a message of it removed for me): the rumor carries the
/// server's tag as every rumor of a private chat does, and the caller
/// sends it to that server alone (`peer::to_my_devices`).
pub fn wrap_own_on(keys: &Keys, content: &str, created_at: i64, server: Option<&str>) -> Result<WireEvent> {
    let me = keys.public_key();
    let mut builder = EventBuilder::new(Kind::from(messenger_core::envelope::KIND_OWN_RUMOR), content)
        .tag(Tag::public_key(me))
        .custom_created_at(nostr::types::Timestamp::from_secs(created_at.max(0) as u64));
    if let Some(tag) = server_tag(server)? {
        builder = builder.tag(tag);
    }
    let gift = GiftWrapBuilder::new(me, builder.finalize_unsigned(me)).extra_tags([pushtags::silent_tag()?]);
    wire(gift.finalize(keys).map_err(crypto)?)
}


/// «I am writing to you»: the shape of a gift wrap (the rumor
/// `KIND_PEER_NOTE_RUMOR` with the envelope `typing`, my seal, an outer
/// event by a random key with `p` the receiver) under the ephemeral kind
/// `KIND_TYPING_WRAP`, which a relay hands on and never keeps. Dated now,
/// not back as a gift wrap is (a relay refuses an ephemeral event dated a
/// minute away), quiet for the push server, expiring with its ttl. No copy
/// to my devices: they are not the one written to. nostr's NIP-59 builder
/// makes kind 1059 alone, hence the outer event by hand (2026-10-24).
pub fn wrap_typing(keys: &Keys, peer: &DmPeer, created_at: i64) -> Result<WireEvent> {
    let receiver = PublicKey::from_hex(peer.key.as_hex()).map_err(crypto)?;
    let me = keys.public_key();
    let at = nostr::types::Timestamp::from_secs(created_at.max(0) as u64);
    let mut builder = EventBuilder::new(Kind::from(KIND_PEER_NOTE_RUMOR), Envelope::typing(TYPING_TTL_SECS).encode())
        .tag(Tag::public_key(receiver))
        .custom_created_at(at);
    if let Some(tag) = server_tag(peer.server())? {
        builder = builder.tag(tag);
    }
    let mut rumor = builder.finalize_unsigned(me);
    rumor.ensure_id();
    let seal = GiftWrapSealBuilder::new(rumor, receiver).finalize(keys).map_err(crypto)?;
    let once = Keys::generate();
    let content = nip44::encrypt(once.secret_key(), &receiver, seal.as_json(), nip44::Version::default()).map_err(crypto)?;
    let outer = EventBuilder::new(Kind::from(KIND_TYPING_WRAP), content)
        .tag(Tag::public_key(receiver))
        .tag(pushtags::silent_tag()?)
        .tag(Tag::expiration(nostr::types::Timestamp::from_secs((created_at + TYPING_TTL_SECS).max(0) as u64)))
        .custom_created_at(at)
        .finalize(&once)
        .map_err(crypto)?;
    wire(outer)
}

fn wire(event: Event) -> Result<WireEvent> {
    Ok(WireEvent {
        id: EventId::parse(&event.id.to_hex()).ok_or_else(|| MessengerError::Crypto("bad event id".into()))?,
        json: serde_json::to_value(&event)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_core::PubKey;
    use nostr::nips::nip59::UnwrappedGift;

    /// The `srv` tags of the rumor inside a wrap, as `keys` open it.
    fn servers_inside(keys: &Keys, w: &WireEvent) -> Vec<String> {
        let event: Event = serde_json::from_value(w.json.clone()).unwrap();
        let u = UnwrappedGift::from_gift_wrap(keys, &event).unwrap();
        u.rumor.tags.iter().filter(|t| t.kind() == TAG_SERVER).filter_map(|t| t.as_slice().get(1).cloned()).collect()
    }

    /// A rumor of a private chat names its server inside the seal, on
    /// both copies and on every kind of wrap; one of the home chat names
    /// none; and the outside of the wrap says nothing of it.
    #[test]
    fn a_rumor_of_a_private_chat_names_its_server_inside() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let private = DmPeer::on(pk(&bob), Some("0123456789abcdef"));
        let wraps = [
            wrap(&alice, &private, "hi", 1, None).unwrap(),
            wrap_expiring(&alice, &private, "ring", 1, 61).unwrap(),
            wrap_note(&alice, &private, "note", 1, true, None).unwrap(),
        ];
        for w in &wraps {
            assert_eq!(servers_inside(&bob, &w.to_peer), vec!["0123456789abcdef".to_string()]);
            assert_eq!(servers_inside(&alice, w.to_self.as_ref().unwrap()), vec!["0123456789abcdef".to_string()]);
            assert!(!w.to_peer.json.to_string().contains("0123456789abcdef"), "not on the outside");
        }
        assert!(servers_inside(&bob, &wrap(&alice, pk(&bob), "hi", 1, None).unwrap().to_peer).is_empty());
        let own = wrap_own_on(&alice, "{}", 1, Some("0123456789abcdef")).unwrap();
        assert_eq!(servers_inside(&alice, &own), vec!["0123456789abcdef".to_string()]);
        assert!(servers_inside(&alice, &wrap_own(&alice, "{}", 1).unwrap()).is_empty());
    }

    fn pk(k: &Keys) -> PubKey {
        PubKey::parse(&k.public_key().to_hex()).unwrap()
    }

    #[test]
    fn both_copies_carry_the_same_rumor() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let w = wrap(&alice, pk(&bob), "hi", 1_700_000_000, Some(&"ab".repeat(32))).unwrap();
        let peer_ev: Event = serde_json::from_value(w.to_peer.json.clone()).unwrap();
        let self_ev: Event = serde_json::from_value(w.to_self.as_ref().unwrap().json.clone()).unwrap();
        assert_ne!(peer_ev.id, self_ev.id, "two different wraps");

        let by_bob = UnwrappedGift::from_gift_wrap(&bob, &peer_ev).unwrap();
        let by_alice = UnwrappedGift::from_gift_wrap(&alice, &self_ev).unwrap();
        assert!(UnwrappedGift::from_gift_wrap(&bob, &self_ev).is_err(), "bob cannot open alice's copy");
        for u in [&by_bob, &by_alice] {
            let mut r = u.rumor.clone();
            r.ensure_id();
            assert_eq!(r.id.unwrap().to_hex(), w.rumor_id.as_hex());
            assert_eq!(r.created_at.as_secs(), 1_700_000_000);
            assert_eq!(r.content, "hi");
            assert_eq!(u.sender, alice.public_key());
            assert!(r.tags.iter().any(|t| t.kind() == "e"));
        }
    }

    #[test]
    fn note_to_self_has_one_copy() {
        let me = Keys::generate();
        let w = wrap(&me, pk(&me), "memo", 1, None).unwrap();
        assert!(w.to_self.is_none());
        assert!(silent(&w.to_peer), "one's own note wakes nobody");
    }

    /// Is the wrap marked, on its outside, as not worth a push.
    fn silent(w: &WireEvent) -> bool {
        let event: Event = serde_json::from_value(w.json.clone()).unwrap();
        event.tags.iter().any(|t| t.as_slice() == ["silent", "1"])
    }

    fn recipient(w: &WireEvent) -> String {
        let event: Event = serde_json::from_value(w.json.clone()).unwrap();
        let p: Vec<_> = event.tags.iter().filter(|t| t.kind() == "p").collect();
        assert_eq!(p.len(), 1, "a wrap is addressed to one");
        p[0].as_slice()[1].clone()
    }

    #[test]
    fn a_message_wakes_the_peer_and_never_the_author() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let w = wrap(&alice, pk(&bob), "hi", 1_700_000_000, None).unwrap();
        assert!(!silent(&w.to_peer));
        assert!(silent(w.to_self.as_ref().unwrap()));
        assert_eq!(recipient(&w.to_peer), bob.public_key().to_hex());
        assert_eq!(recipient(w.to_self.as_ref().unwrap()), alice.public_key().to_hex());
    }

    #[test]
    fn a_signal_wakes_nobody_and_is_opened_like_a_message() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let w = wrap_as(&alice, pk(&bob), "signal", 1_700_000_000, None, Wake::Nobody).unwrap();
        assert!(silent(&w.to_peer));
        assert!(silent(w.to_self.as_ref().unwrap()));

        // The tag is on the outside; what is inside is as it was.
        let event: Event = serde_json::from_value(w.to_peer.json.clone()).unwrap();
        event.verify().unwrap();
        let opened = UnwrappedGift::from_gift_wrap(&bob, &event).unwrap();
        assert_eq!(opened.rumor.content, "signal");
        assert_eq!(opened.sender, alice.public_key());
        assert!(!opened.rumor.tags.iter().any(|t| t.kind() == "silent"));
    }

    fn tag_value(w: &WireEvent, name: &str) -> Option<String> {
        let event: Event = serde_json::from_value(w.json.clone()).unwrap();
        event.tags.iter().find(|t| t.kind() == name).map(|t| t.as_slice()[1].clone())
    }

    #[test]
    fn a_note_wakes_nobody_and_has_no_copy_unless_asked() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let w = wrap_note(&alice, pk(&bob), r#"{"v":1,"t":"receipt.read","at":1}"#, 1_700_000_000, false, None).unwrap();
        assert!(silent(&w.to_peer));
        assert!(w.to_self.is_none(), "not asked for");
        assert_eq!(recipient(&w.to_peer), bob.public_key().to_hex());
        assert_eq!(tag_value(&w.to_peer, "expiration"), None);

        let event: Event = serde_json::from_value(w.to_peer.json.clone()).unwrap();
        let opened = UnwrappedGift::from_gift_wrap(&bob, &event).unwrap();
        assert_eq!(opened.rumor.kind.as_u16(), KIND_PEER_NOTE_RUMOR);
        assert_eq!(opened.sender, alice.public_key());
        assert!(!opened.rumor.tags.iter().any(|t| t.kind() == "e"), "a note replies to nothing");

        // A note to myself is one copy, whatever was asked.
        let mine = wrap_note(&alice, pk(&alice), "x", 1, true, None).unwrap();
        assert!(mine.to_self.is_none());
        assert!(silent(&mine.to_peer));
    }

    #[test]
    fn a_note_expires_outside_only_and_both_copies_are_one_rumor() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let w = wrap_note(&alice, pk(&bob), "note", 1_700_000_000, true, Some(1_700_604_800)).unwrap();
        let copy = w.to_self.as_ref().expect("asked for");
        assert!(silent(&w.to_peer));
        assert!(silent(copy));
        assert_eq!(recipient(copy), alice.public_key().to_hex());
        for wrap in [&w.to_peer, copy] {
            assert_eq!(tag_value(wrap, "expiration").as_deref(), Some("1700604800"));
        }

        let by_bob = UnwrappedGift::from_gift_wrap(&bob, &serde_json::from_value(w.to_peer.json.clone()).unwrap()).unwrap();
        let by_alice = UnwrappedGift::from_gift_wrap(&alice, &serde_json::from_value(copy.json.clone()).unwrap()).unwrap();
        for u in [&by_bob, &by_alice] {
            assert!(!u.rumor.tags.iter().any(|t| t.kind() == "expiration"), "the rumor itself does not expire");
            let mut r = u.rumor.clone();
            r.ensure_id();
            assert_eq!(r.id.unwrap().to_hex(), w.rumor_id.as_hex());
            assert_eq!(r.kind.as_u16(), KIND_PEER_NOTE_RUMOR);
        }
    }

    #[test]
    fn an_invitation_wakes_the_peer_and_expires_outside() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let w = wrap_expiring(&alice, pk(&bob), r#"{"v":1,"t":"call.invite"}"#, 1_700_000_000, 1_700_000_060).unwrap();
        let copy = w.to_self.as_ref().expect("my devices learn I called");
        assert!(!silent(&w.to_peer), "a ring");
        assert!(silent(copy));
        for wrap in [&w.to_peer, copy] {
            assert_eq!(tag_value(wrap, "expiration").as_deref(), Some("1700000060"));
        }
        let opened = UnwrappedGift::from_gift_wrap(&bob, &serde_json::from_value(w.to_peer.json.clone()).unwrap()).unwrap();
        assert_eq!(opened.rumor.kind, Kind::PrivateDirectMessage);
        assert!(!opened.rumor.tags.iter().any(|t| t.kind() == "expiration"));
    }

    /// The push server reads `["call", "1"]` off the peer's copy and sends
    /// it past its throttle (the same value is in the tests of
    /// `vpush-server::pipeline::classify`); my own copy is quiet, and a
    /// plain message or a note is no call.
    #[test]
    fn an_invitation_is_marked_as_a_call_on_the_peers_copy_only() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let w = wrap_expiring(&alice, pk(&bob), r#"{"v":1,"t":"call.invite"}"#, 1_700_000_000, 1_700_000_060).unwrap();
        assert_eq!(tag_value(&w.to_peer, CALL_TAG).as_deref(), Some("1"));
        assert!(!silent(&w.to_peer));
        let copy = w.to_self.as_ref().unwrap();
        assert_eq!(tag_value(copy, CALL_TAG), None);
        assert!(silent(copy));
        // The tag is on the outside; the rumor says nothing of it.
        let opened = UnwrappedGift::from_gift_wrap(&bob, &serde_json::from_value(w.to_peer.json.clone()).unwrap()).unwrap();
        assert!(!opened.rumor.tags.iter().any(|t| t.kind() == CALL_TAG));

        let message = wrap(&alice, pk(&bob), "hi", 1_700_000_000, None).unwrap();
        assert_eq!(tag_value(&message.to_peer, CALL_TAG), None);
        // Nor a note of a channel (the push of the keeper, shown to nobody):
        // a message rings as a message (ROO-645).
        assert_eq!(tag_value(&message.to_peer, pushtags::CHANNEL), None);
        let note = wrap_note(&alice, pk(&bob), "x", 1_700_000_000, false, None).unwrap();
        assert_eq!(tag_value(&note.to_peer, CALL_TAG), None);
        // A call to myself is my own copy: quiet, and no call.
        let mine = wrap_expiring(&alice, pk(&alice), "x", 1, 60).unwrap();
        assert!(silent(&mine.to_peer));
        assert_eq!(tag_value(&mine.to_peer, CALL_TAG), None);
    }

    /// The signals that end a ringing are marked `["call", "0"]` on the
    /// copy the phone that rings would get, and quiet on the other: my
    /// answer (refusal, busy) wakes my own devices and not the peer's,
    /// the end of a call to the peer wakes the peer's devices and not
    /// mine. A note never wakes as a message, and a note to myself is
    /// one quiet copy, whatever was asked.
    #[test]
    fn the_end_of_a_ringing_is_marked_on_the_copy_that_needs_it() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let answer = wrap_note_as(&alice, pk(&bob), r#"{"v":1,"t":"call.answer"}"#, 1_700_000_000, Some(1_700_000_300), Wake::Nobody, Some(Wake::CallEnd)).unwrap();
        assert!(silent(&answer.to_peer), "the caller's app is up");
        assert_eq!(tag_value(&answer.to_peer, CALL_TAG), None);
        let copy = answer.to_self.as_ref().expect("my other devices ring");
        assert!(!silent(copy));
        assert_eq!(tag_value(copy, CALL_TAG).as_deref(), Some(CALL_END));
        assert_eq!(tag_value(copy, "expiration").as_deref(), Some("1700000300"));
        assert_eq!(recipient(copy), alice.public_key().to_hex());
        let opened = UnwrappedGift::from_gift_wrap(&alice, &serde_json::from_value(copy.json.clone()).unwrap()).unwrap();
        assert_eq!(opened.rumor.kind.as_u16(), KIND_PEER_NOTE_RUMOR);
        assert!(!opened.rumor.tags.iter().any(|t| t.kind() == CALL_TAG), "the mark is on the outside");

        let end = wrap_note_as(&alice, pk(&bob), r#"{"v":1,"t":"call.end"}"#, 1_700_000_000, None, Wake::CallEnd, Some(Wake::Nobody)).unwrap();
        assert_eq!(tag_value(&end.to_peer, CALL_TAG).as_deref(), Some(CALL_END));
        assert!(!silent(&end.to_peer));
        assert!(silent(end.to_self.as_ref().unwrap()));
        assert_ne!(CALL_END, CALL_RING, "an end is not a ring");

        let ice = wrap_note_as(&alice, pk(&bob), "x", 1_700_000_000, None, Wake::Peer, None).unwrap();
        assert!(silent(&ice.to_peer), "a note is never a message");
        assert!(ice.to_self.is_none());

        let mine = wrap_note_as(&alice, pk(&alice), "x", 1, None, Wake::CallEnd, Some(Wake::CallEnd)).unwrap();
        assert!(silent(&mine.to_peer));
        assert_eq!(tag_value(&mine.to_peer, CALL_TAG), None);
        assert!(mine.to_self.is_none());
    }

    #[test]
    fn a_message_neither_expires_nor_is_a_note() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let w = wrap(&alice, pk(&bob), "hi", 1_700_000_000, None).unwrap();
        assert_eq!(tag_value(&w.to_peer, "expiration"), None);
        assert_eq!(tag_value(w.to_self.as_ref().unwrap(), "expiration"), None);
        let opened = UnwrappedGift::from_gift_wrap(&bob, &serde_json::from_value(w.to_peer.json.clone()).unwrap()).unwrap();
        assert_eq!(opened.rumor.kind, Kind::PrivateDirectMessage);
    }

    /// A «typing»: the ephemeral kind, dated now (not back), quiet,
    /// expiring with its ttl, and the three layers of a gift wrap inside,
    /// which the receiver's key alone opens.
    #[test]
    fn a_typing_is_an_ephemeral_wrap_dated_now_that_the_receiver_alone_opens() {
        let (alice, bob, eve) = (Keys::generate(), Keys::generate(), Keys::generate());
        let now = 1_700_000_000;
        let w = wrap_typing(&alice, &DmPeer::home(pk(&bob)), now).unwrap();
        let outer: Event = serde_json::from_value(w.json.clone()).unwrap();
        assert_eq!(outer.kind.as_u16(), KIND_TYPING_WRAP);
        assert_eq!(outer.created_at.as_secs() as i64, now, "dated now, never back");
        assert_eq!(tag_value(&w, "expiration"), Some((now + TYPING_TTL_SECS).to_string()));
        assert_eq!(tag_value(&w, "p"), Some(bob.public_key().to_hex()));
        assert!(outer.tags.iter().any(|t| t.kind() == pushtags::SILENT), "quiet for the push server");
        assert!(UnwrappedGift::from_gift_wrap(&bob, &outer).is_err(), "nostr's NIP-59 opens kind 1059 alone");
        let open = |keys: &Keys| -> Result<UnsignedEvent> {
            let seal = Event::from_json(keys.nip44_decrypt(&outer.pubkey, &outer.content).map_err(crypto)?).map_err(crypto)?;
            assert_eq!(seal.kind, Kind::Seal);
            seal.verify().map_err(crypto)?;
            UnsignedEvent::from_json(keys.nip44_decrypt(&seal.pubkey, &seal.content).map_err(crypto)?).map_err(crypto)
        };
        let rumor = open(&bob).unwrap();
        assert_eq!((rumor.kind.as_u16(), rumor.pubkey), (KIND_PEER_NOTE_RUMOR, alice.public_key()));
        let env = Envelope::parse(&rumor.content).unwrap();
        assert_eq!((env.t.as_str(), env.typing_ttl()), ("typing", TYPING_TTL_SECS));
        assert!(open(&eve).is_err(), "eve cannot open it");
    }
}
