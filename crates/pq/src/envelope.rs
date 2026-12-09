// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The hybrid envelope of a 32-byte secret (the key of a group) to one
//! person: the construction of a hybrid wrap with its own label, in bytes,
//! with a one-time secp256k1 key made for the envelope and carried in it.
//!
//! ```text
//! envelope = 0x51 ‖ ct (1088) ‖ E (32) ‖ payload (99)          1220 bytes
//! payload  = 0x02 ‖ nonce (32) ‖ ciphertext (34) ‖ mac (32)    NIP-44 v2 under the key K
//! K        = hybrid key (hybrid.rs): label "veydan-pq-env/1", version 0x51,
//!            E = the one-time key, P = the npub of the receiver, the context of the caller
//! ```
//!
//! The context is what the envelope is for (a group, an operation, a key
//! id), given by both sides and carried by neither: an envelope opens only
//! under the context it was sealed under.
//!
//! An envelope says nothing about who made it: the one-time key is
//! nobody's. Whoever opens one learns that the secret was sealed to them
//! under this context, and has to learn from elsewhere (the signed
//! operation the envelope came in) that the secret is the one announced.

use secp256k1::{SecretKey, XOnlyPublicKey};
use zeroize::Zeroizing;

use crate::hybrid::{self, Transcript, XONLY_LEN};
use crate::kem::{KemPublicKey, KemSecret, CT_LEN};
use crate::{body, random32, OpenError, SealError};

/// The first byte of an envelope.
pub const VERSION: u8 = 0x51;
/// The salt of the hybrid key of an envelope.
pub const LABEL: &[u8] = b"veydan-pq-env/1";
/// Bytes of the secret an envelope carries.
pub const SECRET_LEN: usize = 32;
/// Bytes of an envelope.
pub const LEN: usize = HEAD_LEN + body::payload_len(SECRET_LEN);

/// The version, the ciphertext and the one-time key.
const HEAD_LEN: usize = 1 + CT_LEN + XONLY_LEN;
/// Draws of the random source before `seal` gives up: a draw fails only
/// when it gives no secp256k1 scalar, about once in 2^128.
const KEY_ATTEMPTS: usize = 8;

/// The envelope of `secret` to the receiver, that is to the npub
/// `receiver` and the ML-KEM key `kem` of the same person, bound to
/// `context`.
pub fn seal(
    receiver: &XOnlyPublicKey,
    kem: &KemPublicKey,
    context: &[u8],
    secret: &[u8; SECRET_LEN],
) -> Result<[u8; LEN], SealError> {
    let mut onetime = onetime_key()?;
    let m = random32()?;
    let nonce = random32()?;
    let sealed = seal_with(receiver, kem, context, secret, &onetime, &m, &nonce);
    onetime.non_secure_erase();
    sealed
}

/// [`seal`] with its randomness given: the one-time key, `m` of the
/// encapsulation and the nonce of the payload. For [`seal`] and the golden
/// vectors only: any of the three used twice breaks the envelope.
pub(crate) fn seal_with(
    receiver: &XOnlyPublicKey,
    kem: &KemPublicKey,
    context: &[u8],
    secret: &[u8; SECRET_LEN],
    onetime: &SecretKey,
    m: &[u8; 32],
    nonce: &[u8; 32],
) -> Result<[u8; LEN], SealError> {
    let sender = hybrid::xonly_of(onetime);
    let (ct, ss_m) = kem.encapsulate(m);
    let ss_x = hybrid::ecdh_x(onetime, receiver);
    let key = hybrid::key(
        LABEL,
        &ss_m,
        &ss_x,
        &Transcript {
            version: VERSION,
            ct: &ct,
            sender: &sender,
            ek: kem.as_bytes(),
            receiver: &receiver.serialize(),
            context,
        },
    );
    let payload = body::encrypt(&key, nonce, secret).map_err(|_| SealError::Length(SECRET_LEN))?;
    let mut out = [0u8; LEN];
    out[0] = VERSION;
    out[1..1 + CT_LEN].copy_from_slice(&ct);
    out[1 + CT_LEN..HEAD_LEN].copy_from_slice(&sender);
    out[HEAD_LEN..].copy_from_slice(&payload);
    Ok(out)
}

/// The secret of an envelope. `receiver` is the nsec of the receiver,
/// `kem` the ML-KEM key of the same account, `context` what the sender
/// sealed under. Both secrets are needed; any failure is the same
/// [`OpenError`].
pub fn open(
    receiver: &SecretKey,
    kem: &KemSecret,
    context: &[u8],
    envelope: &[u8],
) -> Result<Zeroizing<[u8; SECRET_LEN]>, OpenError> {
    if envelope.len() != LEN || envelope[0] != VERSION {
        return Err(OpenError);
    }
    let (head, payload) = envelope.split_at(HEAD_LEN);
    let ct: &[u8; CT_LEN] = head[1..1 + CT_LEN].try_into().map_err(|_| OpenError)?;
    let sender: &[u8; XONLY_LEN] = head[1 + CT_LEN..].try_into().map_err(|_| OpenError)?;
    // 32 bytes that are the x of no point of the curve.
    let onetime = XOnlyPublicKey::from_byte_array(sender).map_err(|_| OpenError)?;
    let ss_m = kem.decapsulate(ct);
    let ss_x = hybrid::ecdh_x(receiver, &onetime);
    let key = hybrid::key(
        LABEL,
        &ss_m,
        &ss_x,
        &Transcript {
            version: VERSION,
            ct,
            sender,
            ek: kem.public_key().as_bytes(),
            receiver: &hybrid::xonly_of(receiver),
            context,
        },
    );
    let plain = body::decrypt(&key, payload).map_err(|_| OpenError)?;
    let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
    if plain.len() != SECRET_LEN {
        return Err(OpenError);
    }
    secret.copy_from_slice(&plain);
    Ok(secret)
}

fn onetime_key() -> Result<SecretKey, SealError> {
    for _ in 0..KEY_ATTEMPTS {
        let bytes = random32()?;
        if let Ok(key) = SecretKey::from_byte_array(&bytes) {
            return Ok(key);
        }
    }
    Err(SealError::Random)
}
