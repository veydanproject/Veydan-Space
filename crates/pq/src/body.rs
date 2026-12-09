// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The body of NIP-44 v2 under a conversation key somebody else derived:
//! the payload `0x02 ‖ nonce (32) ‖ ciphertext ‖ mac (32)` exactly as the
//! NIP defines it, before its base64. NIP-44 makes the conversation key
//! from an ECDH; a hybrid seal makes it from two secrets (`hybrid.rs`) and
//! leaves the rest as it is:
//!
//! ```text
//! chacha_key (32) ‖ chacha_nonce (12) ‖ hmac_key (32) = HKDF-Expand(conversation key, info = nonce, 76)
//! padded     = length ‖ plaintext ‖ zeros                 (padded as the NIP says)
//! length     = u16 BE                                     a plaintext of 1 to 65535 bytes
//!            = 0x0000 ‖ u32 BE                            a plaintext of 65536 bytes and more
//! ciphertext = ChaCha20(chacha_key, chacha_nonce, padded)
//! mac        = HMAC-SHA256(hmac_key, nonce ‖ ciphertext)
//! ```
//!
//! **The length.** NIP-44 v2 as first written ends at 65535 bytes; the
//! `nostr` crate the products run (0.45.5) writes and reads a longer
//! plaintext with the extended length above, and so does this body, byte
//! for byte: the gift wrap of this crate must hold what the NIP-44 wrap of
//! the same build holds. A length has one spelling: two bytes that are not
//! zero say a length of 1 to 65535, two zero bytes say that four bytes of
//! length follow, and those must say 65536 or more. The padded size must be
//! the one the padding gives that length, no byte more and none less.
//!
//! **The bound** ([`MAX_PLAINTEXT`]) is not the 2³² − 1 the extended length
//! could say: a body is opened on a phone from bytes a stranger sent. It is
//! what one event of a relay carries (see the constant).
//!
//! The code is checked against the official vectors of the NIP and against
//! the NIP-44 of the `nostr` crate in both directions (`tests/nip44.rs`).
//! The mac is compared in constant time, before anything is decrypted.

use chacha20::cipher::{KeyIvInit, StreamCipher};
use chacha20::ChaCha20;
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use zeroize::Zeroizing;

/// The version byte of a NIP-44 v2 payload.
pub(crate) const VERSION: u8 = 0x02;
pub(crate) const NONCE_LEN: usize = 32;
pub(crate) const MAC_LEN: usize = 32;
pub(crate) const MIN_PLAINTEXT: usize = 1;
/// The first length written the long way: two zero bytes, then four bytes
/// of length (`EXTENDED_PREFIX_THRESHOLD` of `nostr`).
pub(crate) const EXTENDED_FROM: usize = 65_536;
/// The longest plaintext a body takes, sealing or opening.
///
/// A body travels as the `content` of one Nostr event, in base64, and the
/// relays of the project take an event of 131 072 bytes at most
/// (`wrap::EVENT_BYTES`). Above 65 536 bytes the padding of NIP-44 goes by
/// steps of 16 384, so what an event can carry ends at a step: a plaintext
/// of 81 920 bytes is padded to itself, and its payload is 109 324
/// characters of base64 as a NIP-44 content and 110 776 with the 1089 bytes
/// of the hybrid wrap before it; one byte more is padded to 98 304, whose
/// base64 alone is 131 168 characters, more than a whole event in either
/// form. So this is at once the most the hybrid wrap can deliver and the
/// most the NIP-44 wrap can (`wrap.rs` holds the arithmetic at compile
/// time), and nothing an event could bring is refused by it.
pub(crate) const MAX_PLAINTEXT: usize = 81_920;
/// The length of a plaintext under [`EXTENDED_FROM`]: `u16` big-endian.
const SHORT_PREFIX: usize = 2;
/// The length of a longer one: `0x0000 ‖ u32` big-endian.
const LONG_PREFIX: usize = 6;
/// Bytes of a payload around its length and its padded plaintext.
const FRAME_LEN: usize = 1 + NONCE_LEN + MAC_LEN;

/// The body did not open, or the plaintext has no place in one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BodyError;

/// The padded length of a plaintext of `len` bytes (`calc_padded_len` of
/// the NIP, `calc_padding` of `nostr`: the same steps above 65535). For a
/// `len` within [`MAX_PLAINTEXT`]; the callers bound it first.
pub(crate) const fn padded_len(len: usize) -> usize {
    if len <= 32 {
        return 32;
    }
    let next_power = 1usize << (usize::BITS - (len - 1).leading_zeros());
    let chunk = if next_power <= 256 {
        32
    } else {
        next_power / 8
    };
    chunk * ((len - 1) / chunk + 1)
}

/// Bytes the length of a plaintext of `len` bytes is written in.
const fn prefix_len(len: usize) -> usize {
    if len < EXTENDED_FROM {
        SHORT_PREFIX
    } else {
        LONG_PREFIX
    }
}

/// Bytes of the payload of a plaintext of `len` bytes.
pub(crate) const fn payload_len(len: usize) -> usize {
    FRAME_LEN + prefix_len(len) + padded_len(len)
}

/// `chacha_key ‖ chacha_nonce ‖ hmac_key`.
pub(crate) struct MessageKeys(Zeroizing<[u8; 76]>);

impl MessageKeys {
    pub(crate) fn derive(key: &[u8; 32], nonce: &[u8; NONCE_LEN]) -> Result<Self, BodyError> {
        let mut okm = Zeroizing::new([0u8; 76]);
        Hkdf::<Sha256>::from_prk(key)
            .map_err(|_| BodyError)?
            .expand(nonce, &mut okm[..])
            .map_err(|_| BodyError)?;
        Ok(Self(okm))
    }

    pub(crate) fn chacha_key(&self) -> &[u8] {
        &self.0[..32]
    }

    pub(crate) fn chacha_nonce(&self) -> &[u8] {
        &self.0[32..44]
    }

    pub(crate) fn hmac_key(&self) -> &[u8] {
        &self.0[44..]
    }

    fn cipher(&self) -> Result<ChaCha20, BodyError> {
        ChaCha20::new_from_slices(self.chacha_key(), self.chacha_nonce()).map_err(|_| BodyError)
    }

    /// HMAC-SHA256 keyed for `nonce ‖ ciphertext`.
    fn mac(&self, nonce: &[u8], ciphertext: &[u8]) -> Result<Hmac<Sha256>, BodyError> {
        let mut mac =
            <Hmac<Sha256> as KeyInit>::new_from_slice(self.hmac_key()).map_err(|_| BodyError)?;
        mac.update(nonce);
        mac.update(ciphertext);
        Ok(mac)
    }
}

/// The payload of `plaintext` under `key` with `nonce`. The nonce is 32
/// fresh random bytes; the same key never takes the same nonce twice.
pub(crate) fn encrypt(
    key: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>, BodyError> {
    let len = plaintext.len();
    if !(MIN_PLAINTEXT..=MAX_PLAINTEXT).contains(&len) {
        return Err(BodyError);
    }
    let keys = MessageKeys::derive(key, nonce)?;
    let total = payload_len(len);
    let mut payload = Zeroizing::new(Vec::with_capacity(total));
    payload.push(VERSION);
    payload.extend_from_slice(nonce);
    // `len` is within MAX_PLAINTEXT: it fits the two bytes under
    // EXTENDED_FROM and the four bytes above.
    if len < EXTENDED_FROM {
        payload.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        payload.extend_from_slice(&[0, 0]);
        payload.extend_from_slice(&(len as u32).to_be_bytes());
    }
    payload.extend_from_slice(plaintext);
    payload.resize(total - MAC_LEN, 0);
    let (head, padded) = payload.split_at_mut(1 + NONCE_LEN);
    keys.cipher()?.apply_keystream(padded);
    let mac = keys.mac(&head[1..], padded)?.finalize().into_bytes();
    payload.extend_from_slice(&mac);
    // What is left in the buffer is the ciphertext: it goes out as it is.
    Ok(std::mem::take(&mut *payload))
}

/// The plaintext of a payload under `key`. One failure for every cause.
///
/// What is allocated is one copy of the ciphertext, after the mac held:
/// a payload longer than the longest this crate makes is refused by its
/// length alone, before any key is derived, and the length the plaintext
/// declares is only compared with the bytes that are there.
pub(crate) fn decrypt(key: &[u8; 32], payload: &[u8]) -> Result<Zeroizing<Vec<u8>>, BodyError> {
    if payload.len() < payload_len(MIN_PLAINTEXT)
        || payload.len() > payload_len(MAX_PLAINTEXT)
        || payload[0] != VERSION
    {
        return Err(BodyError);
    }
    let (nonce, rest) = payload[1..].split_at(NONCE_LEN);
    let (ciphertext, mac) = rest.split_at(rest.len() - MAC_LEN);
    let nonce: &[u8; NONCE_LEN] = nonce.try_into().map_err(|_| BodyError)?;
    let keys = MessageKeys::derive(key, nonce)?;
    keys.mac(nonce, ciphertext)?
        .verify_slice(mac)
        .map_err(|_| BodyError)?;
    let mut padded = Zeroizing::new(ciphertext.to_vec());
    keys.cipher()?.apply_keystream(&mut padded[..]);
    let (prefix, len) = declared_len(&padded)?;
    // The bound first: `padded_len` is for a length within it.
    if len > MAX_PLAINTEXT || padded.len() != prefix + padded_len(len) {
        return Err(BodyError);
    }
    padded.copy_within(prefix..prefix + len, 0);
    padded.truncate(len);
    Ok(padded)
}

/// The bytes the length takes and the length a padded plaintext declares
/// (`parse_plaintext_length` of `nostr`). One spelling for a length: two
/// bytes that are not zero are the length itself, 1 to 65535; two zero
/// bytes announce four bytes of length, which must say [`EXTENDED_FROM`]
/// or more. So no plaintext is empty and none has two encodings.
fn declared_len(padded: &[u8]) -> Result<(usize, usize), BodyError> {
    let short: [u8; SHORT_PREFIX] = padded
        .get(..SHORT_PREFIX)
        .and_then(|b| b.try_into().ok())
        .ok_or(BodyError)?;
    let short = u16::from_be_bytes(short);
    if short != 0 {
        return Ok((SHORT_PREFIX, usize::from(short)));
    }
    let long: [u8; LONG_PREFIX - SHORT_PREFIX] = padded
        .get(SHORT_PREFIX..LONG_PREFIX)
        .and_then(|b| b.try_into().ok())
        .ok_or(BodyError)?;
    let long = usize::try_from(u32::from_be_bytes(long)).map_err(|_| BodyError)?;
    if long < EXTENDED_FROM {
        return Err(BodyError);
    }
    Ok((LONG_PREFIX, long))
}
