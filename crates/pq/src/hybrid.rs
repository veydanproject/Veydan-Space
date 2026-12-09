// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The hybrid key of a seal: one 32-byte key from two shared secrets, the
//! one of ML-KEM-768 and the one of the ECDH on secp256k1, bound to
//! everything both sides see.
//!
//! ```text
//! ss_m, ct = ML-KEM-768.Encaps(ek)                    ek: the receiver's ML-KEM key
//! ss_x     = x coordinate of e · P                    e: the one-time key, P: the receiver's npub
//! K        = HKDF-SHA256(salt = label,
//!                        ikm  = ss_m ‖ ss_x,                          32 + 32
//!                        info = version ‖ ct ‖ E ‖ ek ‖ P ‖ context,  1 + 1088 + 32 + 1184 + 32 + n
//!                        32 bytes)
//! ```
//!
//! `E` and `P` are the 32-byte x-only public keys as they stand on the
//! wire; `ss_x` is the unhashed x coordinate NIP-44 feeds its own HKDF.
//!
//! Why this shape. The two secrets alone are the input keying material,
//! the ML-KEM one first, as in the hybrid key exchange of TLS 1.3
//! (X25519MLKEM768) and the hybrid shared secret `Z ‖ T` of NIST SP
//! 800-56C rev. 2; everything public goes into `info`, as the context of
//! the KEM of HPKE (RFC 9180 §4.1). `info` holds both ciphertexts (`ct`,
//! `E`) and both public keys (`ek`, `P`) in full, which is what the KEM
//! combiners of Giacon, Heuer and Poettering (2018) ask for and what the
//! combiner of draft-irtf-cfrg-hybrid-kems that assumes nothing of its
//! parts binds: K is a secret while either ML-KEM-768 or the ECDH holds,
//! and it belongs to one ciphertext, one sender key and one receiver.
//! Every field but the last has a fixed length, so no two transcripts
//! read alike.

use std::sync::LazyLock;

use hkdf::Hkdf;
use secp256k1::{ecdh, Parity, Secp256k1, SecretKey, SignOnly, XOnlyPublicKey};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::kem::{CT_LEN, EK_LEN, SS_LEN};

/// Bytes of an x-only public key of secp256k1.
pub(crate) const XONLY_LEN: usize = 32;

static SECP: LazyLock<Secp256k1<SignOnly>> = LazyLock::new(Secp256k1::signing_only);

/// What both sides of a seal see.
pub(crate) struct Transcript<'a> {
    /// The first byte of the seal.
    pub version: u8,
    /// The ML-KEM-768 ciphertext.
    pub ct: &'a [u8; CT_LEN],
    /// The one-time public key of the sender, x-only.
    pub sender: &'a [u8; XONLY_LEN],
    /// The ML-KEM-768 key of the receiver.
    pub ek: &'a [u8; EK_LEN],
    /// The npub of the receiver, x-only.
    pub receiver: &'a [u8; XONLY_LEN],
    /// What the caller binds the seal to; the only field of any length,
    /// and the last.
    pub context: &'a [u8],
}

/// The x-only public key of a secret key.
pub(crate) fn xonly_of(secret: &SecretKey) -> [u8; XONLY_LEN] {
    secret.x_only_public_key(&SECP).0.serialize()
}

/// The x coordinate of `secret · lift_x(peer)`: the shared secret of
/// NIP-44 before its HKDF. An x-only key is lifted to the point of even y;
/// the x of the product is the same for either y.
pub(crate) fn ecdh_x(secret: &SecretKey, peer: &XOnlyPublicKey) -> Zeroizing<[u8; SS_LEN]> {
    let point = Zeroizing::new(ecdh::shared_secret_point(
        &peer.public_key(Parity::Even),
        secret,
    ));
    let mut x = Zeroizing::new([0u8; SS_LEN]);
    x.copy_from_slice(&point[..SS_LEN]);
    x
}

/// The key of the body of a seal.
pub(crate) fn key(
    label: &[u8],
    ss_m: &[u8; SS_LEN],
    ss_x: &[u8; SS_LEN],
    transcript: &Transcript<'_>,
) -> Zeroizing<[u8; 32]> {
    let mut ikm = Zeroizing::new([0u8; 2 * SS_LEN]);
    ikm[..SS_LEN].copy_from_slice(ss_m);
    ikm[SS_LEN..].copy_from_slice(ss_x);
    let mut out = Zeroizing::new([0u8; 32]);
    let info: [&[u8]; 6] = [
        &[transcript.version],
        transcript.ct,
        transcript.sender,
        transcript.ek,
        transcript.receiver,
        transcript.context,
    ];
    let hkdf = Hkdf::<Sha256>::new(Some(label), &ikm[..]);
    if hkdf.expand_multi_info(&info, &mut out[..]).is_err() {
        unreachable!("HKDF-SHA256 yields up to 8160 bytes");
    }
    out
}
