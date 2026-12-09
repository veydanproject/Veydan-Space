// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What groups put on the wire (internal/messenger-wire.md §4).
//!
//! **On the group relay**: events of kind 9 signed by a throw-away key,
//! tagged with the group (`h`) and the key that opens them (`k`). The relay
//! learns which group an event belongs to and nothing else: not who wrote
//! it, not what it is. Inside, sealed with the group key, is a payload
//! holding an event signed by the real author: a message or an operation.
//!
//! **In direct messages** (NIP-17, like any DM): invitations, requests to
//! join, the welcome with the log and the keys, key deliveries.

use crate::keys::GroupKey;
use crate::op::{KeyId, Op};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use messenger_core::envelope::KIND_GROUP_TYPING;
use messenger_core::outbound::WireEvent;
use messenger_core::{EventId, MessengerError, PubKey, Result};
use messenger_dm::pushtags;
use nostr::key::Keys;
use nostr::nips::nip44;
use nostr::prelude::*;
use serde::{Deserialize, Serialize};

pub const KIND_GROUP_EVENT: u16 = 9;
/// The journal of the group on the relay: its operations and the chain of
/// its older keys, under a kind the relay keeps for ever (the relay
/// deletes kind 9 by its term, and a newcomer of an old group found no
/// `create`). The same seal, the same tags; messages stay kind 9.
pub use messenger_core::envelope::KIND_GROUP_JOURNAL;
/// A page of the key envelopes of an operation too large for one event
/// (`crate::pages`): sealed as a group event, never subscribed to, asked
/// for by its id.
pub use messenger_core::envelope::KIND_GROUP_KEY_PAGE;
/// The transition: with `true`, every operation and chain is published
/// twice, as `KIND_GROUP_JOURNAL` and as the kind 9 the apps installed
/// before the journal had its own kind listen to. Reading takes both,
/// whatever this says; the journal is idempotent by the id of the
/// operation, so a copy changes nothing. Off by the owner's word of
/// 2026-12-02: hardly a group in use yet, so the journal moves in one
/// step, and an app of before updates to read it.
pub const OPS_ALSO_AS_KIND_9: bool = false;
/// Inner event kinds. They never reach a relay in the open.
pub const KIND_INNER_MESSAGE: u16 = 9;
pub const KIND_INNER_OP: u16 = 39100;

pub const PAYLOAD_VERSION: u32 = 1;
/// Keys one chain event may carry.
pub const MAX_CHAIN_KEYS: usize = 64;
pub const INVITE_TTL_SECS: i64 = 7 * 24 * 3600;

fn crypto(e: impl std::fmt::Display) -> MessengerError {
    MessengerError::Crypto(e.to_string())
}

fn invalid(what: &str) -> MessengerError {
    MessengerError::Invalid(format!("group wire: {what}"))
}

/// A secret for one member, readable by them only.
///
/// The envelope is opaque bytes whose first byte says what it is
/// (`ENVELOPE_NIP44`, `ENVELOPE_HYBRID`); `ct` is their base64. Beside an
/// operation in its own event it travels as this text; in a page
/// (`crate::pages`) as the bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretEnvelope {
    pub to: PubKey,
    /// Base64 of the envelope. Of the classical kind: NIP-44 from the
    /// author of the operation to `to`, which is this very text.
    pub ct: String,
}

/// The first byte of a classical envelope: the version byte of a NIP-44
/// v2 payload, from the author of the operation to the recipient.
pub const ENVELOPE_NIP44: u8 = 0x02;
/// The first byte of a hybrid envelope (`veydan_pq::envelope`, wire §2a),
/// sealed under [`EnvelopeContext::bytes`] to the npub of the recipient
/// and their post-quantum key ([`hybrid_envelope_for`]): it opens with the
/// nsec and the secret of the account together, with neither alone.
pub const ENVELOPE_HYBRID: u8 = 0x51;
/// The refusal of [`open_envelope_of`] for an envelope of a kind this
/// build does not open.
pub const ENVELOPE_UNREADABLE: &str = "group_envelope_unreadable";
/// The refusal of [`open_envelope_of`] for a hybrid envelope on a device
/// that does not hold the secret of the account: nothing is wrong with
/// the envelope, it waits for the secret ([`is_envelope_waiting`]).
pub const ENVELOPE_NO_SECRET: &str = "group_envelope_no_secret";
/// The refusal of [`open_envelope_of`] for a hybrid envelope the secret
/// of this device does not open. One answer for every cause, as the seal
/// gives one (`veydan_pq::OpenError`): the envelope was sealed to the key
/// of another generation of the account (a newer one this device is to be
/// confirmed for, or an older one it has replaced), or under another
/// context, or it is not an envelope at all. It is tried again when the
/// secret of the device changes ([`is_envelope_waiting`]).
pub const ENVELOPE_OTHER_SECRET: &str = "group_envelope_other_secret";

impl SecretEnvelope {
    pub fn from_bytes(to: PubKey, bytes: &[u8]) -> Self {
        Self { to, ct: B64.encode(bytes) }
    }

    /// The envelope itself. `None` for a text that is not base64.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        B64.decode(&self.ct).ok()
    }
}

/// What the hybrid envelope of an operation is bound to: the group, the
/// key the operation announces, and its author. The recipient is part of
/// the sealing key already (wire §2a). The id of the operation cannot be
/// here: it is a hash over the ids of the pages, which are hashes over
/// the envelopes. The key stands for the operation: it is random, and an
/// honest author announces it once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvelopeContext {
    pub group_id: String,
    pub key: KeyId,
    pub author: PubKey,
}

impl EnvelopeContext {
    pub const LABEL: &'static [u8] = b"veydan-group-env/1";

    /// `LABEL ‖ group id (32) ‖ key id (16) ‖ author (32)`.
    pub fn bytes(&self) -> Result<Vec<u8>> {
        let part = |hex_text: &str, len: usize, what: &str| match hex::decode(hex_text) {
            Ok(b) if b.len() == len => Ok(b),
            _ => Err(invalid(what)),
        };
        let mut out = Self::LABEL.to_vec();
        out.extend(part(&self.group_id, 32, "envelope context: group id")?);
        out.extend(part(&self.key.0, 16, "envelope context: key id")?);
        out.extend(part(self.author.as_hex(), 32, "envelope context: author")?);
        Ok(out)
    }
}

impl EnvelopeContext {
    /// The context of the envelopes of `op`: its group, the key it
    /// announces, its author. `None` for an operation without a key.
    pub fn of(op: &Op) -> Option<Self> {
        Some(Self { group_id: op.group_id.clone(), key: op.key.clone()?, author: op.author.clone() })
    }
}

/// The sealed content of a group event.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Payload {
    pub v: u32,
    /// `msg` | `op` | `chain`
    pub t: String,
    /// Signed by the real author. Absent in a `chain`.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub event: serde_json::Value,
    /// Operations that bring a key or a link secret: one envelope per
    /// member who is to have it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub envelopes: Vec<SecretEnvelope>,
    /// `chain`: the keys that were current before this one (base64), for
    /// those who came by a newer link. Nothing here is trusted: a key
    /// only opens events, and what is inside them is signed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
}

/// What a payload turned out to be, authors verified. An operation carries
/// its settings (the node of calls among them), so that variant is the big one;
/// a payload is opened once and dropped, the size is not worth a box.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum Opened {
    Message(InnerMessage),
    Op { op: Op, signed: serde_json::Value, envelopes: Vec<SecretEnvelope> },
    Chain(Vec<GroupKey>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InnerMessage {
    pub id: EventId,
    pub author: PubKey,
    pub created_at: i64,
    /// Application envelope (`{"v","t",…}`), as in DMs.
    pub content: String,
    pub reply_to: Option<EventId>,
}

fn wire(event: &Event) -> Result<WireEvent> {
    Ok(WireEvent {
        id: EventId::parse(&event.id.to_hex()).ok_or_else(|| invalid("event id"))?,
        json: serde_json::to_value(event)?,
    })
}

fn pk(p: &PublicKey) -> PubKey {
    PubKey::parse(&p.to_hex()).expect("nostr public keys are 64 hex chars")
}

/// A message signed by its author, ready to be sealed.
pub fn sign_message(keys: &Keys, group_id: &str, content: &str, created_at: i64, reply_to: Option<&str>) -> Result<Event> {
    let mut b = EventBuilder::new(Kind::from(KIND_INNER_MESSAGE), content)
        .tag(Tag::parse(["h", group_id]).map_err(crypto)?)
        .custom_created_at(Timestamp::from_secs(created_at.max(0) as u64));
    if let Some(id) = reply_to {
        b = b.tag(Tag::parse(["e", id]).map_err(crypto)?);
    }
    b.finalize(keys).map_err(crypto)
}

/// An operation signed by its author. The signature covers the canonical
/// form, so the id of the operation is covered too.
pub fn sign_op(keys: &Keys, op: &Op) -> Result<Event> {
    if op.author.as_hex() != keys.public_key().to_hex() {
        return Err(invalid("an operation is signed by its author"));
    }
    EventBuilder::new(Kind::from(KIND_INNER_OP), op.canonical())
        .tag(Tag::parse(["h", op.group_id.as_str()]).map_err(crypto)?)
        .custom_created_at(Timestamp::from_secs(op.created_at.max(0) as u64))
        .finalize(keys)
        .map_err(crypto)
}

/// The refusal of `verify_op` for an operation of a version newer than
/// this build reads (`OP_VERSION`): kept, not dropped, until an update.
pub const OP_TOO_NEW: &str = "group_op_too_new";
/// How many versions past the one this build reads an operation may be
/// and still be kept for an update. Versions are counted one at a time,
/// so a build is never more than a few behind; anything further is not
/// the future but junk, and junk is dropped: one sealed event of some
/// absurd version would otherwise sit parked on every device for good,
/// the group asking for an update that never brings it.
pub const AHEAD_WINDOW: u32 = 2;

pub fn is_op_too_new(e: &MessengerError) -> bool {
    matches!(e, MessengerError::Invalid(code) if code == OP_TOO_NEW)
}

/// The newest version of operations this device reads. In tests a device
/// may read less than the build does, to stand in for one not updated yet.
fn reads_up_to() -> u32 {
    #[cfg(test)]
    if let Some(v) = READS_UP_TO.with(|c| c.get()) {
        return v;
    }
    crate::op::OP_VERSION
}

#[cfg(test)]
thread_local! {
    pub(crate) static READS_UP_TO: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// Whether a version is one this device keeps for an update: newer than
/// it reads, within `AHEAD_WINDOW` of that.
fn ahead(v: u64) -> bool {
    let reads = u64::from(reads_up_to());
    v > reads && v <= reads + u64::from(AHEAD_WINDOW)
}

/// Is a signed operation event of a version newer than this device
/// reads, and worth waiting for (`ahead`)? Nothing is verified here: the
/// answer is for whoever already holds the event as verified (a welcome
/// kept for after an update) and asks whether it is readable now. One of
/// a version past the window is not waited for: `verify_op` drops it.
pub fn is_ahead(signed: &serde_json::Value) -> bool {
    signed
        .get("content")
        .and_then(|c| c.as_str())
        .and_then(|c| serde_json::from_str::<serde_json::Value>(c).ok())
        .and_then(|head| head.get("v").and_then(|v| v.as_u64()))
        .is_some_and(ahead)
}

/// Check a signed operation event and return the operation. The version
/// is read before the body: a body of a newer version may have a shape
/// this build cannot read, and that is `OP_TOO_NEW`, not a bad operation.
/// What can be checked without the body is checked first all the same:
/// the signer is the author it names and the group is this one, so that
/// whoever keeps a too-new operation for an update (`keep_op_ahead`)
/// keeps nothing a holder of the key wrote in somebody else's name or
/// carried over from another group.
pub fn verify_op(signed: &serde_json::Value, group_id: &str) -> Result<Op> {
    let event: Event = serde_json::from_value(signed.clone()).map_err(|_| invalid("operation event"))?;
    event.verify().map_err(|_| invalid("operation signature"))?;
    if event.kind.as_u16() != KIND_INNER_OP {
        return Err(invalid("not an operation"));
    }
    let head: serde_json::Value = serde_json::from_str(&event.content).map_err(|_| invalid("operation body"))?;
    let v = head.get("v").and_then(|v| v.as_u64()).ok_or_else(|| invalid("operation version"))?;
    if head.get("author").and_then(|a| a.as_str()).and_then(PubKey::parse).is_none_or(|a| a.as_hex() != event.pubkey.to_hex()) {
        return Err(invalid("operation author is not the signer"));
    }
    if head.get("group_id").and_then(|g| g.as_str()) != Some(group_id) {
        return Err(invalid("operation of another group"));
    }
    if ahead(v) {
        return Err(MessengerError::Invalid(OP_TOO_NEW.into()));
    }
    if v > u64::from(reads_up_to()) {
        return Err(invalid("operation version past the window"));
    }
    let op: Op = serde_json::from_value(head).map_err(|_| invalid("operation body"))?;
    // The content must be the canonical form, or ids would differ between devices.
    if op.canonical() != event.content {
        return Err(invalid("operation is not in canonical form"));
    }
    // Pages under a version from before them: a build of that version
    // does not know the field and refuses the operation just above (what
    // it writes back has no pages). Refused here too, so that the journal
    // is the same on both.
    if !op.pages.is_empty() && op.v < crate::op::PAGES_VERSION {
        return Err(invalid("pages in an operation of a version without them"));
    }
    // The same for the word about hybrid envelopes (`Op::hybrid`).
    if op.hybrid && op.v < crate::op::HYBRID_VERSION {
        return Err(invalid("the word about hybrid envelopes in an operation of a version without it"));
    }
    Ok(op)
}

fn verify_message(signed: &serde_json::Value, group_id: &str) -> Result<InnerMessage> {
    let event: Event = serde_json::from_value(signed.clone()).map_err(|_| invalid("message event"))?;
    event.verify().map_err(|_| invalid("message signature"))?;
    if event.kind.as_u16() != KIND_INNER_MESSAGE {
        return Err(invalid("not a message"));
    }
    let tag = |k: &str| event.tags.iter().find(|t| t.kind() == k).and_then(|t| t.as_slice().get(1).cloned());
    if tag("h").as_deref() != Some(group_id) {
        return Err(invalid("message of another group"));
    }
    Ok(InnerMessage {
        id: EventId::parse(&event.id.to_hex()).ok_or_else(|| invalid("event id"))?,
        author: pk(&event.pubkey),
        created_at: event.created_at.as_secs() as i64,
        content: event.content.clone(),
        reply_to: tag("e").and_then(|e| EventId::parse(&e)),
    })
}

/// Seal a payload with the group key into an event for the relay, signed
/// by a key that is used once and thrown away.
///
/// `author` signs nothing here. It makes the mark by which the author's push
/// server tells the author's events from the others; `quiet` says the event
/// is not worth a push to anybody. The key makes the mark of the group, by
/// which a push server tells an event of somebody in the group from one
/// that only names it; `grace` is the key replaced not long ago, whose mark
/// is for the phones that have not told their server the new one yet;
/// what is `quiet` wakes no phone and is sealed without it. See
/// `messenger_dm::pushtags`.
pub fn seal(
    group_id: &str,
    key: &GroupKey,
    grace: Option<&GroupKey>,
    payload: &Payload,
    created_at: i64,
    author: &Keys,
    quiet: bool,
) -> Result<WireEvent> {
    seal_kind(KIND_GROUP_EVENT, group_id, key, grace, payload, created_at, author, quiet)
}

/// The same under another kind: `KIND_GROUP_TYPING`, the ephemeral twin
/// of a group event, which a relay hands on and never keeps.
#[allow(clippy::too_many_arguments)]
fn seal_kind(
    kind: u16,
    group_id: &str,
    key: &GroupKey,
    grace: Option<&GroupKey>,
    payload: &Payload,
    created_at: i64,
    author: &Keys,
    quiet: bool,
) -> Result<WireEvent> {
    seal_bytes(kind, group_id, key, grace, serde_json::to_string(payload)?.as_bytes(), created_at, author, quiet)
}

/// A page of key envelopes (`crate::pages::encode`) as an event for the
/// relay: the seal and the tags of a word of the journal, the bytes of
/// the page inside instead of a payload. Sealed with the key the
/// operation itself is sealed with, the one current before it. Its id is
/// what the operation names.
pub fn seal_page(group_id: &str, key: &GroupKey, page: &[u8], created_at: i64, author: &Keys) -> Result<WireEvent> {
    seal_bytes(KIND_GROUP_KEY_PAGE, group_id, key, None, page, created_at, author, true)
}

#[allow(clippy::too_many_arguments)]
fn seal_bytes(
    kind: u16,
    group_id: &str,
    key: &GroupKey,
    grace: Option<&GroupKey>,
    plain: &[u8],
    created_at: i64,
    author: &Keys,
    quiet: bool,
) -> Result<WireEvent> {
    let sealed = key.seal(plain)?;
    let once = Keys::generate();
    let mut builder = EventBuilder::new(Kind::from(kind), sealed)
        .tag(Tag::parse(["h", group_id]).map_err(crypto)?)
        .tag(Tag::parse(["k", key.id().0.as_str()]).map_err(crypto)?)
        .tag(pushtags::author_tag(author, &once.public_key())?)
        .tag(pushtags::group_tag(key.as_bytes(), &once.public_key())?)
        .custom_created_at(Timestamp::from_secs(created_at.max(0) as u64));
    if let Some(before) = grace.filter(|before| *before != key) {
        builder = builder.tag(pushtags::group_tag(before.as_bytes(), &once.public_key())?);
    }
    if quiet {
        builder = builder.tag(pushtags::silent_tag()?);
    }
    wire(&builder.finalize(&once).map_err(crypto)?)
}

pub fn seal_message(
    group_id: &str,
    key: &GroupKey,
    grace: Option<&GroupKey>,
    signed: &Event,
    author: &Keys,
) -> Result<WireEvent> {
    seal_inner(group_id, key, grace, signed, author, false)
}

/// A note to the members that is not a message (a read receipt): sealed as
/// a message, so that a client that does not know its `t` drops it after
/// the author's signature was checked, and quiet, so that it wakes nobody.
pub fn seal_note(
    group_id: &str,
    key: &GroupKey,
    grace: Option<&GroupKey>,
    signed: &Event,
    author: &Keys,
) -> Result<WireEvent> {
    seal_inner(group_id, key, grace, signed, author, true)
}

/// An operation under kind 9 alone, as a build of before the journal's
/// kind published it (tests).
#[cfg(test)]
pub(crate) fn seal_op_as_kind_9(group_id: &str, key: &GroupKey, signed: &Event, author: &Keys) -> Result<WireEvent> {
    seal_kind(KIND_GROUP_EVENT, group_id, key, None, &op_payload(signed, vec![])?, signed.created_at.as_secs() as i64, author, true)
}

/// A message under the kind of the journal: what no honest client sends,
/// and what a reader drops (tests).
#[cfg(test)]
pub(crate) fn seal_message_as_journal(group_id: &str, key: &GroupKey, signed: &Event, author: &Keys) -> Result<WireEvent> {
    let payload = Payload { v: PAYLOAD_VERSION, t: "msg".into(), event: serde_json::to_value(signed)?, envelopes: vec![], keys: vec![] };
    seal_kind(KIND_GROUP_JOURNAL, group_id, key, None, &payload, signed.created_at.as_secs() as i64, author, true)
}

fn seal_inner(group_id: &str, key: &GroupKey, grace: Option<&GroupKey>, signed: &Event, author: &Keys, quiet: bool) -> Result<WireEvent> {
    let payload = Payload { v: PAYLOAD_VERSION, t: "msg".into(), event: serde_json::to_value(signed)?, envelopes: vec![], keys: vec![] };
    seal(group_id, key, grace, &payload, signed.created_at.as_secs() as i64, author, quiet)
}

/// «I am writing» to the members: sealed as a quiet note, under the
/// ephemeral kind `KIND_GROUP_TYPING`, so that no relay keeps it, no
/// phone is woken, and a client that does not know it drops it after the
/// author's signature was checked (2026-10-24).
pub fn seal_typing(group_id: &str, key: &GroupKey, grace: Option<&GroupKey>, signed: &Event, author: &Keys) -> Result<WireEvent> {
    let payload = Payload { v: PAYLOAD_VERSION, t: "msg".into(), event: serde_json::to_value(signed)?, envelopes: vec![], keys: vec![] };
    seal_kind(KIND_GROUP_TYPING, group_id, key, grace, &payload, signed.created_at.as_secs() as i64, author, true)
}

/// Older keys for the holders of a newer one: one event of the journal
/// (`KIND_GROUP_JOURNAL`). What goes to the relay is [`seal_chain_all`].
pub fn seal_chain(
    group_id: &str,
    key: &GroupKey,
    older: &[GroupKey],
    created_at: i64,
    author: &Keys,
) -> Result<WireEvent> {
    seal_kind(KIND_GROUP_JOURNAL, group_id, key, None, &chain_payload(older), created_at, author, true)
}

/// The chain as it is published: the journal's kind and, through the
/// transition, a copy under kind 9 (`OPS_ALSO_AS_KIND_9`).
pub fn seal_chain_all(
    group_id: &str,
    key: &GroupKey,
    older: &[GroupKey],
    created_at: i64,
    author: &Keys,
) -> Result<Vec<WireEvent>> {
    seal_journal(group_id, key, &chain_payload(older), created_at, author)
}

fn chain_payload(older: &[GroupKey]) -> Payload {
    Payload { v: PAYLOAD_VERSION, t: "chain".into(), event: serde_json::Value::Null, envelopes: vec![], keys: encode_keys(older) }
}

/// An operation: one event of the journal (`KIND_GROUP_JOURNAL`). What
/// goes to the relay is [`seal_op_all`].
pub fn seal_op(
    group_id: &str,
    key: &GroupKey,
    signed: &Event,
    envelopes: Vec<SecretEnvelope>,
    author: &Keys,
) -> Result<WireEvent> {
    seal_kind(KIND_GROUP_JOURNAL, group_id, key, None, &op_payload(signed, envelopes)?, signed.created_at.as_secs() as i64, author, true)
}

/// The operation as it is published: the journal's kind and, through the
/// transition, a copy under kind 9 (`OPS_ALSO_AS_KIND_9`). Two events of
/// the relay, each under its own once-only key; one operation inside.
pub fn seal_op_all(
    group_id: &str,
    key: &GroupKey,
    signed: &Event,
    envelopes: Vec<SecretEnvelope>,
    author: &Keys,
) -> Result<Vec<WireEvent>> {
    seal_journal(group_id, key, &op_payload(signed, envelopes)?, signed.created_at.as_secs() as i64, author)
}

/// How long the sealed content of an operation would be before the seal:
/// what the choice between one event and pages goes by (`crate::pages`).
pub fn op_payload_len(signed: &Event, envelopes: &[SecretEnvelope]) -> Result<usize> {
    Ok(serde_json::to_string(&op_payload(signed, envelopes.to_vec())?)?.len())
}

fn op_payload(signed: &Event, envelopes: Vec<SecretEnvelope>) -> Result<Payload> {
    Ok(Payload { v: PAYLOAD_VERSION, t: "op".into(), event: serde_json::to_value(signed)?, envelopes, keys: vec![] })
}

/// Which kinds a word of the journal is published under now.
pub fn journal_kinds() -> &'static [u16] {
    if OPS_ALSO_AS_KIND_9 {
        &[KIND_GROUP_JOURNAL, KIND_GROUP_EVENT]
    } else {
        &[KIND_GROUP_JOURNAL]
    }
}

fn seal_journal(group_id: &str, key: &GroupKey, payload: &Payload, created_at: i64, author: &Keys) -> Result<Vec<WireEvent>> {
    journal_kinds().iter().map(|kind| seal_kind(*kind, group_id, key, None, payload, created_at, author, true)).collect()
}

/// Open the content of a group event and verify what is inside.
pub fn open(group_id: &str, key: &GroupKey, ciphertext: &str) -> Result<Opened> {
    let plain = key.open(ciphertext)?;
    let payload: Payload = serde_json::from_slice(&plain).map_err(|_| invalid("payload"))?;
    if payload.v == 0 || payload.v > PAYLOAD_VERSION {
        return Err(invalid("payload version"));
    }
    match payload.t.as_str() {
        "msg" => Ok(Opened::Message(verify_message(&payload.event, group_id)?)),
        "op" => Ok(Opened::Op { op: verify_op(&payload.event, group_id)?, signed: payload.event, envelopes: payload.envelopes }),
        "chain" => Ok(Opened::Chain(decode_keys(&payload.keys).into_iter().take(MAX_CHAIN_KEYS).collect())),
        _ => Err(invalid("payload type")),
    }
}

// ─── Secrets for single members ─────────────────────────────────────────────

/// The classical envelope: NIP-44 from the author of the operation to
/// `to`. For a recipient with no post-quantum key on record.
pub fn envelope_for(keys: &Keys, to: &PubKey, secret: &[u8]) -> Result<SecretEnvelope> {
    let peer = PublicKey::from_hex(to.as_hex()).map_err(crypto)?;
    let ct = nip44::encrypt(keys.secret_key(), &peer, B64.encode(secret), nip44::Version::V2).map_err(crypto)?;
    Ok(SecretEnvelope { to: to.clone(), ct })
}

/// The hybrid envelope (`veydan_pq::envelope::seal`, 1220 bytes, first
/// byte [`ENVELOPE_HYBRID`]): the 32 bytes of `secret` sealed to the npub
/// `to` and the post-quantum key `kem` of the same account, under
/// `context`. It names no author and none is needed to open it: that the
/// secret is the one meant is told by the signed operation the envelope
/// came with ([`check_key`]), never by the envelope.
pub fn hybrid_envelope_for(to: &PubKey, kem: &veydan_pq::KemPublicKey, context: &EnvelopeContext, secret: &[u8]) -> Result<SecretEnvelope> {
    let secret: &[u8; veydan_pq::envelope::SECRET_LEN] = secret.try_into().map_err(|_| invalid("a hybrid envelope holds 32 bytes"))?;
    let npub: [u8; 32] = hex::decode(to.as_hex()).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| invalid("envelope: recipient"))?;
    let receiver = veydan_pq::secp256k1::XOnlyPublicKey::from_byte_array(&npub).map_err(crypto)?;
    let sealed = veydan_pq::envelope::seal(&receiver, kem, &context.bytes()?, secret).map_err(crypto)?;
    Ok(SecretEnvelope::from_bytes(to.clone(), &sealed))
}

/// Whether an envelope is a hybrid one, by its first byte alone.
pub fn is_hybrid_envelope(envelope: &SecretEnvelope) -> bool {
    envelope.bytes().as_deref().and_then(|b| b.first()) == Some(&ENVELOPE_HYBRID)
}

/// The envelope addressed to me among those beside an operation.
pub fn envelope_of<'a>(me: &PubKey, envelopes: &'a [SecretEnvelope]) -> Option<&'a SecretEnvelope> {
    envelopes.iter().find(|e| &e.to == me)
}

/// One envelope, opened by what its first byte says it is, under the
/// context of the operation it came with (its group, the key it
/// announces, its author).
///
/// - The classical one is NIP-44 from the author of the operation, so
///   nobody else could have sealed it.
/// - The hybrid one opens with my nsec and `kem`, the post-quantum key of
///   my account, together, and only under `context`: one lifted into
///   another group, another key or another author's operation does not
///   open. Without `kem` it is `ENVELOPE_NO_SECRET`; with a `kem` that
///   does not open it, `ENVELOPE_OTHER_SECRET`. Neither is a verdict on
///   the envelope: it is kept and tried again when the secret of the
///   device changes ([`is_envelope_waiting`]).
/// - A kind this build does not know is `ENVELOPE_UNREADABLE`.
///
/// The hybrid envelope says nothing of who made it, and the seal of a
/// page is signed by a throw-away key: what comes out of here is a
/// secret somebody sealed to me, nothing more. Every caller compares it
/// with what the signed operation announces before keeping it
/// (`GroupService::take_secret`: [`check_key`], or for a new link the
/// key derived from the secret).
pub fn open_envelope_of(keys: &Keys, kem: Option<&veydan_pq::KemSecret>, context: &EnvelopeContext, envelope: &SecretEnvelope) -> Result<Vec<u8>> {
    let bytes = envelope.bytes();
    match bytes.as_deref().and_then(|b| b.first()) {
        Some(&ENVELOPE_NIP44) => {
            let peer = PublicKey::from_hex(context.author.as_hex()).map_err(crypto)?;
            let b64 = nip44::decrypt(keys.secret_key(), &peer, &envelope.ct).map_err(crypto)?;
            B64.decode(b64).map_err(|_| invalid("envelope"))
        }
        Some(&ENVELOPE_HYBRID) => {
            let Some(kem) = kem else { return Err(MessengerError::Invalid(ENVELOPE_NO_SECRET.into())) };
            let nsec = veydan_pq::secp256k1::SecretKey::from_byte_array(&keys.secret_key().to_secret_bytes()).map_err(crypto)?;
            let opened = veydan_pq::envelope::open(&nsec, kem, &context.bytes()?, bytes.as_deref().unwrap_or_default());
            opened.map(|secret| secret.to_vec()).map_err(|_| MessengerError::Invalid(ENVELOPE_OTHER_SECRET.into()))
        }
        _ => Err(MessengerError::Invalid(ENVELOPE_UNREADABLE.into())),
    }
}

pub fn is_envelope_unreadable(e: &MessengerError) -> bool {
    matches!(e, MessengerError::Invalid(code) if code == ENVELOPE_UNREADABLE)
}

/// A hybrid envelope this device cannot open now and may open later:
/// it has no secret of the account, or another one than the envelope was
/// sealed to.
pub fn is_envelope_waiting(e: &MessengerError) -> bool {
    matches!(e, MessengerError::Invalid(code) if code == ENVELOPE_NO_SECRET || code == ENVELOPE_OTHER_SECRET)
}

/// The key an operation announced must be the key the envelope held.
pub fn check_key(announced: &KeyId, bytes: &[u8]) -> Result<GroupKey> {
    let key = GroupKey::from_bytes(bytes)?;
    if &key.id() != announced {
        return Err(invalid("the delivered key is not the announced one"));
    }
    Ok(key)
}

// ─── Direct messages ────────────────────────────────────────────────────────

pub const T_INVITE: &str = "group.invite";
pub const T_INVITE_REPLY: &str = "group.invite_reply";
pub const T_JOIN_REQUEST: &str = "group.join_request";
pub const T_REJECTED: &str = "group.rejected";
pub const T_WELCOME: &str = "group.welcome";
pub const T_KEYS: &str = "group.keys";
/// A member asks for keys of the group this device has not got.
pub const T_KEY_REQUEST: &str = "group.key.request";
/// The keys asked for, from a member who holds them.
pub const T_KEY_ANSWER: &str = "group.key.answer";
/// How many keys one request names, and one answer brings.
pub const MAX_REQUESTED_KEYS: usize = 8;
/// A member tells the managers that their copy of the current key sat in
/// a sync vault the nsec alone opened (internal/messenger-wire.md §4,
/// «Ключ, лежавший в хранилище под одним nsec»): a new key is asked for.
/// An app of before this note passes it by (an unknown `t` of the group
/// protocol).
pub const T_KEY_EXPOSED: &str = "group.key.exposed";

/// What a manager sends to someone they want in the group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub invite_id: String,
    pub group_id: String,
    pub name: String,
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub picture: String,
    pub relay: String,
    pub members: u32,
    pub created_at: i64,
    pub expires_at: i64,
}

/// How far ahead of my clock an invitation may be dated.
pub const INVITE_SKEW_SECS: i64 = 300;

/// How far ahead of my clock an operation of the journal may be dated
/// and still be taken when it comes. One dated later waits here until my
/// clock reaches it (`inbound::AHEAD`): a member whose clock runs a day
/// ahead would otherwise date the group's time line a day ahead, since
/// every next operation is dated after the newest one (2026-12-02, audit
/// §3.5). My own next operation is dated no later than this either.
pub const OP_SKEW_SECS: i64 = INVITE_SKEW_SECS;

/// An operation dated further ahead than this is nobody's honest clock:
/// it is dropped, not kept waiting for days.
pub const OP_AHEAD_MAX_SECS: i64 = 7 * 24 * 3600;

impl Invite {
    /// Whether an invitation that came is one to keep, by my clock `now`:
    /// ids as this app makes them, a name without controls that still shows
    /// something once cleaned, a description and a picture as the log takes
    /// them (`state::check_text`), a relay address,
    /// dated no later than a little ahead of me and good for no more than
    /// a week from that date. The name and the description are shown as
    /// `richtext::normalize` makes them (bidi marks are dropped there).
    pub fn check(&self, now: i64) -> std::result::Result<(), &'static str> {
        use crate::state::{MAX_ABOUT_CHARS, MAX_NAME_CHARS, MAX_PICTURE_CHARS};
        let hex = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !hex(&self.invite_id, 32) {
            return Err("invite_id");
        }
        if !hex(&self.group_id, 64) {
            return Err("group_id");
        }
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) || self.shown_name().is_empty() {
            return Err("name");
        }
        if self.about.chars().count() > MAX_ABOUT_CHARS {
            return Err("about");
        }
        let p = &self.picture;
        if !p.is_empty() && (!p.starts_with("https://") || p.chars().count() > MAX_PICTURE_CHARS) {
            return Err("picture");
        }
        if !self.relay.is_empty() && (self.relay.len() > MAX_PICTURE_CHARS || messenger_core::RelayUrl::parse(&self.relay).is_none()) {
            return Err("relay");
        }
        if self.created_at > now + INVITE_SKEW_SECS || self.expires_at <= now || self.expires_at > self.created_at + INVITE_TTL_SECS {
            return Err("dates");
        }
        Ok(())
    }

    /// The name as it is shown: trimmed, without bidi marks and the like.
    pub fn shown_name(&self) -> String {
        messenger_richtext::normalize(self.name.trim())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteReply {
    pub invite_id: String,
    pub group_id: String,
    pub accept: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequest {
    pub group_id: String,
    #[serde(default)]
    pub note: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejected {
    pub group_id: String,
}

/// Everything a newcomer needs: the log (signed operations) and the keys
/// they are entitled to.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Welcome {
    pub group_id: String,
    pub relay: String,
    /// The journal, every operation signed; empty with `journal_on_relay`.
    pub ops: Vec<serde_json::Value>,
    /// Base64 key bytes: all of them when the group shows its history,
    /// the current one otherwise.
    pub keys: Vec<String>,
    /// Public groups: the secret of the current link (base64), so that the
    /// newcomer can share the link too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// The journal is not here: the reader takes it from the relay, where
    /// it lives for ever under `KIND_GROUP_JOURNAL` (2026-12-02). A welcome
    /// of any size then fits one message. Not sent (`WELCOME_CARRIES_JOURNAL`):
    /// a build of before reads nothing of it, and a newcomer to a group
    /// whose history is closed could not read the journal from the relay.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub journal_on_relay: bool,
    /// The epoch of `link`, when the journal that would tell it is not here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_epoch: Option<u32>,
    /// Who made the group: the author of its `create` (hex), not its owner
    /// of now. A reader whose journal is to come from the relay takes the
    /// first `create` by this author alone, so that a holder of a key of
    /// the group cannot forge one in their own name (audit §3.6). Absent
    /// in a welcome of before, which then binds nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
}

/// Whether a welcome carries the journal. Yes: the words of the journal
/// on the relay are sealed with the key of their day, and a group whose
/// history is closed gives a newcomer the current key alone, so the
/// journal before them is theirs to read from the welcome only. A welcome
/// without it (`journal_on_relay`) is read all the same: it fits where
/// every key comes with it (a group of my snapshot, with the archive).
pub const WELCOME_CARRIES_JOURNAL: bool = true;

/// Keys for a member who lacks them.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyDelivery {
    pub group_id: String,
    pub keys: Vec<String>,
}

/// A member's device asks for keys of the group it is to hold and has
/// not got (`GroupService::request_keys`): the journal names them, their
/// envelopes never came or do not open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRequest {
    pub group_id: String,
    /// The ids of the keys asked for (32 hex each), at most
    /// [`MAX_REQUESTED_KEYS`]; none: the current key of the group.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
}

/// [`T_KEY_EXPOSED`]: the group and the id of the key, nothing more.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyExposed {
    pub group_id: String,
    /// The id of the key (32 hex).
    pub key: String,
}

/// The answer to a [`KeyRequest`]: the keys themselves (base64, as in
/// `group.keys`). The receiver takes only those it asked for and the
/// journal names, each told by its id.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyAnswer {
    pub group_id: String,
    pub keys: Vec<String>,
}

pub fn encode_keys(keys: &[GroupKey]) -> Vec<String> {
    keys.iter().map(|k| B64.encode(k.as_bytes())).collect()
}

pub fn decode_keys(list: &[String]) -> Vec<GroupKey> {
    list.iter().filter_map(|s| B64.decode(s).ok()).filter_map(|b| GroupKey::from_bytes(&b).ok()).collect()
}

/// `{"v":1,"t":"group.invite", …fields}`: the DM envelope of a group message.
pub fn encode_secret(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

pub fn decode_secret(s: &str) -> Option<Vec<u8>> {
    B64.decode(s).ok()
}

pub fn dm_envelope<T: Serialize>(t: &str, body: &T) -> Result<String> {
    let mut e = messenger_core::Envelope::new(t);
    if let serde_json::Value::Object(map) = serde_json::to_value(body)? {
        e.fields = map;
    }
    Ok(e.encode())
}

pub fn dm_body<T: for<'de> Deserialize<'de>>(e: &messenger_core::Envelope) -> Result<T> {
    serde_json::from_value(serde_json::Value::Object(e.fields.clone())).map_err(|_| invalid("direct message body"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::op::OpBody;

    const GID: &str = "00000000000000000000000000000000000000000000000000000000000000aa";

    fn me(k: &Keys) -> PubKey {
        pk(&k.public_key())
    }

    #[test]
    fn relay_sees_neither_author_nor_content() {
        let alice = Keys::generate();
        let key = GroupKey::generate().unwrap();
        let signed = sign_message(&alice, GID, r#"{"v":1,"t":"text","text":"secret words"}"#, 1_700_000_000, None).unwrap();
        let a = seal_message(GID, &key, None, &signed, &alice).unwrap();
        let b = seal_message(GID, &key, None, &signed, &alice).unwrap();
        let text = a.json.to_string();
        assert!(!text.contains(&alice.public_key().to_hex()), "the author is not on the outside");
        assert!(!text.contains("secret words"));
        assert!(!text.contains(&pushtags::author_key(&alice)), "neither is the key of the author's marks");
        assert_ne!(a.json["pubkey"], b.json["pubkey"], "a new throw-away signer every time");
        assert_eq!(a.json["kind"], 9);
        let tags = a.json["tags"].as_array().unwrap();
        assert!(tags.iter().any(|t| t[0] == "h" && t[1] == GID));
        assert!(tags.iter().any(|t| t[0] == "k" && t[1] == key.id().0.as_str()));
        let outer: Event = serde_json::from_value(a.json.clone()).unwrap();
        outer.verify().unwrap();

        match open(GID, &key, a.json["content"].as_str().unwrap()).unwrap() {
            Opened::Message(m) => {
                assert_eq!(m.author, me(&alice));
                assert_eq!(m.created_at, 1_700_000_000);
                assert!(m.content.contains("secret words"));
                assert_eq!(m.id.as_hex(), signed.id.to_hex());
            }
            other => panic!("{other:?}"),
        }
        assert!(open(GID, &GroupKey::generate().unwrap(), a.json["content"].as_str().unwrap()).is_err());
        assert!(open(&"bb".repeat(32), &key, a.json["content"].as_str().unwrap()).is_err(), "sealed for another group");
    }

    #[test]
    fn operations_are_bound_to_their_signer() {
        let alice = Keys::generate();
        let mallory = Keys::generate();
        let key = GroupKey::generate().unwrap();
        let op = Op::new(GID, &me(&alice), vec![crate::op::OpId("p".into())], 5, OpBody::RotateKey).with_key(key.id());
        let signed = sign_op(&alice, &op).unwrap();
        assert!(sign_op(&mallory, &op).is_err(), "nobody signs for someone else");
        let json = serde_json::to_value(&signed).unwrap();
        assert_eq!(verify_op(&json, GID).unwrap(), op);
        assert_eq!(verify_op(&json, GID).unwrap().id(), op.id());
        assert!(verify_op(&json, &"bb".repeat(32)).is_err());

        // Mallory signs an operation that names Alice as the author.
        let forged = EventBuilder::new(Kind::from(KIND_INNER_OP), op.canonical()).finalize(&mallory).unwrap();
        assert!(verify_op(&serde_json::to_value(&forged).unwrap(), GID).is_err());
        // A tampered event does not verify.
        let mut tampered = json.clone();
        tampered["content"] = serde_json::Value::String(op.canonical().replace("rotate_key", "disband"));
        assert!(verify_op(&tampered, GID).is_err());
        // Not canonical: same meaning, different bytes.
        let spaced = EventBuilder::new(Kind::from(KIND_INNER_OP), op.canonical().replace("\"v\":1", "\"v\": 1")).finalize(&alice).unwrap();
        assert!(verify_op(&serde_json::to_value(&spaced).unwrap(), GID).is_err());

        let envelope = envelope_for(&alice, &me(&mallory), key.as_bytes()).unwrap();
        let sealed = seal_op(GID, &key, &signed, vec![envelope], &alice).unwrap();
        match open(GID, &key, sealed.json["content"].as_str().unwrap()).unwrap() {
            Opened::Op { op: got, envelopes, .. } => {
                assert_eq!(got, op);
                assert_eq!(envelopes.len(), 1);
            }
            other => panic!("{other:?}"),
        }
    }

    /// The context of an envelope of `author` in the group of the tests.
    fn from(author: &Keys) -> EnvelopeContext {
        EnvelopeContext { group_id: GID.into(), key: KeyId("11".repeat(16)), author: me(author) }
    }

    fn pqs(n: u8) -> veydan_pq::KemSecret {
        veydan_pq::AccountSecret::from_bytes([n; 32]).kem()
    }

    /// An envelope is told by its first byte: the classical one opens as
    /// NIP-44 from the author of the operation, the hybrid one with the
    /// secret of the account, anything else is not readable.
    #[test]
    fn an_envelope_is_opened_by_what_its_first_byte_says() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let mallory = Keys::generate();
        let key = GroupKey::generate().unwrap();
        let classical = envelope_for(&alice, &me(&bob), key.as_bytes()).unwrap();
        let bytes = classical.bytes().unwrap();
        assert_eq!((bytes.len(), bytes[0], classical.ct.len()), (131, ENVELOPE_NIP44, 176));
        assert!(!is_hybrid_envelope(&classical));
        assert_eq!(SecretEnvelope::from_bytes(me(&bob), &bytes), classical, "the text beside an operation and the bytes in a page are one envelope");
        assert_eq!(open_envelope_of(&bob, None, &from(&alice), &classical).unwrap(), key.as_bytes());
        // The secret of the account has no part in it.
        assert_eq!(open_envelope_of(&bob, Some(&pqs(1)), &from(&alice), &classical).unwrap(), key.as_bytes());
        assert_eq!(envelope_of(&me(&bob), std::slice::from_ref(&classical)), Some(&classical));
        // Sealed by alice: it does not open as from anybody else, nor for anybody else.
        assert!(open_envelope_of(&bob, None, &from(&mallory), &classical).is_err());
        assert!(open_envelope_of(&mallory, None, &from(&alice), &classical).is_err());
        assert_eq!(envelope_of(&me(&mallory), std::slice::from_ref(&classical)), None, "none is addressed to her");
        // Something that begins as a hybrid one waits for a secret that
        // opens it: nothing tells garbage from an envelope to another key.
        let mut hybrid = vec![ENVELOPE_HYBRID];
        hybrid.extend([7u8; 1219]);
        let hybrid = SecretEnvelope::from_bytes(me(&bob), &hybrid);
        assert!(is_hybrid_envelope(&hybrid));
        let err = open_envelope_of(&bob, None, &from(&alice), &hybrid).unwrap_err();
        assert!(matches!(&err, MessengerError::Invalid(code) if code == ENVELOPE_NO_SECRET) && is_envelope_waiting(&err), "{err}");
        let err = open_envelope_of(&bob, Some(&pqs(1)), &from(&alice), &hybrid).unwrap_err();
        assert!(matches!(&err, MessengerError::Invalid(code) if code == ENVELOPE_OTHER_SECRET) && is_envelope_waiting(&err), "{err}");
        // Anything unknown: not readable here, and said so.
        for other in [vec![0x7f, 1, 2], vec![]] {
            let err = open_envelope_of(&bob, Some(&pqs(1)), &from(&alice), &SecretEnvelope::from_bytes(me(&bob), &other)).unwrap_err();
            assert!(is_envelope_unreadable(&err) && !is_envelope_waiting(&err), "{err}");
        }
        let err = open_envelope_of(&bob, None, &from(&alice), &SecretEnvelope { to: me(&bob), ct: "not base64!".into() }).unwrap_err();
        assert!(is_envelope_unreadable(&err), "{err}");
    }

    /// The test of task 3б at the wire: what a relay holds of a hybrid
    /// envelope does not open with the nsec of its recipient alone.
    #[test]
    fn a_hybrid_envelope_opens_with_the_nsec_and_the_secret_together_and_only_under_its_context() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let mallory = Keys::generate();
        let key = GroupKey::generate().unwrap();
        let (bobs, others) = (pqs(1), pqs(2));
        let context = from(&alice);
        let sealed = hybrid_envelope_for(&me(&bob), bobs.public_key(), &context, key.as_bytes()).unwrap();
        let bytes = sealed.bytes().unwrap();
        assert_eq!((bytes.len(), bytes[0]), (veydan_pq::envelope::LEN, ENVELOPE_HYBRID));
        assert_eq!(bytes.len(), 1220);
        assert!(is_hybrid_envelope(&sealed));
        assert_eq!(SecretEnvelope::from_bytes(me(&bob), &bytes), sealed);
        // Both secrets: the key.
        assert_eq!(check_key(&key.id(), &open_envelope_of(&bob, Some(&bobs), &context, &sealed).unwrap()).unwrap(), key);
        // The nsec alone — what a quantum computer finds from the npub: nothing.
        let err = open_envelope_of(&bob, None, &context, &sealed).unwrap_err();
        assert!(matches!(&err, MessengerError::Invalid(code) if code == ENVELOPE_NO_SECRET), "{err}");
        // The nsec with the secret of another account, or of another
        // generation of this one: nothing.
        let err = open_envelope_of(&bob, Some(&others), &context, &sealed).unwrap_err();
        assert!(matches!(&err, MessengerError::Invalid(code) if code == ENVELOPE_OTHER_SECRET), "{err}");
        // The secret of the account with another nsec: nothing.
        assert!(open_envelope_of(&mallory, Some(&bobs), &context, &sealed).is_err());
        // Lifted into another group, under another key, into another
        // author's operation: nothing.
        let elsewhere = [
            EnvelopeContext { group_id: "bb".repeat(32), ..context.clone() },
            EnvelopeContext { key: KeyId("22".repeat(16)), ..context.clone() },
            EnvelopeContext { author: me(&mallory), ..context.clone() },
        ];
        for other in elsewhere {
            let err = open_envelope_of(&bob, Some(&bobs), &other, &sealed).unwrap_err();
            assert!(is_envelope_waiting(&err), "{err}");
        }
        // Two seals of one secret are not alike, and a changed byte opens nothing.
        let again = hybrid_envelope_for(&me(&bob), bobs.public_key(), &context, key.as_bytes()).unwrap();
        assert_ne!(again, sealed);
        let mut bent = bytes.clone();
        bent[700] ^= 1;
        assert!(open_envelope_of(&bob, Some(&bobs), &context, &SecretEnvelope::from_bytes(me(&bob), &bent)).is_err());
        // It holds a key of 32 bytes and nothing else.
        assert!(hybrid_envelope_for(&me(&bob), bobs.public_key(), &context, &[1u8; 31]).is_err());
    }

    #[test]
    fn the_context_of_a_hybrid_envelope_golden_bytes() {
        let context = EnvelopeContext { group_id: GID.into(), key: KeyId("11".repeat(16)), author: PubKey::parse(&"ab".repeat(32)).unwrap() };
        let bytes = context.bytes().unwrap();
        assert_eq!(bytes.len(), 98);
        assert_eq!(hex::encode(&bytes), [hex::encode("veydan-group-env/1"), GID.to_string(), "11".repeat(16), "ab".repeat(32)].concat());
        // Another group, key or author is another context.
        let other = |f: &dyn Fn(&mut EnvelopeContext)| {
            let mut c = context.clone();
            f(&mut c);
            c.bytes().unwrap()
        };
        assert_ne!(other(&|c| c.group_id = "ff".repeat(32)), bytes);
        assert_ne!(other(&|c| c.key = KeyId("22".repeat(16))), bytes);
        assert_ne!(other(&|c| c.author = PubKey::parse(&"cd".repeat(32)).unwrap()), bytes);
        // What is not a group id or a key id has no context.
        assert!(EnvelopeContext { group_id: "g1".into(), ..context.clone() }.bytes().is_err());
        assert!(EnvelopeContext { key: KeyId("k".into()), ..context.clone() }.bytes().is_err());
    }

    /// Pages under a version that has none: refused where a build of that
    /// version refuses it, so that the journal is one on both.
    #[test]
    fn pages_under_a_version_without_them_are_no_operation() {
        let alice = Keys::generate();
        let key = GroupKey::generate().unwrap();
        let pages = vec![crate::op::PageRef { id: "1".repeat(64), from: me(&alice) }];
        let good = Op::new(GID, &me(&alice), vec![crate::op::OpId("p".into())], 5, OpBody::RotateKey).with_key(key.id()).with_pages(pages);
        assert_eq!(good.v, 3);
        assert_eq!(verify_op(&serde_json::to_value(sign_op(&alice, &good).unwrap()).unwrap(), GID).unwrap(), good);
        for v in [1, 2] {
            let mut low = good.clone();
            low.v = v;
            let signed = serde_json::to_value(sign_op(&alice, &low).unwrap()).unwrap();
            let err = verify_op(&signed, GID).unwrap_err();
            assert!(!is_op_too_new(&err), "v{v}: {err}");
            // A build of before the pages: the field is not its own, so
            // what it writes back is not what was signed.
            let content = low.canonical();
            let without: String = {
                let mut head: serde_json::Value = serde_json::from_str(&content).unwrap();
                head.as_object_mut().unwrap().remove("pages");
                serde_json::from_value::<Op>(head).unwrap().canonical()
            };
            assert_ne!(without, content);
        }
        // Read by a build of version 2, the operation as it is written
        // (version 3) is the future: kept for the update.
        READS_UP_TO.with(|c| c.set(Some(2)));
        let err = verify_op(&serde_json::to_value(sign_op(&alice, &good).unwrap()).unwrap(), GID).unwrap_err();
        READS_UP_TO.with(|c| c.set(None));
        assert!(is_op_too_new(&err), "{err}");
    }

    #[test]
    fn an_operation_of_a_newer_version_is_too_new_not_bad() {
        let alice = Keys::generate();
        let key = GroupKey::generate().unwrap();
        let mut op = Op::new(GID, &me(&alice), vec![crate::op::OpId("p".into())], 5, OpBody::RotateKey).with_key(key.id());
        op.v = crate::op::OP_VERSION + 1;
        let signed = serde_json::to_value(sign_op(&alice, &op).unwrap()).unwrap();
        let err = verify_op(&signed, GID).unwrap_err();
        assert!(is_op_too_new(&err), "{err}");
        assert!(!is_op_too_new(&invalid("operation body")));
        // Sealed, the same: the error comes through `open`.
        let sealed = seal_op(GID, &key, &sign_op(&alice, &op).unwrap(), vec![], &alice).unwrap();
        assert!(is_op_too_new(&open(GID, &key, sealed.json["content"].as_str().unwrap()).unwrap_err()));
        // A body this build knows, of the version it is written in.
        let timed = Op::new(GID, &me(&alice), vec![crate::op::OpId("p".into())], 5, OpBody::SetMuted { who: me(&alice), muted: true, until: Some(9) });
        assert_eq!(timed.v, 2);
        let signed = serde_json::to_value(sign_op(&alice, &timed).unwrap()).unwrap();
        assert_eq!(verify_op(&signed, GID).unwrap(), timed);
        // The same event on a device that reads version 1 only: too new,
        // while an operation of version 1 is read as ever.
        READS_UP_TO.with(|c| c.set(Some(1)));
        assert!(is_op_too_new(&verify_op(&signed, GID).unwrap_err()));
        let plain = Op::new(GID, &me(&alice), vec![crate::op::OpId("p".into())], 5, OpBody::SetMuted { who: me(&alice), muted: true, until: None });
        assert_eq!(plain.v, 1);
        assert_eq!(verify_op(&serde_json::to_value(sign_op(&alice, &plain).unwrap()).unwrap(), GID).unwrap(), plain);
        READS_UP_TO.with(|c| c.set(None));
        // No version at all is a bad operation, not a future one.
        let bare = EventBuilder::new(Kind::from(KIND_INNER_OP), r#"{"group_id":"g"}"#).finalize(&alice).unwrap();
        assert!(!is_op_too_new(&verify_op(&serde_json::to_value(&bare).unwrap(), GID).unwrap_err()));
    }

    #[test]
    fn a_too_new_operation_is_kept_only_in_its_signers_name_for_its_group_and_within_the_window() {
        let alice = Keys::generate();
        let mallory = Keys::generate();
        let key = GroupKey::generate().unwrap();
        let ahead = |author: &Keys, group: &str, v: u32| {
            let mut op = Op::new(group, &me(author), vec![crate::op::OpId("p".into())], 5, OpBody::RotateKey).with_key(key.id());
            op.v = v;
            op
        };
        // In alice's name, signed by mallory: a forgery, not the future.
        let content = ahead(&alice, GID, crate::op::OP_VERSION + 1).canonical();
        let forged = serde_json::to_value(EventBuilder::new(Kind::from(KIND_INNER_OP), content).finalize(&mallory).unwrap()).unwrap();
        let err = verify_op(&forged, GID).unwrap_err();
        assert!(!is_op_too_new(&err), "{err}");
        // Of another group: the same.
        let other = "ff".repeat(32);
        let elsewhere = serde_json::to_value(sign_op(&alice, &ahead(&alice, &other, crate::op::OP_VERSION + 1)).unwrap()).unwrap();
        let err = verify_op(&elsewhere, GID).unwrap_err();
        assert!(!is_op_too_new(&err), "{err}");
        assert!(is_op_too_new(&verify_op(&elsewhere, &other).unwrap_err()), "for its own group it is the future");
        // Sealed, the same: nothing of it is parked.
        let sealed = seal_op(GID, &key, &sign_op(&alice, &ahead(&alice, &other, crate::op::OP_VERSION + 1)).unwrap(), vec![], &alice).unwrap();
        assert!(!is_op_too_new(&open(GID, &key, sealed.json["content"].as_str().unwrap()).unwrap_err()));
        // Within the window: the future. Past it: junk, whoever signed it.
        let reads = crate::op::OP_VERSION;
        for v in reads + 1..=reads + AHEAD_WINDOW {
            let signed = serde_json::to_value(sign_op(&alice, &ahead(&alice, GID, v)).unwrap()).unwrap();
            assert!(is_op_too_new(&verify_op(&signed, GID).unwrap_err()), "v{v}");
            assert!(is_ahead(&signed), "v{v}");
        }
        for v in [reads + AHEAD_WINDOW + 1, 99, u32::MAX] {
            let signed = serde_json::to_value(sign_op(&alice, &ahead(&alice, GID, v)).unwrap()).unwrap();
            let err = verify_op(&signed, GID).unwrap_err();
            assert!(!is_op_too_new(&err), "v{v}: {err}");
            assert!(!is_ahead(&signed), "v{v}: nothing waits for it");
        }
    }

    fn outer_tag(w: &WireEvent, name: &str) -> Option<String> {
        w.json["tags"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t[0] == name)
            .map(|t| t[1].as_str().unwrap().to_string())
    }

    #[test]
    fn a_message_is_worth_a_push_and_what_serves_the_group_is_not() {
        let alice = Keys::generate();
        let key = GroupKey::generate().unwrap();
        let signed = sign_message(&alice, GID, r#"{"v":1,"t":"text","text":"hi"}"#, 1_700_000_000, None).unwrap();
        let message = seal_message(GID, &key, None, &signed, &alice).unwrap();
        assert_eq!(outer_tag(&message, "silent"), None);

        let op = Op::new(GID, &me(&alice), vec![crate::op::OpId("p".into())], 5, OpBody::RotateKey).with_key(key.id());
        let sealed_op = seal_op(GID, &key, &sign_op(&alice, &op).unwrap(), vec![], &alice).unwrap();
        assert_eq!(outer_tag(&sealed_op, "silent").as_deref(), Some("1"));

        let chain = seal_chain(GID, &key, &[GroupKey::generate().unwrap()], 1_700_000_000, &alice).unwrap();
        assert_eq!(outer_tag(&chain, "silent").as_deref(), Some("1"));

        // The tags changed nothing inside.
        assert!(matches!(open(GID, &key, message.json["content"].as_str().unwrap()).unwrap(), Opened::Message(_)));
        assert!(matches!(open(GID, &key, sealed_op.json["content"].as_str().unwrap()).unwrap(), Opened::Op { .. }));
    }

    #[test]
    fn the_author_is_recognized_by_the_holder_of_the_authors_mark_key_only() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let key = GroupKey::generate().unwrap();
        let signed = sign_message(&alice, GID, r#"{"v":1,"t":"text","text":"hi"}"#, 1_700_000_000, None).unwrap();
        let sealed = seal_message(GID, &key, None, &signed, &alice).unwrap();

        let mark = outer_tag(&sealed, "vp").unwrap();
        let signer = sealed.json["pubkey"].as_str().unwrap();
        assert_eq!(pushtags::author_mark(&pushtags::author_key(&alice), signer).unwrap(), mark);
        assert_ne!(pushtags::author_mark(&pushtags::author_key(&bob), signer).unwrap(), mark);

        // Every event has a mark, and no two are alike: a mark says nothing
        // to the one who cannot check it.
        let again = seal_message(GID, &key, None, &signed, &alice).unwrap();
        assert_ne!(outer_tag(&again, "vp").unwrap(), mark);
    }

    #[test]
    fn the_group_is_recognized_by_the_holders_of_its_key_only() {
        let alice = Keys::generate();
        let (key, before, stranger) = (GroupKey::generate().unwrap(), GroupKey::generate().unwrap(), GroupKey::generate().unwrap());
        let signed = sign_message(&alice, GID, r#"{"v":1,"t":"text","text":"hi"}"#, 1_700_000_000, None).unwrap();
        let marks = |sealed: &WireEvent| -> Vec<String> {
            let tags = sealed.json["tags"].as_array().unwrap();
            tags.iter().filter(|t| t[0] == "gp").map(|t| t[1].as_str().unwrap().to_string()).collect()
        };
        let mark = |key: &GroupKey, sealed: &WireEvent| {
            pushtags::group_mark(&pushtags::group_push_key(key.as_bytes()), sealed.json["pubkey"].as_str().unwrap()).unwrap()
        };

        let sealed = seal_message(GID, &key, None, &signed, &alice).unwrap();
        assert_eq!(marks(&sealed), vec![mark(&key, &sealed)]);
        assert_ne!(marks(&sealed), vec![mark(&stranger, &sealed)], "naming the group is not enough");
        assert!(!sealed.json.to_string().contains(&pushtags::group_push_key(key.as_bytes())), "the key of the marks stays inside");

        // Not long after a change of the key: the key before marks too.
        let sealed = seal_message(GID, &key, Some(&before), &signed, &alice).unwrap();
        assert_eq!(marks(&sealed), vec![mark(&key, &sealed), mark(&before, &sealed)]);
        let sealed = seal_message(GID, &key, Some(&key), &signed, &alice).unwrap();
        assert_eq!(marks(&sealed).len(), 1, "one key, one mark");

        // What serves the group is marked as well: every event of a group looks the same from outside.
        let op = Op::new(GID, &me(&alice), vec![crate::op::OpId("p".into())], 5, OpBody::RotateKey).with_key(key.id());
        let sealed = seal_op(GID, &key, &sign_op(&alice, &op).unwrap(), vec![], &alice).unwrap();
        assert_eq!(marks(&sealed), vec![mark(&key, &sealed)]);
    }

    #[test]
    fn envelopes_open_for_their_addressee_only() {
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let key = GroupKey::generate().unwrap();
        let list = vec![envelope_for(&alice, &me(&bob), key.as_bytes()).unwrap()];
        let got = open_envelope_of(&bob, None, &from(&alice), envelope_of(&me(&bob), &list).unwrap()).unwrap();
        assert_eq!(check_key(&key.id(), &got).unwrap(), key);
        assert!(envelope_of(&me(&carol), &list).is_none(), "nothing addressed to carol");
        assert!(open_envelope_of(&bob, None, &from(&carol), envelope_of(&me(&bob), &list).unwrap()).is_err(), "not from the claimed author");
        assert!(check_key(&GroupKey::generate().unwrap().id(), &got).is_err(), "not the announced key");
    }

    #[test]
    fn direct_message_bodies() {
        let inv = Invite {
            invite_id: "i1".into(),
            group_id: GID.into(),
            name: "Team".into(),
            about: String::new(),
            picture: String::new(),
            relay: "wss://r.example".into(),
            members: 4,
            created_at: 10,
            expires_at: 10 + INVITE_TTL_SECS,
        };
        let text = dm_envelope(T_INVITE, &inv).unwrap();
        let e = messenger_core::Envelope::parse(&text).unwrap();
        assert_eq!(e.t, T_INVITE);
        assert_eq!(dm_body::<Invite>(&e).unwrap(), inv);
        assert!(dm_body::<InviteReply>(&e).is_err());
        let keys = vec![GroupKey::generate().unwrap(), GroupKey::generate().unwrap()];
        let mut encoded = encode_keys(&keys);
        encoded.push("garbage".into());
        assert_eq!(decode_keys(&encoded), keys);
    }
}
