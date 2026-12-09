// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The gift wrap (NIP-59): rumor → seal (kind 13, signed by its author) →
//! wrap (kind 1059, signed by a one-time key). The one place of the
//! messenger that seals the outer layer of a wrap and the one place that
//! opens it (internal/messenger-wire.md §0, «Внешний слой обёртки»;
//! internal/pq-plan.md §3, decisions D2, D4, D5, D9).
//!
//! The outer layer has two forms, told apart by the first byte of the
//! `content`:
//!
//! - **NIP-44 v2** (`0x02`): `nip44(one-time key → receiver, JSON of the
//!   seal)`, what every NIP-59 client writes and reads;
//! - **hybrid** (`0x50`, `veydan_pq::wrap`): the same seal under a key made
//!   of the ECDH of the one-time key with the receiver's npub *and* an
//!   ML-KEM-768 encapsulation to the receiver's post-quantum key. The nsec
//!   alone, which a quantum computer finds from the npub, does not open it.
//!
//! The kind, the tags, the one-time author, the seal and the rumor are the
//! same in both: a relay, a push server and the proof of a report see what
//! they saw.
//!
//! **Sealing** ([`gift_wrap`], [`outer`]) takes the post-quantum key of
//! the receiver as an `Option`: a key gives the hybrid form and nothing
//! else — a hybrid seal that fails is an error, never a NIP-44 wrap in its
//! place; no key gives NIP-44. Whether a key is known is the caller's
//! question (`messenger_dm::PqDirectory`), and there is no other switch.
//!
//! **Size** ([`MAX_EVENT_BYTES`], [`MAX_SEAL_BYTES`], [`MAX_RUMOR_BYTES`]).
//! A wrap is one event, and a relay takes an event of 131 072 bytes at
//! most. The two forms hold the same and are held to the same: a wrap
//! whose event would be larger is not built ([`SealError::TooLong`]),
//! whichever form it would have had, and nothing smaller is refused. The
//! check is here and nowhere else ([`outer`]). A text, an edit and a note
//! build their wraps before anything of them is stored or queued, so what
//! does not fit is refused whole and at once; a file is up by then (its
//! wrap names the hashes of its parts).
//!
//! **Opening** ([`open`], [`open_kind`], [`open_outer`]) takes the
//! post-quantum keys of this device ([`Kems`]): the key of its secret and,
//! after it, the keys of the secrets that one replaced ([`Held::earlier`],
//! decision D21 of the plan), each tried in turn. A plain
//! `Option<&KemSecret>` is the one key or none. A hybrid wrap that this
//! device cannot open — it holds no key, or none of its keys is the one
//! the wrap was sealed to — is [`Unopened::Sealed`], whichever key failed
//! and however many were tried: not an error, a wrap to keep until the
//! secret of the account comes (`msg_pq_pending`). Everything else that
//! does not open is [`Unopened::Refused`], as it always was. Sealing
//! knows no earlier key.

#![forbid(unsafe_code)]

use nostr::nips::nip44;
use nostr::nips::nip59::GiftWrapSealBuilder;
use nostr::prelude::*;
use sha2::{Digest, Sha256};
use std::sync::{Arc, RwLock};

pub use veydan_pq::{KemPublicKey, KemSecret};

/// The kind of a gift wrap.
pub const KIND_GIFT_WRAP: u16 = 1059;
/// What a hybrid `content` weighs over the NIP-44 one, in characters:
/// 1089 bytes (the version byte and the ML-KEM-768 ciphertext) in base64.
pub const HYBRID_OVERHEAD_CHARS: usize = veydan_pq::wrap::OVERHEAD / 3 * 4;
/// NIP-59: the date of a seal and of a wrap lies up to two days back.
const TWEAK_SECS: u64 = 172_800;

/// The largest event a wrap may be, in bytes of its JSON: what the relays
/// of the project take (`limits.max_event_bytes` of vrelay, `maxEventSize`
/// of strfry; `messenger_transport::ws::MAX_MESSAGE_BYTES`, the largest
/// message read from a relay, is twice this). A relay answers a larger
/// event `invalid: event too large`, so one is never built.
pub const MAX_EVENT_BYTES: usize = veydan_pq::wrap::EVENT_BYTES;

/// The most bytes of the JSON of a seal a wrap holds, in either form:
/// 81 920.
///
/// It follows from [`MAX_EVENT_BYTES`] and the padding of NIP-44, which
/// above 65 536 bytes goes by steps of 16 384: a seal of 81 920 bytes
/// makes a `content` of 109 324 characters under NIP-44 and of 110 776
/// under the hybrid seal (an event of some 111 KB); a seal one byte
/// longer is padded to 98 304 bytes, whose base64 alone is 131 168
/// characters, more than a whole event, in either form. The hybrid seal
/// stops at the same number by itself (`veydan_pq::wrap::MAX_PLAINTEXT`,
/// where the arithmetic is held at compile time); NIP-44 as `nostr`
/// writes it would go on, into events no relay takes.
pub const MAX_SEAL_BYTES: usize = veydan_pq::wrap::MAX_PLAINTEXT;

/// The most bytes of the JSON of a rumor whose seal ([`seal_of`]) is
/// within [`MAX_SEAL_BYTES`], for whoever sizes a message before it is
/// built: 57 344. The seal carries the rumor under NIP-44 in base64, and
/// below 65 536 bytes the padding goes by steps of 8 192: a rumor of
/// 57 344 bytes makes a seal of some 76.9 KB, one byte more a seal of
/// some 87.8 KB. (The test `the_largest_rumor_…` holds the number.)
pub const MAX_RUMOR_BYTES: usize = 57_344;

/// Nothing was sealed. Never a reason to seal another way.
#[derive(Debug, thiserror::Error)]
pub enum SealError {
    /// What is sent is too long for one event: the JSON of the seal is
    /// this many bytes, over [`MAX_SEAL_BYTES`], or the event of the wrap
    /// would be over [`MAX_EVENT_BYTES`]. The same for both forms of the
    /// wrap: a seal that fits neither is not sent, and one that fits is
    /// never refused for the form it takes.
    #[error("gift wrap: a seal of {0} bytes does not fit the event of a wrap")]
    TooLong(usize),
    /// A key does not read, the random source failed, the text is empty.
    #[error("gift wrap: {0}")]
    Failed(String),
    /// The relays have not said whether the receiver has a key record
    /// ([`PqKeyring::seal_key_by_word`]): nothing is sealed now, and the
    /// sender tries again once they have. What is inside is the code the
    /// messenger refuses a message with (`pq_peer_key_unknown`,
    /// `pq_own_key_unknown`), for the page of the caller.
    #[error("{0}")]
    NoWord(String),
}

fn sealing(e: impl std::fmt::Display) -> SealError {
    SealError::Failed(e.to_string())
}

/// Whether the `content` of a wrap is framed as the hybrid form (its first
/// byte and its length; no key is needed, nothing is opened).
pub fn is_hybrid(content: &str) -> bool {
    veydan_pq::wrap::is_hybrid(content)
}

/// The seal of `rumor` (kind 13): the rumor under NIP-44 from `author` to
/// `receiver`, signed by `author`, dated back as NIP-59 says. The same in
/// both forms of the wrap.
pub fn seal_of(author: &Keys, receiver: &PublicKey, rumor: UnsignedEvent) -> Result<Event, SealError> {
    GiftWrapSealBuilder::new(rumor, *receiver).finalize(author).map_err(sealing)
}

/// The `content` of the outer event signed by `wrapper`: `seal` (the
/// JSON of the seal, within [`MAX_SEAL_BYTES`]) to `receiver`, hybrid when
/// `kem` (the post-quantum key of the receiver) is given, NIP-44 v2 when
/// it is not.
fn outer_content(wrapper: &Keys, receiver: &PublicKey, kem: Option<&KemPublicKey>, seal: &str) -> Result<String, SealError> {
    match kem {
        Some(kem) => {
            let to = receiver.xonly().map_err(sealing)?;
            veydan_pq::wrap::seal(wrapper.secret_key(), &to, kem, seal).map_err(sealing)
        }
        None => nip44::encrypt(wrapper.secret_key(), receiver, seal, nip44::Version::V2).map_err(sealing),
    }
}

/// The outer event of a wrap: `seal` to `receiver` (and to `kem`, see
/// [`outer_content`]) as an event of `kind` signed by `wrapper` at
/// `created_at` with exactly `tags`. For a wrap whose outside is not the
/// plain one of NIP-59: a kept one-time key, the real time, another kind
/// («typing», which stays NIP-44: pass no key).
///
/// The one place the size of a wrap is held: an event over
/// [`MAX_EVENT_BYTES`] is [`SealError::TooLong`], with a key of the
/// receiver or without. A seal over [`MAX_SEAL_BYTES`] is such an event
/// whatever its form, and is refused before anything is sealed.
pub fn outer(
    wrapper: &Keys,
    receiver: &PublicKey,
    kem: Option<&KemPublicKey>,
    seal: &Event,
    kind: Kind,
    tags: Vec<Tag>,
    created_at: Timestamp,
) -> Result<Event, SealError> {
    let seal = seal.as_json();
    if seal.len() > MAX_SEAL_BYTES {
        return Err(SealError::TooLong(seal.len()));
    }
    let content = outer_content(wrapper, receiver, kem, &seal)?;
    let event = EventBuilder::new(kind, content).tags(tags).custom_created_at(created_at).finalize(wrapper).map_err(sealing)?;
    // The rule itself, on the event as a relay weighs it. A seal within
    // its bound leaves some 20 KB for the rest of the event, so only tags
    // nobody writes today could bring a wrap here.
    if event.as_json().len() > MAX_EVENT_BYTES {
        return Err(SealError::TooLong(seal.len()));
    }
    Ok(event)
}

/// The gift wrap of `rumor` from `author` to `receiver`, as NIP-59 makes
/// it: the seal by `author`, the outside by a fresh one-time key, dated
/// back by a random time, tagged with `extra_tags` and then `p` the
/// receiver. Hybrid when `kem` is given, NIP-44 when it is not.
pub fn gift_wrap(
    author: &Keys,
    receiver: &PublicKey,
    kem: Option<&KemPublicKey>,
    rumor: UnsignedEvent,
    extra_tags: Vec<Tag>,
) -> Result<Event, SealError> {
    let seal = seal_of(author, receiver, rumor)?;
    let mut tags = extra_tags;
    tags.push(Tag::public_key(*receiver));
    outer(&Keys::generate(), receiver, kem, &seal, Kind::GiftWrap, tags, tweaked_now()?)
}

/// Now, moved back by a random time within two days.
fn tweaked_now() -> Result<Timestamp, SealError> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(sealing)?;
    let back = u64::from_le_bytes(random) % TWEAK_SECS;
    Ok(Timestamp::from_secs(Timestamp::now().as_secs().saturating_sub(back)))
}

/// Why a wrap gave nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unopened {
    /// A hybrid wrap this device cannot open now: it holds no post-quantum
    /// key, or the one it holds does not open it (a wrap sealed to the key
    /// of another generation; a wrap that is not what it looks like — the
    /// two cannot be told apart). To be kept and tried again when the
    /// secret of the account changes.
    Sealed,
    /// Not a wrap of the kind asked, a signature that does not hold, a
    /// content these keys do not open, a seal or a rumor that does not
    /// read. Nothing will ever open it.
    Refused(&'static str),
}

impl std::fmt::Display for Unopened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sealed => f.write_str("a hybrid wrap that waits for the post-quantum secret"),
            Self::Refused(why) => f.write_str(why),
        }
    }
}

/// An opened wrap.
#[derive(Clone, Debug)]
pub struct Opened {
    /// The signer of the seal, who is the author of the rumor.
    pub sender: PublicKey,
    pub rumor: UnsignedEvent,
    /// The outer layer was the hybrid one.
    pub hybrid: bool,
    /// The hybrid layer opened with a key of a secret this device held
    /// before (`Held::earlier`), not with its current one (decision D21
    /// of internal/pq-plan.md). Nothing is refused for it: the ingress
    /// counts it (`pq.opened_earlier`), a sign that somebody still seals
    /// to a key replaced here.
    pub earlier: bool,
    /// For a wrap opened with a key of before: when this device replaced
    /// that key (`Held::with_earlier_at`); `None` when it is not known.
    /// The ingress counts only a wrap whose rumor is dated after it: one
    /// sealed while the key was still the key of now and fetched late is
    /// no sign of anything (the review of task 5б, row 84).
    pub replaced_at: Option<i64>,
}

/// The post-quantum keys a wrap is opened with: the key of the secret
/// this device holds and, after it, the keys of the secrets it held
/// before (`Held::earlier`), tried in that order. `Option<&KemSecret>`
/// is one key or none (passed as it is to [`open`] and its kin);
/// [`Held::kems`] and [`Kems::of`] give all a device holds. Only for
/// opening: nothing here seals.
#[derive(Clone, Copy)]
pub struct Kems<'a> {
    current: Option<&'a KemSecret>,
    earlier: &'a [KemSecret],
    /// When each of `earlier` was replaced, where known (as long as
    /// `earlier`, or empty).
    replaced: &'a [Option<i64>],
}

impl<'a> Kems<'a> {
    /// No key: a device without the secret.
    pub const NONE: Kems<'static> = Kems { current: None, earlier: &[], replaced: &[] };

    /// Everything `held` opens with; none when nothing is held.
    pub fn of(held: Option<&'a Held>) -> Self {
        held.map_or(Kems::NONE, Held::kems)
    }

    /// The keys in the order they are tried.
    pub fn iter(&self) -> impl Iterator<Item = &'a KemSecret> {
        self.current.into_iter().chain(self.earlier.iter())
    }

    pub fn is_empty(&self) -> bool {
        self.current.is_none() && self.earlier.is_empty()
    }
}

impl<'a> From<Option<&'a KemSecret>> for Kems<'a> {
    fn from(kem: Option<&'a KemSecret>) -> Self {
        Kems { current: kem, earlier: &[], replaced: &[] }
    }
}

/// How the outer layer of a wrap opened.
#[derive(Clone, Copy)]
struct Layer {
    hybrid: bool,
    /// With a key of `Kems::earlier`.
    earlier: bool,
    /// When that key was replaced, where known.
    replaced_at: Option<i64>,
}

/// The JSON of the seal a wrap holds: the outer layer alone, opened with
/// `keys` and, for a hybrid content, with the first of `kems` that opens
/// it. One answer when none does, whichever were tried. The signature of
/// the outer event is the caller's to check.
fn outer_plain(keys: &Keys, kems: Kems<'_>, event: &Event) -> Result<(String, Layer), Unopened> {
    if is_hybrid(&event.content) {
        if kems.is_empty() {
            return Err(Unopened::Sealed);
        }
        let wrapper = event.pubkey.xonly().map_err(|_| Unopened::Refused("the key of the wrap does not read"))?;
        let current = usize::from(kems.current.is_some());
        for (i, kem) in kems.iter().enumerate() {
            if let Ok(seal) = veydan_pq::wrap::open(keys.secret_key(), kem, &wrapper, &event.content) {
                let replaced_at = i.checked_sub(current).and_then(|k| kems.replaced.get(k).copied().flatten());
                return Ok((seal, Layer { hybrid: true, earlier: i >= current, replaced_at }));
            }
        }
        return Err(Unopened::Sealed);
    }
    nip44::decrypt(keys.secret_key(), &event.pubkey, &event.content)
        .map(|seal| (seal, Layer { hybrid: false, earlier: false, replaced_at: None }))
        .map_err(|_| Unopened::Refused("the wrap does not open with these keys"))
}

/// The signed seal of the gift wrap `event` (kind 1059) to `keys`, the
/// outer layer opened and nothing more: what the proof of a report is made
/// of (`messenger_evidence::dm_proof_of_seal`).
pub fn open_outer<'a>(keys: &Keys, kem: impl Into<Kems<'a>>, event: &Event) -> Result<Event, Unopened> {
    open_seal(keys, kem.into(), event, KIND_GIFT_WRAP).map(|(seal, _)| seal)
}

fn open_seal(keys: &Keys, kem: Kems<'_>, event: &Event, kind: u16) -> Result<(Event, Layer), Unopened> {
    if event.kind.as_u16() != kind {
        return Err(Unopened::Refused("not a wrap of this kind"));
    }
    event.verify().map_err(|_| Unopened::Refused("the signature of the wrap does not hold"))?;
    let (seal, layer) = outer_plain(keys, kem, event)?;
    let seal = Event::from_json(seal).map_err(|_| Unopened::Refused("the seal is not an event"))?;
    if seal.kind != Kind::Seal {
        return Err(Unopened::Refused("not a seal"));
    }
    seal.verify().map_err(|_| Unopened::Refused("the signature of the seal does not hold"))?;
    Ok((seal, layer))
}

/// Opens the gift wrap `event` (kind 1059) to `keys`: the outer signature,
/// the outer layer in either form (`kem`: the post-quantum keys of this
/// device, [`Kems`] — one `Option<&KemSecret>`, or all a device holds),
/// the seal a signed kind 13, the rumor under
/// NIP-44 from the seal's signer, the rumor's author that signer.
pub fn open<'a>(keys: &Keys, kem: impl Into<Kems<'a>>, event: &Event) -> Result<Opened, Unopened> {
    open_kind(keys, kem, event, KIND_GIFT_WRAP)
}

/// [`open`] for a wrap under another kind («typing», kind 21059).
pub fn open_kind<'a>(keys: &Keys, kem: impl Into<Kems<'a>>, event: &Event, kind: u16) -> Result<Opened, Unopened> {
    let (seal, layer) = open_seal(keys, kem.into(), event, kind)?;
    let rumor = nip44::decrypt(keys.secret_key(), &seal.pubkey, &seal.content)
        .map_err(|_| Unopened::Refused("the seal does not open with these keys"))?;
    let rumor = UnsignedEvent::from_json(rumor).map_err(|_| Unopened::Refused("the rumor is not an event"))?;
    if rumor.pubkey != seal.pubkey {
        return Err(Unopened::Refused("rumor author does not match seal signer"));
    }
    Ok(Opened { sender: seal.pubkey, rumor, hybrid: layer.hybrid, earlier: layer.earlier, replaced_at: layer.replaced_at })
}

/// The post-quantum keys a device opens wraps with, and what names them.
pub struct Held {
    /// The key of the secret of the account as this device holds it: the
    /// one its record names when the device is ready.
    pub kem: KemSecret,
    /// The keys of the secrets that one replaced on this device, the
    /// latest first (`IdentityService::pq_earlier`, decision D21): tried
    /// after `kem` when a wrap does not open with it, and used for
    /// nothing else.
    pub earlier: Vec<KemSecret>,
    /// When each of `earlier` was replaced here, where known.
    pub replaced_at: Vec<Option<i64>>,
    /// What names everything held: for each key the generation of its
    /// secret and a hash of its public key, `kem` first (`3:ab…`, then
    /// `+2:cd…` for each earlier one). A wrap that these keys did not
    /// open is not tried with them again; any change of the set is
    /// another name.
    pub tag: String,
}

fn tag_of(kem: &KemSecret, generation: u32) -> String {
    let hash = Sha256::digest(kem.public_key().as_bytes());
    format!("{generation}:{}", hex::encode(&hash[..8]))
}

impl Held {
    pub fn new(kem: KemSecret, generation: u32) -> Self {
        Self::with_earlier(kem, generation, Vec::new())
    }

    /// `kem` of `generation` and, to open with after it, `earlier`: the
    /// keys of the secrets it replaced with their generations, the latest
    /// first.
    pub fn with_earlier(kem: KemSecret, generation: u32, earlier: Vec<(KemSecret, u32)>) -> Self {
        Self::with_earlier_at(kem, generation, earlier.into_iter().map(|(kem, generation)| (kem, generation, None)).collect())
    }

    /// [`Self::with_earlier`], each earlier key with when it was replaced
    /// here (unix seconds; `None`: not known): what tells a wrap sealed to
    /// it after it was replaced from one sealed before ([`Opened::replaced_at`]).
    pub fn with_earlier_at(kem: KemSecret, generation: u32, earlier: Vec<(KemSecret, u32, Option<i64>)>) -> Self {
        let mut tag = tag_of(&kem, generation);
        for (kem, generation, _) in &earlier {
            tag.push('+');
            tag.push_str(&tag_of(kem, *generation));
        }
        let replaced_at = earlier.iter().map(|(_, _, at)| *at).collect();
        Self { kem, earlier: earlier.into_iter().map(|(kem, _, _)| kem).collect(), replaced_at, tag }
    }

    /// Everything this device opens with, the key of now first.
    pub fn kems(&self) -> Kems<'_> {
        Kems { current: Some(&self.kem), earlier: &self.earlier, replaced: &self.replaced_at }
    }
}

/// The post-quantum key of this device, shared by whoever opens wraps (the
/// ingress of a session) and set by whoever watches the secret of the
/// account (the runtime, when `identity.pq` appears, changes or goes).
/// Empty: a device without the secret, which keeps hybrid wraps for later.
#[derive(Clone, Default)]
pub struct PqSlot(Arc<RwLock<Option<Arc<Held>>>>);

impl PqSlot {
    /// The key to open with from now on (`None`: the device holds none).
    pub fn set(&self, held: Option<Held>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = held.map(Arc::new);
    }

    pub fn get(&self) -> Option<Arc<Held>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// What names the key held, `None` without one.
    pub fn tag(&self) -> Option<String> {
        self.get().map(|h| h.tag.clone())
    }
}

/// What [`PqKeyring::seal_key`] answers, later.
pub type KeyFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<KemPublicKey>, SealError>> + Send + 'a>>;

/// The post-quantum keys of the messenger lent to whoever builds and
/// opens gift wraps outside it as the same person: the notes of the
/// channels of communities (internal/pq-plan.md, task 6). The messenger
/// owns the cache of keys (`msg_pq_keys`), its ratchet and the secret of
/// the account; the borrower keeps no second copy and asks here for every
/// wrap it builds, as the messenger's own builders ask
/// `messenger_dm::PqDirectory`.
pub trait PqKeyring: Send + Sync {
    /// The key to seal a wrap to `whom` with: `Some` — the hybrid form and
    /// nothing else, a seal that fails is the failure of the send
    /// (decision D4); `None` — no key is known, NIP-44 (decision D5);
    /// `Err` — the answer could not be read, nothing is sealed. `whom` the
    /// account at work is the key of my own account (my copies, the notes
    /// to my devices; decision D23). `wait`: when nothing is held, the
    /// relays may be asked first, a few seconds at most (`Ask::Wait` of the
    /// messenger); otherwise what is held, at once, the question behind it.
    fn seal_key<'a>(&'a self, whom: &'a PublicKey, wait: bool) -> KeyFuture<'a>;

    /// [`Self::seal_key`] for a wrap that must not leave under NIP-44
    /// because a relay was silent (every note of a channel to somebody
    /// and to my own devices: the keys of a channel, the secret of its
    /// link, the state of its keeper, the words a person typed): `Some` —
    /// the hybrid form; `None` — NIP-44, only when the relays said that
    /// `whom` has no key record (the rule of the messenger,
    /// `messenger_dm::PqDirectory::no_record`; of my own account, said in
    /// this session); with neither a key nor that word
    /// [`SealError::NoWord`], nothing is sealed and the sender tries
    /// again later. The relays may be asked first, as with `wait`. No
    /// default on purpose: a keyring that lends the keys of another
    /// passes the question on as it is, and one with no relays to hear
    /// says so itself.
    fn seal_key_by_word<'a>(&'a self, whom: &'a PublicKey) -> KeyFuture<'a>;

    /// The keys this device opens hybrid wraps with now (the secret of the
    /// account and the earlier ones, decision D21); `None`: it holds none,
    /// and a hybrid wrap to it waits.
    fn held(&self) -> Option<Arc<Held>>;
}

#[cfg(test)]
mod tests;
