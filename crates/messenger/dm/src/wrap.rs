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
//!
//! **To whom a wrap is sealed** (internal/messenger-wire.md §0, «Внешний
//! слой обёртки»; internal/pq-plan.md §3, decisions D4, D5, D9). The outer
//! layer of each copy is the hybrid one (ML-KEM-768 beside the npub) when
//! the post-quantum key of its receiver is known to this device, and
//! NIP-44 when it is not: [`SealTo`] carries the two keys, the peer's and
//! mine, and every wrap is made by the one builder of
//! `messenger_giftwrap`. Which keys are known is asked of the service
//! (`DmService::seal_to`, `crate::pq`), and the app builds every wrap
//! through it (`DmService::wrap_as`, `wrap_note`, `wrap_own`, …): there is
//! no switch that makes a wrap to a known key a NIP-44 one, and a hybrid
//! seal that fails is the error of the send.
//!
//! The functions that take no [`SealTo`] ([`wrap`], [`wrap_as`],
//! [`wrap_note`], [`wrap_own`], …) build what a client without the layer
//! builds, both copies under NIP-44: for the tests, where they stand for
//! another client or an app from before the layer, and for nothing the
//! app sends (the test `no_classic_wrap_leaves_the_app` holds the list).
//! «Typing» ([`wrap_typing`]) is NIP-44 always (D9).

use crate::pushtags;
use crate::peer::DmPeer;
use messenger_core::envelope::{KIND_PEER_NOTE_RUMOR, KIND_TYPING_WRAP, TAG_SERVER, TYPING_TTL_SECS};
use messenger_core::outbound::WireEvent;
use messenger_core::{Envelope, EventId, MessengerError, Result};
use messenger_giftwrap::KemPublicKey;
use nostr::key::Keys;
use nostr::prelude::*;

/// The post-quantum keys the copies of a wrap are sealed to, beside the
/// npubs: the peer's and mine, each as this device knows it. `None`: no
/// key of that person is known, and that copy is a NIP-44 wrap (D5).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SealTo {
    /// The key of the peer: the copy the peer opens.
    pub peer: Option<KemPublicKey>,
    /// The key of my account: my own copy, and a note to my devices.
    pub me: Option<KemPublicKey>,
}

impl SealTo {
    /// No key of anybody: both copies under NIP-44, what a client without
    /// the layer builds.
    pub fn classic() -> Self {
        Self::default()
    }

    /// How a message sealed to these keys is kept
    /// (`messenger_store::messages::SEAL_HYBRID`, `SEAL_CLASSICAL`): hybrid
    /// only when both of its copies are, the peer's and my own; a copy
    /// under NIP-44 carried its words that way.
    pub fn word(&self) -> &'static str {
        if self.peer.is_some() && self.me.is_some() {
            messenger_store::messages::SEAL_HYBRID
        } else {
            messenger_store::messages::SEAL_CLASSICAL
        }
    }
}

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

/// Why a wrap was not sealed, as the caller of a send is told: what does
/// not fit the event of a wrap, in either form of its outer layer
/// (`messenger_giftwrap::MAX_EVENT_BYTES`: a rumor over
/// `MAX_RUMOR_BYTES`), is a message too long (the same words as for a
/// text over [`crate::service::MAX_TEXT_BYTES`]), anything else a failure
/// of the cryptography. Neither is ever answered by sealing another way.
pub(crate) fn sealing(e: messenger_giftwrap::SealError) -> MessengerError {
    match e {
        messenger_giftwrap::SealError::TooLong(_) => MessengerError::Invalid("message is too long".into()),
        other => MessengerError::Crypto(other.to_string()),
    }
}

/// A message to `peer`. The same as [`wrap_as`] with [`Wake::Peer`]; both
/// copies under NIP-44 (see the head of the module).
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
    wrap_as_to(keys, peer, content, created_at, reply_to, wake, &SealTo::classic())
}

/// [`wrap_as`], each copy sealed to the key `to` names for its receiver.
pub fn wrap_as_to(
    keys: &Keys,
    peer: impl Into<DmPeer>,
    content: &str,
    created_at: i64,
    reply_to: Option<&str>,
    wake: Wake,
    to: &SealTo,
) -> Result<Wrapped> {
    wrap_kind(keys, &peer.into(), Kind::PrivateDirectMessage.as_u16(), content, created_at, reply_to, wake, Some(Wake::Nobody), None, to)
}

/// A message to `peer` that wakes the peer as a call ([`Wake::Call`]) and
/// is forgotten by the relays at `expiration` (NIP-40, on the outside of
/// both wraps): the invitation to a call, which rings a phone now or not
/// at all. With a self-copy, so my other devices know I called.
pub fn wrap_expiring(keys: &Keys, peer: impl Into<DmPeer>, content: &str, created_at: i64, expiration: i64) -> Result<Wrapped> {
    wrap_expiring_to(keys, peer, content, created_at, expiration, &SealTo::classic())
}

/// [`wrap_expiring`], each copy sealed to the key `to` names for its receiver.
pub fn wrap_expiring_to(keys: &Keys, peer: impl Into<DmPeer>, content: &str, created_at: i64, expiration: i64, to: &SealTo) -> Result<Wrapped> {
    wrap_kind(keys, &peer.into(), Kind::PrivateDirectMessage.as_u16(), content, created_at, None, Wake::Call, Some(Wake::Nobody), Some(expiration), to)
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
    wrap_note_as_to(keys, peer, content, created_at, expiration, peer_wake, self_copy, &SealTo::classic())
}

/// [`wrap_note_as`], each copy sealed to the key `to` names for its receiver.
#[allow(clippy::too_many_arguments)]
pub fn wrap_note_as_to(
    keys: &Keys,
    peer: impl Into<DmPeer>,
    content: &str,
    created_at: i64,
    expiration: Option<i64>,
    peer_wake: Wake,
    self_copy: Option<Wake>,
    to: &SealTo,
) -> Result<Wrapped> {
    let as_note = |wake: Wake| if wake == Wake::Peer { Wake::Nobody } else { wake };
    wrap_kind(keys, &peer.into(), KIND_PEER_NOTE_RUMOR, content, created_at, None, as_note(peer_wake), self_copy.map(as_note), expiration, to)
}

/// `["srv", <id>]` for a rumor of the private chat on `server`.
fn server_tag(server: Option<&str>) -> Result<Option<Tag>> {
    server.map(|id| Tag::parse([TAG_SERVER, id]).map_err(crypto)).transpose()
}

/// `self_copy`: whether my other devices get a copy, and with what word
/// for the push server on it; the copy of a message or an invitation is
/// quiet ([`Wake::Nobody`]), the copy of a signal that ends a ringing is
/// marked ([`Wake::CallEnd`]).
///
/// `to`: the post-quantum key each copy is sealed to. A copy whose
/// receiver has a key there is hybrid, and nothing here makes it anything
/// else; one whose receiver has none is a NIP-44 wrap.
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
    to: &SealTo,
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
    let seal = |receiver: PublicKey, kem: Option<&KemPublicKey>, wake: Wake| -> Result<WireEvent> {
        let mut outside = Vec::new();
        match wake {
            Wake::Peer => {}
            Wake::Nobody => outside.push(pushtags::silent_tag()?),
            Wake::Call => outside.push(call_tag(CALL_RING)?),
            Wake::CallEnd => outside.push(call_tag(CALL_END)?),
        }
        outside.extend(expiration.clone());
        wire(messenger_giftwrap::gift_wrap(keys, &receiver, kem, rumor.clone(), outside).map_err(sealing)?)
    };
    // A note to oneself is one's own copy, and nothing else: quiet, and
    // sealed to the key of my account.
    let to_peer = if receiver == me { seal(me, to.me.as_ref(), Wake::Nobody)? } else { seal(receiver, to.peer.as_ref(), wake)? };
    let to_self = match self_copy {
        Some(wake) if receiver != me => Some(seal(me, to.me.as_ref(), wake)?),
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
    wrap_own_on_to(keys, content, created_at, server, None)
}

/// [`wrap_own_on`], sealed to `kem`, the post-quantum key of my account as
/// this device knows it (`None`: none known, a NIP-44 wrap).
pub fn wrap_own_on_to(keys: &Keys, content: &str, created_at: i64, server: Option<&str>, kem: Option<&KemPublicKey>) -> Result<WireEvent> {
    let me = keys.public_key();
    let mut builder = EventBuilder::new(Kind::from(messenger_core::envelope::KIND_OWN_RUMOR), content)
        .tag(Tag::public_key(me))
        .custom_created_at(nostr::types::Timestamp::from_secs(created_at.max(0) as u64));
    if let Some(tag) = server_tag(server)? {
        builder = builder.tag(tag);
    }
    wire(messenger_giftwrap::gift_wrap(keys, &me, kem, builder.finalize_unsigned(me), vec![pushtags::silent_tag()?]).map_err(sealing)?)
}


/// «I am writing to you»: the shape of a gift wrap (the rumor
/// `KIND_PEER_NOTE_RUMOR` with the envelope `typing`, my seal, an outer
/// event by a random key with `p` the receiver) under the ephemeral kind
/// `KIND_TYPING_WRAP`, which a relay hands on and never keeps. Dated now,
/// not back as a gift wrap is (a relay refuses an ephemeral event dated a
/// minute away), quiet for the push server, expiring with its ttl. No copy
/// to my devices: they are not the one written to. nostr's NIP-59 builder
/// makes kind 1059 alone, hence the outer event by hand (2026-10-24).
///
/// NIP-44 always, whatever is known of the peer's post-quantum key
/// (decision D9 of internal/pq-plan.md): it says only that somebody is
/// writing, lives five seconds, is kept by no relay, and a hybrid seal
/// would add 1.4 KB to an event sent every few seconds.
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
    let seal = messenger_giftwrap::seal_of(keys, &receiver, rumor).map_err(sealing)?;
    let tags = vec![
        Tag::public_key(receiver),
        pushtags::silent_tag()?,
        Tag::expiration(nostr::types::Timestamp::from_secs((created_at + TYPING_TTL_SECS).max(0) as u64)),
    ];
    wire(messenger_giftwrap::outer(&Keys::generate(), &receiver, None, &seal, Kind::from(KIND_TYPING_WRAP), tags, at).map_err(sealing)?)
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

    fn kem_of(byte: u8) -> messenger_giftwrap::KemSecret {
        veydan_pq::AccountSecret::from_bytes([byte; 32]).kem()
    }

    fn event_of(w: &WireEvent) -> Event {
        serde_json::from_value(w.json.clone()).unwrap()
    }

    /// The copy `w` is hybrid and opens with `keys` and `kem` together and
    /// with neither alone; its rumor is `rumor_id`.
    fn opens_hybrid(w: &WireEvent, keys: &Keys, kem: &messenger_giftwrap::KemSecret, rumor_id: &EventId) {
        let event = event_of(w);
        assert!(messenger_giftwrap::is_hybrid(&event.content));
        assert!(UnwrappedGift::from_gift_wrap(keys, &event).is_err(), "the nsec alone does not open it");
        assert_eq!(messenger_giftwrap::open(keys, None, &event).unwrap_err(), messenger_giftwrap::Unopened::Sealed);
        let opened = messenger_giftwrap::open(keys, Some(kem), &event).expect("the nsec and the secret open it");
        assert_eq!(opened.rumor.compute_id().to_hex(), rumor_id.as_hex());
    }

    /// The copy `w` is the NIP-44 wrap a client without the layer opens.
    fn opens_classic(w: &WireEvent, keys: &Keys, rumor_id: &EventId) {
        let event = event_of(w);
        assert!(!messenger_giftwrap::is_hybrid(&event.content));
        let u = UnwrappedGift::from_gift_wrap(keys, &event).expect("nostr's own unwrap");
        assert_eq!(u.rumor.compute_id().to_hex(), rumor_id.as_hex());
    }

    /// Each copy is hybrid exactly when its receiver has a key in
    /// `SealTo`, on every kind of wrap, and its outside is the same in
    /// both forms.
    #[test]
    fn each_copy_is_hybrid_exactly_when_its_receiver_has_a_key() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let (alice_kem, bob_kem) = (kem_of(1), kem_of(2));
        let outside = |w: &WireEvent| -> Vec<Vec<String>> { event_of(w).tags.iter().map(|t| t.clone().to_vec()).collect() };
        for (peer_key, my_key) in [(false, false), (true, false), (false, true), (true, true)] {
            let to = SealTo { peer: peer_key.then(|| bob_kem.public_key().clone()), me: my_key.then(|| alice_kem.public_key().clone()) };
            let wraps = [
                wrap_as_to(&alice, pk(&bob), "hi", 1_700_000_000, None, Wake::Peer, &to).unwrap(),
                wrap_expiring_to(&alice, pk(&bob), "ring", 1_700_000_000, 1_700_000_060, &to).unwrap(),
                wrap_note_as_to(&alice, pk(&bob), "note", 1_700_000_000, Some(1_700_000_600), Wake::CallEnd, Some(Wake::CallEnd), &to).unwrap(),
            ];
            let classic = [
                wrap_as(&alice, pk(&bob), "hi", 1_700_000_000, None, Wake::Peer).unwrap(),
                wrap_expiring(&alice, pk(&bob), "ring", 1_700_000_000, 1_700_000_060).unwrap(),
                wrap_note_as(&alice, pk(&bob), "note", 1_700_000_000, Some(1_700_000_600), Wake::CallEnd, Some(Wake::CallEnd)).unwrap(),
            ];
            for (w, plain) in wraps.iter().zip(&classic) {
                let mine = w.to_self.as_ref().unwrap();
                match peer_key {
                    true => opens_hybrid(&w.to_peer, &bob, &bob_kem, &w.rumor_id),
                    false => opens_classic(&w.to_peer, &bob, &w.rumor_id),
                }
                match my_key {
                    true => opens_hybrid(mine, &alice, &alice_kem, &w.rumor_id),
                    false => opens_classic(mine, &alice, &w.rumor_id),
                }
                // What a relay and a push server read is what they read.
                assert_eq!(outside(&w.to_peer), outside(&plain.to_peer));
                assert_eq!(outside(mine), outside(plain.to_self.as_ref().unwrap()));
                assert_eq!(event_of(&w.to_peer).kind, Kind::GiftWrap);
            }
            let own = wrap_own_on_to(&alice, "{}", 1_700_000_000, Some("0123456789abcdef"), to.me.as_ref()).unwrap();
            let own_id = EventId::parse(&messenger_giftwrap::open(&alice, Some(&alice_kem), &event_of(&own)).unwrap().rumor.compute_id().to_hex()).unwrap();
            match my_key {
                true => opens_hybrid(&own, &alice, &alice_kem, &own_id),
                false => opens_classic(&own, &alice, &own_id),
            }
            assert_eq!(outside(&own), outside(&wrap_own_on(&alice, "{}", 1_700_000_000, Some("0123456789abcdef")).unwrap()));
        }
    }

    /// A wrap to my own key is my copy and nothing else: sealed to the
    /// key of my account, whatever `SealTo` says of the peer.
    #[test]
    fn a_message_to_myself_is_sealed_to_the_key_of_my_account() {
        let alice = Keys::generate();
        let (mine, other) = (kem_of(1), kem_of(2));
        let to = SealTo { peer: Some(other.public_key().clone()), me: Some(mine.public_key().clone()) };
        let w = wrap_as_to(&alice, pk(&alice), "a note to myself", 1_700_000_000, None, Wake::Peer, &to).unwrap();
        assert!(w.to_self.is_none());
        opens_hybrid(&w.to_peer, &alice, &mine, &w.rumor_id);
        assert!(messenger_giftwrap::open(&alice, Some(&other), &event_of(&w.to_peer)).is_err());
        let plain = wrap_as_to(&alice, pk(&alice), "a note to myself", 1_700_000_000, None, Wake::Peer, &SealTo { peer: Some(other.public_key().clone()), me: None }).unwrap();
        opens_classic(&plain.to_peer, &alice, &plain.rumor_id);
    }

    /// «Typing» is a NIP-44 wrap whatever is known of the peer (decision
    /// D9): it takes no key, and what it makes is what it made.
    #[test]
    fn a_typing_stays_under_nip44() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let event = event_of(&wrap_typing(&alice, &DmPeer::home(pk(&bob)), 1_700_000_000).unwrap());
        assert!(!messenger_giftwrap::is_hybrid(&event.content));
        assert!(event.content.len() < messenger_giftwrap::HYBRID_OVERHEAD_CHARS, "lighter than the hybrid layer alone: {}", event.content.len());
        let opened = messenger_giftwrap::open_kind(&bob, None, &event, KIND_TYPING_WRAP).unwrap();
        assert!(!opened.hybrid);
        assert_eq!(opened.sender, alice.public_key());
    }

    /// The largest text a message may carry (`MAX_TEXT_BYTES`) fits the
    /// hybrid wrap on both copies, within what a relay takes for one
    /// event (128 KiB). So does everything else a NIP-44 wrap carries: the
    /// same text with as many characters JSON escapes as make the largest
    /// rumor an event holds (`MAX_RUMOR_BYTES`), which the hybrid form
    /// did not hold before the extended length. One escape more fits no
    /// event and is refused as too long whatever the keys known — neither
    /// sent under NIP-44 in place of the hybrid seal, nor built as a
    /// NIP-44 wrap no relay would take.
    #[test]
    fn what_a_nip44_wrap_carries_the_hybrid_wrap_carries_and_what_fits_neither_is_refused() {
        use crate::service::MAX_TEXT_BYTES;
        use messenger_giftwrap::{MAX_EVENT_BYTES, MAX_RUMOR_BYTES};
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let (alice_kem, bob_kem) = (kem_of(1), kem_of(2));
        let to = SealTo { peer: Some(bob_kem.public_key().clone()), me: Some(alice_kem.public_key().clone()) };
        let text = "a".repeat(MAX_TEXT_BYTES);
        let content = Envelope::text(&text).encode();
        let w = wrap_as_to(&alice, pk(&bob), &content, 1_700_000_000, Some(&"ab".repeat(32)), Wake::Peer, &to).unwrap();
        let mine = w.to_self.as_ref().unwrap();
        opens_hybrid(&w.to_peer, &bob, &bob_kem, &w.rumor_id);
        opens_hybrid(mine, &alice, &alice_kem, &w.rumor_id);
        let opened = messenger_giftwrap::open(&bob, Some(&bob_kem), &event_of(&w.to_peer)).unwrap();
        assert_eq!(Envelope::parse(&opened.rumor.content).unwrap().str_field("text"), Some(text.as_str()));
        for copy in [&w.to_peer, mine] {
            let bytes = copy.json.to_string().len();
            assert!((70_000..90_000).contains(&bytes), "{bytes}");
            assert!(bytes < 128 * 1024, "a relay takes it");
        }
        // The NIP-44 copy of the same message is 1452 characters less.
        let plain = wrap_as(&alice, pk(&bob), &content, 1_700_000_000, Some(&"ab".repeat(32)), Wake::Peer).unwrap();
        assert_eq!(
            event_of(&w.to_peer).content.len(),
            event_of(&plain.to_peer).content.len() + messenger_giftwrap::HYBRID_OVERHEAD_CHARS
        );

        // 32 KiB of which so many are line breaks that the rumor is the
        // largest there is: a line break is one byte of the text and
        // three of the JSON of the rumor (the envelope is escaped twice).
        let rumor_bytes = |text: &str| {
            let w = wrap_as(&alice, pk(&bob), &Envelope::text(text).encode(), 1_700_000_000, None, Wake::Peer).unwrap();
            let opened = messenger_giftwrap::open(&bob, None, &event_of(&w.to_peer)).unwrap();
            opened.rumor.as_json().len()
        };
        let with_breaks = |breaks: usize| "\n".repeat(breaks) + &"a".repeat(MAX_TEXT_BYTES - breaks);
        let room = MAX_RUMOR_BYTES - rumor_bytes(&with_breaks(0));
        assert_eq!(room % 2, 0, "the test counts on two bytes a line break");
        let (most, over) = (with_breaks(room / 2), with_breaks(room / 2 + 1));
        assert!(room / 2 > 12_000, "{room}: thousands of line breaks more than the 65535 bytes of a seal held");
        assert_eq!(rumor_bytes(&most), MAX_RUMOR_BYTES);
        let forms = [
            SealTo::classic(),
            SealTo { peer: Some(bob_kem.public_key().clone()), me: None },
            SealTo { peer: None, me: Some(alice_kem.public_key().clone()) },
            SealTo { peer: Some(bob_kem.public_key().clone()), me: Some(alice_kem.public_key().clone()) },
        ];
        for to in &forms {
            let w = wrap_as_to(&alice, pk(&bob), &Envelope::text(&most).encode(), 1_700_000_000, None, Wake::Peer, to).unwrap();
            let mine = w.to_self.as_ref().unwrap();
            match &to.peer {
                Some(_) => opens_hybrid(&w.to_peer, &bob, &bob_kem, &w.rumor_id),
                None => opens_classic(&w.to_peer, &bob, &w.rumor_id),
            }
            match &to.me {
                Some(_) => opens_hybrid(mine, &alice, &alice_kem, &w.rumor_id),
                None => opens_classic(mine, &alice, &w.rumor_id),
            }
            let opened = messenger_giftwrap::open(&bob, Some(&bob_kem), &event_of(&w.to_peer)).unwrap();
            assert_eq!(Envelope::parse(&opened.rumor.content).unwrap().str_field("text"), Some(most.as_str()));
            for copy in [&w.to_peer, mine] {
                let bytes = copy.json.to_string().len();
                assert!((100_000..=MAX_EVENT_BYTES).contains(&bytes), "{bytes}");
            }
            // One line break more: too long, in every form alike.
            match wrap_as_to(&alice, pk(&bob), &Envelope::text(&over).encode(), 1_700_000_000, None, Wake::Peer, to) {
                Err(MessengerError::Invalid(why)) => assert_eq!(why, "message is too long"),
                other => panic!("{to:?}: {:?}", other.map(|w| w.rumor_id)),
            }
        }
        // The builders without a key, and a note to my devices, the same.
        assert!(matches!(wrap_as(&alice, pk(&bob), &Envelope::text(&over).encode(), 1_700_000_000, None, Wake::Peer), Err(MessengerError::Invalid(why)) if why == "message is too long"));
        assert!(matches!(wrap_own(&alice, &Envelope::text(&over).encode(), 1_700_000_000), Err(MessengerError::Invalid(why)) if why == "message is too long"));
    }
}
