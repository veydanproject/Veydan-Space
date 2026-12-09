// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Linking a new device (`internal/cloud-recovery.md` §6): the inner wrap of
//! the nsec that the old device sends to the temporary key T of the new
//! one. The outer wrap (NIP-44 to T in a gift wrap) belongs to the
//! messenger; this crate makes and opens the inner one.
//!
//! ```text
//! code    = 8 words of the English BIP-39 list, 88 bits, no checksum
//! salt    = sha256(T.pub)[..16]
//! key     = Argon2id(password = canonical code, salt, production params)
//! aad     = "veydan-device-link/<v>" ‖ T.pub
//! blob    = v(1) ‖ nonce(24) ‖ XChaCha20-Poly1305(key, nonce, aad, cbor(payload))
//!
//! v 1: payload = { v: 1, npub, nsec, created_at, sync }
//! v 2: payload = { v: 2, kind: "account", npub, nsec, created_at, sync, pq }
//!              | { v: 2, kind: "confirm", npub, created_at, pq: { gen, pqs } }
//!
//! sync = null | { vault_id, vmk, storage[, access] }
//! pq   = null | { gen, pqs }
//! ```
//!
//! The code is the key as well as the rendezvous: a T published under a
//! guessed `d` tag receives a blob it cannot open. The 4-word fingerprint
//! of T, the first 44 bits of sha256(T.pub), is what both screens show
//! for the person to compare.
//!
//! The event of the code names a one-time post-quantum key beside T, and
//! the outer wrap is sealed to it. That key is bound to the code by a
//! proof in the same event ([`offer_mac`]):
//!
//! ```text
//! k_offer = HKDF-SHA256(ikm = key, salt = none, info = "veydan-device-link/offer-mac/1")
//! mac     = HMAC-SHA256(k_offer, T.pub ‖ len(for) as one byte ‖ for ‖ kem key)
//! ```
//!
//! `key` is the Argon2id output above, so the proof is made and checked
//! only by somebody who knows the eight words, and for this T alone (T is
//! in the salt and in the message). The fingerprint is 44 bits compared by
//! eye: a T′ ground to the same four words inside the ten minutes would
//! otherwise bring its own post-quantum key and leave the code as the
//! only layer over the blob. `d = sha256(code)` is public and is never
//! the key of anything.
//!
//! Version 2 (`internal/pq-plan.md` §3) carries the post-quantum secret of
//! the account, in one of two payloads the reader tells apart by `kind`
//! and by nothing it has to guess. `account` is the link of version 1 with
//! the secret beside the nsec, for a device that has no account. `confirm`
//! is for a device that already holds the nsec of this very account and
//! lacks the secret alone: it carries neither the nsec nor the vault, so
//! what crosses the relays under an 88-bit code is the one secret the
//! device does not have, and a reader that is given it cannot make an
//! account of it ([`ConfirmLink`] has no nsec to import).
//!
//! [`seal`], [`open`] and [`LinkPayload`] are version 1 as it was written
//! first and read nothing else: a version 2 blob is
//! `DeviceLinkError::Version(2)` to them, before any key is derived.
//! [`seal_v2`] writes version 2, [`open_any`] reads both. The sender writes
//! version 1 for a new device it does not know to read version 2
//! ([`AccountLink::to_v1`]): that device gets the account without the
//! secret.

use bip39::Language;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::cbor::{Decoder, Encoder, Malformed, MapReader};
use crate::escrow::{decode_sync, encode_sync, SyncKeys};
use crate::kdf::{self, KdfError, KdfParams, KEY_LEN, NONCE_LEN, SALT_LEN, TAG_LEN};
use crate::pq::{decode_pq, decode_pq_map, encode_pq, encode_pq_map, PqSecret};
use crate::rk;

pub const CODE_WORDS: usize = 8;
pub const FINGERPRINT_WORDS: usize = 4;
pub const LINK_VERSION: u8 = 1;
pub const LINK_AAD: &[u8] = b"veydan-device-link/1";
/// Version 2: the post-quantum secret of the account travels too.
pub const LINK_VERSION_2: u8 = 2;
pub const LINK_AAD_2: &[u8] = b"veydan-device-link/2";
/// `kind` of a version 2 payload: the whole account, for a device that has
/// none.
pub const KIND_ACCOUNT: &str = "account";
/// `kind` of a version 2 payload: the post-quantum secret alone, for a
/// device that is this account already.
pub const KIND_CONFIRM: &str = "confirm";
/// `veydan://link/<hex T.pub>/<words joined by ->`.
pub const LINK_URI_PREFIX: &str = "veydan://link/";
/// The HKDF `info` of the key of the proof a code event carries
/// ([`offer_mac`]); the salt is absent.
pub const OFFER_MAC_INFO: &[u8] = b"veydan-device-link/offer-mac/1";
/// The proof of a code event: HMAC-SHA256, whole.
pub const OFFER_MAC_LEN: usize = 32;
const BLOB_MIN_LEN: usize = 1 + NONCE_LEN + TAG_LEN;
const BITS_PER_WORD: usize = 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DeviceLinkError {
    #[error("a link code is 8 words, not {0}")]
    WordCount(usize),
    #[error("word {0} is not in the list")]
    UnknownWord(usize),
    #[error("the link uri is malformed")]
    Uri,
    #[error("the link blob is malformed")]
    Format,
    #[error("link blob version {0} is not supported")]
    Version(u8),
    #[error("the blob does not open with this code and key")]
    Decrypt,
    #[error("the nsec of the blob does not give its npub")]
    Identity,
    #[error("kdf failed")]
    Kdf,
    #[error("the system random source failed")]
    Random,
}

impl From<Malformed> for DeviceLinkError {
    fn from(_: Malformed) -> Self {
        DeviceLinkError::Format
    }
}

impl From<KdfError> for DeviceLinkError {
    fn from(e: KdfError) -> Self {
        match e {
            KdfError::Decrypt => DeviceLinkError::Decrypt,
            KdfError::Random => DeviceLinkError::Random,
            KdfError::Params | KdfError::Kdf | KdfError::Encrypt => DeviceLinkError::Kdf,
        }
    }
}

/// The code of 8 words in its canonical form: lower case, one space
/// between the words.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct LinkCode(String);

impl std::fmt::Debug for LinkCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LinkCode")
    }
}

impl LinkCode {
    /// 8 words from the system random source: 88 bits.
    pub fn generate() -> Result<Self, DeviceLinkError> {
        let mut raw = Zeroizing::new([0u8; 11]);
        kdf::random(raw.as_mut_slice()).map_err(|_| DeviceLinkError::Random)?;
        Ok(Self(words_of_bits(&raw[..], CODE_WORDS).join(" ")))
    }

    /// As a person typed or scanned it: any case, any whitespace.
    pub fn parse(text: &str) -> Result<Self, DeviceLinkError> {
        let normalized = rk::normalize_words(text);
        let words: Vec<&str> = normalized.split(' ').filter(|w| !w.is_empty()).collect();
        if words.len() != CODE_WORDS {
            return Err(DeviceLinkError::WordCount(words.len()));
        }
        for (i, w) in words.iter().enumerate() {
            if Language::English.find_word(w).is_none() {
                return Err(DeviceLinkError::UnknownWord(i));
            }
        }
        Ok(Self(words.join(" ")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn words(&self) -> Vec<&str> {
        self.0.split(' ').collect()
    }

    /// `sha256(canonical code)`: the `d` tag of the kind 30078 event the
    /// new device publishes when there is no camera.
    pub fn digest(&self) -> [u8; 32] {
        Sha256::digest(self.0.as_bytes()).into()
    }

    /// The `d` tag as hex.
    pub fn d_tag(&self) -> String {
        hex::encode(self.digest())
    }
}

/// `n` words from the first `11 * n` bits of `bits`, most significant
/// first.
fn words_of_bits(bits: &[u8], n: usize) -> Vec<&'static str> {
    let list = Language::English.word_list();
    (0..n)
        .map(|w| {
            let mut v = 0usize;
            for b in 0..BITS_PER_WORD {
                let bit = w * BITS_PER_WORD + b;
                v = (v << 1) | ((bits[bit / 8] >> (7 - bit % 8)) & 1) as usize;
            }
            list[v]
        })
        .collect()
}

/// The 4 words both screens show: the first 44 bits of `sha256(T.pub)`.
pub fn fingerprint(t_pub: &[u8; 32]) -> [&'static str; 4] {
    let digest = Sha256::digest(t_pub);
    let words = words_of_bits(&digest, FINGERPRINT_WORDS);
    [words[0], words[1], words[2], words[3]]
}

/// The Argon2id salt of the wrap to T: `sha256(T.pub)[..16]`.
pub fn link_salt(t_pub: &[u8; 32]) -> [u8; SALT_LEN] {
    let digest = Sha256::digest(t_pub);
    let mut out = [0u8; SALT_LEN];
    out.copy_from_slice(&digest[..SALT_LEN]);
    out
}

/// The content of the QR code.
pub fn link_uri(t_pub: &[u8; 32], code: &LinkCode) -> String {
    format!(
        "{LINK_URI_PREFIX}{}/{}",
        hex::encode(t_pub),
        code.as_str().replace(' ', "-")
    )
}

pub fn parse_link_uri(uri: &str) -> Result<([u8; 32], LinkCode), DeviceLinkError> {
    let rest = uri
        .strip_prefix(LINK_URI_PREFIX)
        .ok_or(DeviceLinkError::Uri)?;
    let (pub_hex, words) = rest.split_once('/').ok_or(DeviceLinkError::Uri)?;
    let t_pub: [u8; 32] = hex::decode(pub_hex)
        .map_err(|_| DeviceLinkError::Uri)?
        .try_into()
        .map_err(|_| DeviceLinkError::Uri)?;
    // The joined words are the password of the wrap: erased with the rest.
    let joined = Zeroizing::new(words.replace('-', " "));
    let code = LinkCode::parse(&joined)?;
    Ok((t_pub, code))
}

/// What the old device hands over.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct LinkPayload {
    pub npub: [u8; 32],
    pub nsec: [u8; 32],
    /// Unix seconds.
    pub created_at: u64,
    /// The sync vault of the old device and where it lives, so that the
    /// new one sets up the same storage (`internal/messenger-wire.md` §3);
    /// `None` when the old device is bound to no vault.
    pub sync: Option<SyncKeys>,
}

impl std::fmt::Debug for LinkPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkPayload")
            .field("npub", &hex::encode(self.npub))
            .field("created_at", &self.created_at)
            .field("sync", &self.sync)
            .finish_non_exhaustive()
    }
}

impl LinkPayload {
    /// The CBOR of the payload of version 1.
    pub fn to_cbor(&self) -> Zeroizing<Vec<u8>> {
        let mut e = Encoder::new();
        e.map(5)
            .text("v")
            .uint(LINK_VERSION as u64)
            .text("npub")
            .bytes(&self.npub)
            .text("nsec")
            .bytes(&self.nsec)
            .text("created_at")
            .uint(self.created_at)
            .text("sync");
        match &self.sync {
            None => {
                e.null();
            }
            Some(sync) => encode_sync(&mut e, sync),
        }
        Zeroizing::new(e.finish())
    }

    /// The payload of version 1 and of no other.
    pub fn from_cbor(bytes: &[u8]) -> Result<Self, DeviceLinkError> {
        let mut dec = Decoder::new(bytes);
        let mut m = MapReader::open(&mut dec, 5)?;
        let v = m.key("v")?.u8()?;
        if v != LINK_VERSION {
            return Err(DeviceLinkError::Version(v));
        }
        let npub = m.key("npub")?.array::<32>()?;
        let nsec = m.key("nsec")?.array::<32>()?;
        let created_at = m.key("created_at")?.uint()?;
        let sync = decode_sync_or_null(m.key("sync")?)?;
        m.close()?;
        dec.end()?;
        Ok(LinkPayload {
            npub,
            nsec,
            created_at,
            sync,
        })
    }
}

fn encode_sync_or_null(e: &mut Encoder, sync: Option<&SyncKeys>) {
    match sync {
        None => {
            e.null();
        }
        Some(sync) => encode_sync(e, sync),
    }
}

fn decode_sync_or_null(dec: &mut Decoder<'_>) -> Result<Option<SyncKeys>, Malformed> {
    if dec.null_or_map()? {
        Ok(None)
    } else {
        decode_sync(dec).map(Some)
    }
}

/// Version 2, `kind` = `account`: what version 1 hands over and the
/// post-quantum secret of the account, `None` while the account has none.
/// For a device that has no account.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct AccountLink {
    pub npub: [u8; 32],
    pub nsec: [u8; 32],
    /// Unix seconds.
    pub created_at: u64,
    /// As in [`LinkPayload`].
    pub sync: Option<SyncKeys>,
    pub pq: Option<PqSecret>,
}

impl std::fmt::Debug for AccountLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountLink")
            .field("npub", &hex::encode(self.npub))
            .field("created_at", &self.created_at)
            .field("sync", &self.sync)
            .field("pq", &self.pq)
            .finish_non_exhaustive()
    }
}

impl AccountLink {
    /// The same account as a payload of version 1, for a new device that
    /// reads nothing later: the post-quantum secret does not travel, and
    /// that device stays without it.
    pub fn to_v1(&self) -> LinkPayload {
        LinkPayload {
            npub: self.npub,
            nsec: self.nsec,
            created_at: self.created_at,
            sync: self.sync.clone(),
        }
    }
}

/// Version 2, `kind` = `confirm`: the post-quantum secret of the account
/// `npub` and nothing else. For a device that already holds the nsec of
/// this account; there is no nsec here to check the npub against, so the
/// receiver compares it with its own.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct ConfirmLink {
    pub npub: [u8; 32],
    /// Unix seconds.
    pub created_at: u64,
    pub pq: PqSecret,
}

impl std::fmt::Debug for ConfirmLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfirmLink")
            .field("npub", &hex::encode(self.npub))
            .field("created_at", &self.created_at)
            .field("pq", &self.pq)
            .finish()
    }
}

/// A payload of version 2: one of its two kinds. One value lives for one
/// link and is matched at once: the keys stay inline, where their own drop
/// wipes them, rather than behind a box for the sake of the smaller kind.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkV2 {
    Account(AccountLink),
    Confirm(ConfirmLink),
}

impl LinkV2 {
    /// `kind` on the wire.
    pub fn kind(&self) -> &'static str {
        match self {
            LinkV2::Account(_) => KIND_ACCOUNT,
            LinkV2::Confirm(_) => KIND_CONFIRM,
        }
    }

    /// The account the payload is of.
    pub fn npub(&self) -> &[u8; 32] {
        match self {
            LinkV2::Account(link) => &link.npub,
            LinkV2::Confirm(link) => &link.npub,
        }
    }

    /// The CBOR of the payload: seven pairs for `account`, five for
    /// `confirm`, keys in a fixed order.
    pub fn to_cbor(&self) -> Zeroizing<Vec<u8>> {
        let mut e = Encoder::new();
        match self {
            LinkV2::Account(link) => {
                e.map(7)
                    .text("v")
                    .uint(LINK_VERSION_2 as u64)
                    .text("kind")
                    .text(KIND_ACCOUNT)
                    .text("npub")
                    .bytes(&link.npub)
                    .text("nsec")
                    .bytes(&link.nsec)
                    .text("created_at")
                    .uint(link.created_at)
                    .text("sync");
                encode_sync_or_null(&mut e, link.sync.as_ref());
                e.text("pq");
                encode_pq(&mut e, link.pq.as_ref());
            }
            LinkV2::Confirm(link) => {
                e.map(5)
                    .text("v")
                    .uint(LINK_VERSION_2 as u64)
                    .text("kind")
                    .text(KIND_CONFIRM)
                    .text("npub")
                    .bytes(&link.npub)
                    .text("created_at")
                    .uint(link.created_at)
                    .text("pq");
                encode_pq_map(&mut e, &link.pq);
            }
        }
        Zeroizing::new(e.finish())
    }

    /// A payload of version 2 and of no other: the number of pairs is the
    /// one of its `kind`, and a `kind` this version does not know is
    /// malformed.
    pub fn from_cbor(bytes: &[u8]) -> Result<Self, DeviceLinkError> {
        let mut dec = Decoder::new(bytes);
        let mut m = MapReader::open_between(&mut dec, 5, 7)?;
        let v = m.key("v")?.u8()?;
        if v != LINK_VERSION_2 {
            return Err(DeviceLinkError::Version(v));
        }
        let kind = m.key("kind")?.text()?;
        let link = match (kind, m.remaining()) {
            (KIND_ACCOUNT, 5) => {
                let npub = m.key("npub")?.array::<32>()?;
                let nsec = m.key("nsec")?.array::<32>()?;
                let created_at = m.key("created_at")?.uint()?;
                let sync = decode_sync_or_null(m.key("sync")?)?;
                let pq = decode_pq(m.key("pq")?)?;
                LinkV2::Account(AccountLink {
                    npub,
                    nsec,
                    created_at,
                    sync,
                    pq,
                })
            }
            (KIND_CONFIRM, 3) => {
                let npub = m.key("npub")?.array::<32>()?;
                let created_at = m.key("created_at")?.uint()?;
                let pq = decode_pq_map(m.key("pq")?)?;
                LinkV2::Confirm(ConfirmLink {
                    npub,
                    created_at,
                    pq,
                })
            }
            _ => return Err(DeviceLinkError::Format),
        };
        m.close()?;
        dec.end()?;
        Ok(link)
    }
}

/// What [`open_any`] found, by the version of the blob. Version 1 has no
/// place for the post-quantum secret: whether the account has one is not
/// known from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    V1(LinkPayload),
    V2(LinkV2),
}

impl Opened {
    pub fn version(&self) -> u8 {
        match self {
            Opened::V1(_) => LINK_VERSION,
            Opened::V2(_) => LINK_VERSION_2,
        }
    }

    /// The account the blob is of.
    pub fn npub(&self) -> &[u8; 32] {
        match self {
            Opened::V1(payload) => &payload.npub,
            Opened::V2(link) => link.npub(),
        }
    }
}

/// The label of a version and T: 20 and 32 bytes.
fn aad_of(label: &[u8], t_pub: &[u8; 32]) -> [u8; 52] {
    let mut out = [0u8; 52];
    out[..20].copy_from_slice(label);
    out[20..].copy_from_slice(t_pub);
    out
}

fn key_for(
    code: &LinkCode,
    t_pub: &[u8; 32],
    params: &KdfParams,
) -> Result<Zeroizing<[u8; KEY_LEN]>, DeviceLinkError> {
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    kdf::argon2id(
        code.as_str().as_bytes(),
        &link_salt(t_pub),
        params,
        key.as_mut_slice(),
    )?;
    Ok(key)
}

/// The proof that the code event of T was written by a device that knows
/// the code: over T, what the device waits for (`purpose`: `account` or
/// `confirm`, as the event's `for` says it) and the bytes of the one-time
/// post-quantum key the event names, under a key derived from the key of
/// the inner wrap by a label of its own. Production parameters.
///
/// The device that shows the code writes it into the event; the device
/// that sends refuses an event that names a key without it or with
/// another ([`offer_mac_matches`]), whether T came from the event (typed
/// words) or from a scanned link.
pub fn offer_mac(
    code: &LinkCode,
    t_pub: &[u8; 32],
    kem_key: &[u8],
    purpose: &str,
) -> Result<[u8; OFFER_MAC_LEN], DeviceLinkError> {
    offer_mac_with(code, t_pub, kem_key, purpose, &KdfParams::production())
}

/// [`offer_mac`] with the parameters given: both sides use the production
/// ones, and the tests of a flow smaller ones.
pub fn offer_mac_with(
    code: &LinkCode,
    t_pub: &[u8; 32],
    kem_key: &[u8],
    purpose: &str,
    params: &KdfParams,
) -> Result<[u8; OFFER_MAC_LEN], DeviceLinkError> {
    // One byte of length: the two purposes there are have seven letters.
    let purpose_len = u8::try_from(purpose.len()).map_err(|_| DeviceLinkError::Format)?;
    if purpose.is_empty() || kem_key.is_empty() {
        return Err(DeviceLinkError::Format);
    }
    let key = key_for(code, t_pub, params)?;
    // Salt absent: RFC 5869 reads it as zeros, and so does HMAC an empty key.
    let k_offer = rk::hkdf(key.as_slice(), &[], OFFER_MAC_INFO);
    let mut mac = Hmac::<Sha256>::new_from_slice(k_offer.as_slice()).map_err(|_| DeviceLinkError::Kdf)?;
    mac.update(t_pub);
    mac.update(&[purpose_len]);
    mac.update(purpose.as_bytes());
    mac.update(kem_key);
    let mut out = [0u8; OFFER_MAC_LEN];
    out.copy_from_slice(&mac.finalize().into_bytes());
    Ok(out)
}

/// Whether the proof an event carries is the one computed, in constant
/// time; anything of another length is not.
pub fn offer_mac_matches(computed: &[u8; OFFER_MAC_LEN], carried: &[u8]) -> bool {
    carried.len() == OFFER_MAC_LEN && bool::from(computed.as_slice().ct_eq(carried))
}

/// The inner wrap of the payload for T as version 1, with the production
/// parameters and a fresh nonce.
pub fn seal(
    code: &LinkCode,
    t_pub: &[u8; 32],
    payload: &LinkPayload,
) -> Result<Vec<u8>, DeviceLinkError> {
    let nonce = kdf::random_array()?;
    seal_with(code, t_pub, payload, &KdfParams::production(), nonce)
}

/// `seal` with the parameters and the nonce given: for test vectors. The
/// parameters are not written into the blob; both sides use the
/// production ones.
pub fn seal_with(
    code: &LinkCode,
    t_pub: &[u8; 32],
    payload: &LinkPayload,
    params: &KdfParams,
    nonce: [u8; NONCE_LEN],
) -> Result<Vec<u8>, DeviceLinkError> {
    seal_plaintext(
        code,
        t_pub,
        LINK_VERSION,
        LINK_AAD,
        &payload.to_cbor(),
        params,
        nonce,
    )
}

/// The inner wrap of a version 2 payload for T, with the production
/// parameters and a fresh nonce. A new device of a version of the app from
/// before version 2 does not open it: the caller writes version 1 for a
/// device it does not know to read this one ([`AccountLink::to_v1`]).
pub fn seal_v2(
    code: &LinkCode,
    t_pub: &[u8; 32],
    link: &LinkV2,
) -> Result<Vec<u8>, DeviceLinkError> {
    seal_v2_with(code, t_pub, link, &KdfParams::production())
}

/// `seal_v2` with the parameters given and a fresh nonce: both sides use
/// the production ones, and the tests of a flow smaller ones.
pub fn seal_v2_with(
    code: &LinkCode,
    t_pub: &[u8; 32],
    link: &LinkV2,
    params: &KdfParams,
) -> Result<Vec<u8>, DeviceLinkError> {
    let nonce = kdf::random_array()?;
    seal_v2_at(code, t_pub, link, params, nonce)
}

/// `seal_v2_with` with the nonce given. Not a function of the crate's
/// interface: a nonce is never the caller's to choose, and the test
/// vectors are made and checked inside the crate.
pub(crate) fn seal_v2_at(
    code: &LinkCode,
    t_pub: &[u8; 32],
    link: &LinkV2,
    params: &KdfParams,
    nonce: [u8; NONCE_LEN],
) -> Result<Vec<u8>, DeviceLinkError> {
    seal_plaintext(
        code,
        t_pub,
        LINK_VERSION_2,
        LINK_AAD_2,
        &link.to_cbor(),
        params,
        nonce,
    )
}

/// The blob of `version`: its byte, the nonce and the plaintext under the
/// label of that version.
fn seal_plaintext(
    code: &LinkCode,
    t_pub: &[u8; 32],
    version: u8,
    label: &[u8],
    plaintext: &[u8],
    params: &KdfParams,
    nonce: [u8; NONCE_LEN],
) -> Result<Vec<u8>, DeviceLinkError> {
    let key = key_for(code, t_pub, params)?;
    let body = kdf::seal(&key, &nonce, &aad_of(label, t_pub), plaintext)?;
    let mut out = Vec::with_capacity(1 + NONCE_LEN + body.len());
    out.push(version);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&body);
    Ok(out)
}

/// Opens the inner wrap of version 1 with the code and T, production
/// parameters. A blob of another version is `Version`, and no key is
/// derived for it.
pub fn open(
    code: &LinkCode,
    t_pub: &[u8; 32],
    blob: &[u8],
) -> Result<LinkPayload, DeviceLinkError> {
    open_with(code, t_pub, blob, &KdfParams::production())
}

pub fn open_with(
    code: &LinkCode,
    t_pub: &[u8; 32],
    blob: &[u8],
    params: &KdfParams,
) -> Result<LinkPayload, DeviceLinkError> {
    if blob.len() < BLOB_MIN_LEN {
        return Err(DeviceLinkError::Format);
    }
    if blob[0] != LINK_VERSION {
        return Err(DeviceLinkError::Version(blob[0]));
    }
    let plaintext = open_body(code, t_pub, LINK_AAD, blob, params)?;
    let payload = LinkPayload::from_cbor(&plaintext)?;
    check_identity(&payload.npub, &payload.nsec)?;
    Ok(payload)
}

/// Opens the inner wrap of version 1 or 2 with the code and T, production
/// parameters, and says which it was. The first byte of the blob chooses
/// the label of the AAD and the shape of the payload, and the payload must
/// name the same version: the bytes of one version never open as the
/// other. The npub of an `account` is the one its nsec gives; a `confirm`
/// has no nsec, and its npub is the caller's to compare with its own.
pub fn open_any(
    code: &LinkCode,
    t_pub: &[u8; 32],
    blob: &[u8],
) -> Result<Opened, DeviceLinkError> {
    open_any_with(code, t_pub, blob, &KdfParams::production())
}

pub fn open_any_with(
    code: &LinkCode,
    t_pub: &[u8; 32],
    blob: &[u8],
    params: &KdfParams,
) -> Result<Opened, DeviceLinkError> {
    if blob.len() < BLOB_MIN_LEN {
        return Err(DeviceLinkError::Format);
    }
    match blob[0] {
        LINK_VERSION => {
            let plaintext = open_body(code, t_pub, LINK_AAD, blob, params)?;
            let payload = LinkPayload::from_cbor(&plaintext)?;
            check_identity(&payload.npub, &payload.nsec)?;
            Ok(Opened::V1(payload))
        }
        LINK_VERSION_2 => {
            let plaintext = open_body(code, t_pub, LINK_AAD_2, blob, params)?;
            let link = LinkV2::from_cbor(&plaintext)?;
            if let LinkV2::Account(account) = &link {
                check_identity(&account.npub, &account.nsec)?;
            }
            Ok(Opened::V2(link))
        }
        other => Err(DeviceLinkError::Version(other)),
    }
}

/// The plaintext of a blob whose length and version byte were checked,
/// under the key of the code and the label of that version.
fn open_body(
    code: &LinkCode,
    t_pub: &[u8; 32],
    label: &[u8],
    blob: &[u8],
    params: &KdfParams,
) -> Result<Zeroizing<Vec<u8>>, DeviceLinkError> {
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&blob[1..1 + NONCE_LEN]);
    let key = key_for(code, t_pub, params)?;
    Ok(kdf::open(
        &key,
        &nonce,
        &aad_of(label, t_pub),
        &blob[1 + NONCE_LEN..],
    )?)
}

/// The npub of a payload is the one its nsec gives.
fn check_identity(npub: &[u8; 32], nsec: &[u8; 32]) -> Result<(), DeviceLinkError> {
    match rk::npub_of(nsec) {
        Some(of_nsec) if of_nsec == *npub => Ok(()),
        _ => Err(DeviceLinkError::Identity),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NSEC: [u8; 32] = [0x42; 32];
    const T_PUB: [u8; 32] = [0xab; 32];
    const FAST: KdfParams = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };

    fn payload(sync: bool) -> LinkPayload {
        LinkPayload {
            npub: rk::npub_of(&NSEC).unwrap(),
            nsec: NSEC,
            created_at: 1_791_000_000,
            sync: sync.then(|| SyncKeys::cloud("3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c", [0x77; 32])),
        }
    }

    #[test]
    fn code_generate_parse_roundtrip() {
        let code = LinkCode::generate().unwrap();
        assert_eq!(code.words().len(), 8);
        assert!(code
            .words()
            .iter()
            .all(|w| Language::English.find_word(w).is_some()));
        let typed = format!(" {} ", code.as_str().to_uppercase().replace(' ', "  "));
        assert_eq!(LinkCode::parse(&typed).unwrap(), code);
        assert_ne!(LinkCode::generate().unwrap(), code);
        assert_eq!(format!("{code:?}"), "LinkCode");
        assert_eq!(
            code.d_tag(),
            hex::encode(Sha256::digest(code.as_str().as_bytes()))
        );
    }

    #[test]
    fn code_parse_errors() {
        assert_eq!(
            LinkCode::parse("abandon about"),
            Err(DeviceLinkError::WordCount(2))
        );
        assert_eq!(
            LinkCode::parse("abandon about zoo zone zero yellow year veydan"),
            Err(DeviceLinkError::UnknownWord(7))
        );
        // No checksum: any 8 words of the list are a code.
        assert!(
            LinkCode::parse("abandon abandon abandon abandon abandon abandon abandon abandon")
                .is_ok()
        );
    }

    #[test]
    fn words_of_bits_vector() {
        // 0x00.. -> abandon; the top 11 bits 0x001 -> ability (index 1).
        let bits = [
            0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let words = words_of_bits(&bits, 2);
        assert_eq!(words, ["ability", "abandon"]);
        let all_ones = [0xffu8; 11];
        assert_eq!(words_of_bits(&all_ones, 8), ["zoo"; 8]);
    }

    #[test]
    fn fingerprint_is_the_first_44_bits() {
        let fp = fingerprint(&T_PUB);
        let digest = Sha256::digest(T_PUB);
        // sha256(32 x 0xab) = 9a2db2e2 3f15...: 10011010 00101101 10110010 11100010 00111111 0001
        assert_eq!(&digest[..4], &[0x9a, 0x2d, 0xb2, 0xe2]);
        let list = Language::English.word_list();
        // 10011010001 = 1233, 01101101100 = 876, 10111000100 = 1476, 01111110001 = 1009
        assert_eq!(fp, [list[1233], list[876], list[1476], list[1009]]);
        assert_eq!(fingerprint(&T_PUB), fp);
        assert_ne!(fingerprint(&[0xac; 32]), fp);
        assert_eq!(link_salt(&T_PUB), digest[..16]);
    }

    #[test]
    fn uri_roundtrip() {
        let code =
            LinkCode::parse("abandon ability able about above absent absorb abstract").unwrap();
        let uri = link_uri(&T_PUB, &code);
        assert_eq!(
            uri,
            format!(
                "veydan://link/{}/abandon-ability-able-about-above-absent-absorb-abstract",
                "ab".repeat(32)
            )
        );
        let (t, c) = parse_link_uri(&uri).unwrap();
        assert_eq!(t, T_PUB);
        assert_eq!(c, code);
        assert_eq!(
            parse_link_uri("https://example.com/"),
            Err(DeviceLinkError::Uri)
        );
        assert_eq!(
            parse_link_uri("veydan://link/abcd/abandon"),
            Err(DeviceLinkError::Uri)
        );
        assert_eq!(
            parse_link_uri(&format!("veydan://link/{}/abandon", "ab".repeat(32))),
            Err(DeviceLinkError::WordCount(1))
        );
    }

    #[test]
    fn payload_cbor_roundtrip() {
        for sync in [true, false] {
            let p = payload(sync);
            let bytes = p.to_cbor();
            assert_eq!(bytes[0], 0xa5);
            assert_eq!(LinkPayload::from_cbor(&bytes).unwrap(), p);
        }
        assert_eq!(
            LinkPayload::from_cbor(&[0xa5, 0x61, 0x76, 0x02]),
            Err(DeviceLinkError::Version(2))
        );
        assert_eq!(LinkPayload::from_cbor(&[]), Err(DeviceLinkError::Format));
        assert!(!format!("{:?}", payload(true)).contains("4242"));
    }

    #[test]
    fn seal_open_roundtrip() {
        let code =
            LinkCode::parse("abandon ability able about above absent absorb abstract").unwrap();
        for sync in [true, false] {
            let p = payload(sync);
            let blob = seal_with(&code, &T_PUB, &p, &FAST, [3u8; 24]).unwrap();
            assert_eq!(blob[0], 1);
            assert_eq!(&blob[1..25], &[3u8; 24]);
            assert_eq!(blob.len(), 1 + 24 + p.to_cbor().len() + 16);
            assert_eq!(open_with(&code, &T_PUB, &blob, &FAST).unwrap(), p);
        }
    }

    #[test]
    fn seal_open_production() {
        let code = LinkCode::generate().unwrap();
        let p = payload(true);
        let blob = seal(&code, &T_PUB, &p).unwrap();
        assert_eq!(open(&code, &T_PUB, &blob).unwrap(), p);
        assert_ne!(seal(&code, &T_PUB, &p).unwrap(), blob);
    }

    #[test]
    fn wrong_code_key_or_byte_fails() {
        let code =
            LinkCode::parse("abandon ability able about above absent absorb abstract").unwrap();
        let p = payload(false);
        let blob = seal_with(&code, &T_PUB, &p, &FAST, [3u8; 24]).unwrap();
        let other = LinkCode::parse("zoo ability able about above absent absorb abstract").unwrap();
        assert_eq!(
            open_with(&other, &T_PUB, &blob, &FAST),
            Err(DeviceLinkError::Decrypt)
        );
        // Another T: salt and AAD differ.
        assert_eq!(
            open_with(&code, &[0xac; 32], &blob, &FAST),
            Err(DeviceLinkError::Decrypt)
        );
        for at in [1, 30, blob.len() - 1] {
            let mut t = blob.clone();
            t[at] ^= 1;
            assert_eq!(
                open_with(&code, &T_PUB, &t, &FAST),
                Err(DeviceLinkError::Decrypt),
                "{at}"
            );
        }
        let mut v = blob.clone();
        v[0] = 9;
        assert_eq!(
            open_with(&code, &T_PUB, &v, &FAST),
            Err(DeviceLinkError::Version(9))
        );
        assert_eq!(
            open_with(&code, &T_PUB, &blob[..30], &FAST),
            Err(DeviceLinkError::Format)
        );
    }

    #[test]
    fn identity_mismatch_refused() {
        let code =
            LinkCode::parse("abandon ability able about above absent absorb abstract").unwrap();
        let mut p = payload(false);
        p.npub = [7u8; 32];
        let blob = seal_with(&code, &T_PUB, &p, &FAST, [3u8; 24]).unwrap();
        assert_eq!(
            open_with(&code, &T_PUB, &blob, &FAST),
            Err(DeviceLinkError::Identity)
        );
    }

    /// The proof of a code event is of this code, this T, this key and
    /// this purpose, and of nothing else: a T′ with the same fingerprint,
    /// another post-quantum key under the same T, the other purpose and
    /// another code all give another proof.
    #[test]
    fn the_proof_of_a_code_event_binds_all_it_covers() {
        let code =
            LinkCode::parse("abandon ability able about above absent absorb abstract").unwrap();
        let other =
            LinkCode::parse("abandon ability able about above absent absorb absurd").unwrap();
        let kem = [0x5au8; 1184];
        let mac = offer_mac_with(&code, &T_PUB, &kem, KIND_ACCOUNT, &FAST).unwrap();
        assert_eq!(offer_mac_with(&code, &T_PUB, &kem, KIND_ACCOUNT, &FAST).unwrap(), mac);
        assert!(offer_mac_matches(&mac, &mac));
        let mut theirs = kem;
        theirs[1183] ^= 1;
        for (name, changed) in [
            ("T", offer_mac_with(&code, &[0xac; 32], &kem, KIND_ACCOUNT, &FAST)),
            ("the key", offer_mac_with(&code, &T_PUB, &theirs, KIND_ACCOUNT, &FAST)),
            ("the purpose", offer_mac_with(&code, &T_PUB, &kem, KIND_CONFIRM, &FAST)),
            ("the code", offer_mac_with(&other, &T_PUB, &kem, KIND_ACCOUNT, &FAST)),
            ("the parameters", offer_mac_with(&code, &T_PUB, &kem, KIND_ACCOUNT, &KdfParams { iterations: 2, ..FAST })),
        ] {
            let changed = changed.unwrap();
            assert_ne!(changed, mac, "{name}");
            assert!(!offer_mac_matches(&mac, &changed), "{name}");
        }
        // The purpose and the key do not run into each other.
        assert_ne!(
            offer_mac_with(&code, &T_PUB, b"tX", "accoun", &FAST).unwrap(),
            offer_mac_with(&code, &T_PUB, b"X", "account", &FAST).unwrap()
        );
        assert!(!offer_mac_matches(&mac, &mac[..31]));
        assert!(!offer_mac_matches(&mac, &[]));
        assert_eq!(offer_mac_with(&code, &T_PUB, &[], KIND_ACCOUNT, &FAST), Err(DeviceLinkError::Format));
        assert_eq!(offer_mac_with(&code, &T_PUB, &kem, "", &FAST), Err(DeviceLinkError::Format));
        assert_eq!(offer_mac_with(&code, &T_PUB, &kem, &"a".repeat(256), &FAST), Err(DeviceLinkError::Format));
        // Written out: the key of the wrap, the label, the message.
        let key = key_for(&code, &T_PUB, &FAST).unwrap();
        let k_offer = hkdf::Hkdf::<Sha256>::new(None, key.as_slice());
        let mut okm = [0u8; 32];
        k_offer.expand(b"veydan-device-link/offer-mac/1", &mut okm).unwrap();
        let mut by_hand = Hmac::<Sha256>::new_from_slice(&okm).unwrap();
        by_hand.update(&[&T_PUB[..], &[7u8][..], b"account", &kem[..]].concat());
        assert_eq!(by_hand.finalize().into_bytes().as_slice(), mac);
    }
}
