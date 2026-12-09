// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The hybrid outer layer of a gift wrap (NIP-59, kind 1059): what stands
//! in the `content` of the wrap in place of the NIP-44 encryption of the
//! seal from the one-time key of the wrap to the receiver. The kind, the
//! tags, the seal and the rumor are not touched.
//!
//! ```text
//! content = base64( 0x50 ‖ ct (1088) ‖ payload )
//! payload = 0x02 ‖ nonce (32) ‖ ciphertext ‖ mac (32)      NIP-44 v2 under the key K,
//!                                                         a plaintext of 1 to 81920 bytes
//! K       = hybrid key (hybrid.rs): label "veydan-pq-wrap/1", version 0x50,
//!           E = the pubkey of the wrap, P = the npub of the receiver, no context
//! ```
//!
//! The first byte is 0x50 where NIP-44 v2 has 0x02, so a client that does
//! not know the layer reads «unknown version» and passes by. In base64 a
//! hybrid content begins with `U`, a NIP-44 v2 content with `A`.
//!
//! Every byte of the content is authenticated: the version byte and `ct`
//! are inputs of K, the nonce and the ciphertext are under the mac of the
//! payload, whose key comes from K.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use secp256k1::{SecretKey, XOnlyPublicKey};

use crate::hybrid::{self, Transcript};
use crate::kem::{KemPublicKey, KemSecret, CT_LEN};
use crate::{body, random32, OpenError, SealError};

/// The first byte of a hybrid content.
pub const VERSION: u8 = 0x50;
/// The salt of the hybrid key of a wrap.
pub const LABEL: &[u8] = b"veydan-pq-wrap/1";
/// The largest event a relay of the project takes, in bytes of its JSON
/// (`limits.max_event_bytes` of vrelay, `maxEventSize` of strfry): what a
/// content travels in, and what [`MAX_PLAINTEXT`] is derived from.
pub const EVENT_BYTES: usize = 131_072;
/// The longest plaintext, in bytes: the most the content of one event
/// carries, under this layer and under NIP-44 v2 alike (`body.rs`, at
/// `MAX_PLAINTEXT`; the three lines below are its arithmetic). NIP-44 v2
/// with the extended length, as `nostr` writes it, holds the same and
/// more, and that more fits no event.
pub const MAX_PLAINTEXT: usize = body::MAX_PLAINTEXT;
/// Bytes a hybrid content holds before its NIP-44 v2 payload: what the
/// layer adds to a wrap, before base64.
pub const OVERHEAD: usize = 1 + CT_LEN;

const MIN_LEN: usize = OVERHEAD + body::payload_len(body::MIN_PLAINTEXT);
const MAX_LEN: usize = OVERHEAD + body::payload_len(body::MAX_PLAINTEXT);
const MIN_BASE64: usize = base64_len(MIN_LEN);
const MAX_BASE64: usize = base64_len(MAX_LEN);

/// Characters of the base64 of `bytes` bytes, with its padding.
const fn base64_len(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4
}

const _: () = {
    // The bound is a step of the padding: nothing is lost under it.
    assert!(body::padded_len(MAX_PLAINTEXT) == MAX_PLAINTEXT);
    // The longest hybrid content lies inside an event, with room for the
    // rest of it (the keys, the signature, the tags).
    assert!(MAX_BASE64 + 16 * 1024 < EVENT_BYTES);
    // One byte more is in no event, hybrid or NIP-44: its payload alone
    // is longer than a whole one.
    assert!(base64_len(body::payload_len(MAX_PLAINTEXT + 1)) > EVENT_BYTES);
};

/// The content of a wrap: `plaintext` (the JSON of the seal) to the
/// receiver, that is to the npub `receiver` and the ML-KEM key `kem` of
/// the same person. `wrapper` is the one-time key that signs the wrap;
/// its public key is the `pubkey` of the event and an input of the key.
pub fn seal(
    wrapper: &SecretKey,
    receiver: &XOnlyPublicKey,
    kem: &KemPublicKey,
    plaintext: &str,
) -> Result<String, SealError> {
    let m = random32()?;
    let nonce = random32()?;
    seal_with(wrapper, receiver, kem, plaintext, &m, &nonce)
}

/// [`seal`] with its randomness given: `m` of the encapsulation and the
/// nonce of the payload. For [`seal`] and the golden vectors only: either
/// value used twice breaks the seal.
pub(crate) fn seal_with(
    wrapper: &SecretKey,
    receiver: &XOnlyPublicKey,
    kem: &KemPublicKey,
    plaintext: &str,
    m: &[u8; 32],
    nonce: &[u8; 32],
) -> Result<String, SealError> {
    let len = plaintext.len();
    if !(body::MIN_PLAINTEXT..=MAX_PLAINTEXT).contains(&len) {
        return Err(SealError::Length(len));
    }
    let (ct, ss_m) = kem.encapsulate(m);
    let ss_x = hybrid::ecdh_x(wrapper, receiver);
    let key = hybrid::key(
        LABEL,
        &ss_m,
        &ss_x,
        &Transcript {
            version: VERSION,
            ct: &ct,
            sender: &hybrid::xonly_of(wrapper),
            ek: kem.as_bytes(),
            receiver: &receiver.serialize(),
            context: &[],
        },
    );
    let payload =
        body::encrypt(&key, nonce, plaintext.as_bytes()).map_err(|_| SealError::Length(len))?;
    let mut raw = Vec::with_capacity(OVERHEAD + payload.len());
    raw.push(VERSION);
    raw.extend_from_slice(&ct);
    raw.extend_from_slice(&payload);
    Ok(B64.encode(raw))
}

/// The plaintext of a hybrid content. `receiver` is the nsec of the
/// receiver, `kem` the ML-KEM key of the same account, `wrapper` the
/// `pubkey` of the wrap. Both secrets are needed; any failure is the same
/// [`OpenError`].
pub fn open(
    receiver: &SecretKey,
    kem: &KemSecret,
    wrapper: &XOnlyPublicKey,
    content: &str,
) -> Result<String, OpenError> {
    if content.len() < MIN_BASE64 || content.len() > MAX_BASE64 {
        return Err(OpenError);
    }
    let raw = B64.decode(content).map_err(|_| OpenError)?;
    if raw.len() < MIN_LEN || raw.len() > MAX_LEN || raw[0] != VERSION {
        return Err(OpenError);
    }
    let (ct, payload) = raw[1..].split_at(CT_LEN);
    let ct: &[u8; CT_LEN] = ct.try_into().map_err(|_| OpenError)?;
    let ss_m = kem.decapsulate(ct);
    let ss_x = hybrid::ecdh_x(receiver, wrapper);
    let key = hybrid::key(
        LABEL,
        &ss_m,
        &ss_x,
        &Transcript {
            version: VERSION,
            ct,
            sender: &wrapper.serialize(),
            ek: kem.public_key().as_bytes(),
            receiver: &hybrid::xonly_of(receiver),
            context: &[],
        },
    );
    let plain = body::decrypt(&key, payload).map_err(|_| OpenError)?;
    std::str::from_utf8(&plain)
        .map(str::to_owned)
        .map_err(|_| OpenError)
}

/// Is `content` framed as a hybrid content: its length and its first
/// byte. Nothing is opened and no key is needed, so a device that holds
/// no ML-KEM key tells such a wrap from a NIP-44 one and keeps it for
/// later. `true` promises nothing about what is inside.
///
/// The length is that of the bytes the text stands for, from the shortest
/// content to the longest ([`MAX_PLAINTEXT`]): a text of the longest
/// number of characters whose padding says a byte or two more is none.
pub fn is_hybrid(content: &str) -> bool {
    let text = content.as_bytes();
    if text.len() < MIN_BASE64 || text.len() > MAX_BASE64 || !text.len().is_multiple_of(4) {
        return false;
    }
    // Three bytes a quantum, less one for each `=` that ends the text.
    let padding = text.iter().rev().take(2).filter(|c| **c == b'=').count();
    if !(MIN_LEN..=MAX_LEN).contains(&(text.len() / 4 * 3 - padding)) {
        return false;
    }
    // One quantum of base64 holds the first three bytes.
    let mut head = [0u8; 3];
    matches!(B64.decode_slice(&text[..4], &mut head), Ok(3)) && head[0] == VERSION
}
