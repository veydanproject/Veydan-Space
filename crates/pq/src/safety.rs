// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The safety code of a pair of people (internal/messenger-wire.md §3,
//! «Код безопасности»; internal/pq-plan.md 7а): sixty digits two people
//! compare outside the network — side by side, by a QR or by voice — to
//! know that the protection key each of them seals to is the other's and
//! not one put in its place.
//!
//! The key record is signed by the key of the account (secp256k1): whoever
//! finds an nsec can publish a record of a greater generation in its name,
//! and the ratchet takes it. A code that both see the same closes that: a
//! key put in place of the other's gives another code.
//!
//! - A side is `P = pubkey (32 bytes, x-only) ‖ SHA-256(ML-KEM-768 public key)`.
//! - The two sides in ascending order of their bytes; `d = SHA-512(LABEL ‖ P_min ‖ P_max)`:
//!   the same on both devices, whoever computes it.
//! - The code: `d[0..60]` in 12 pieces of 5 bytes, each a big-endian integer
//!   modulo 100 000, written as five digits with leading zeros.
//! - The QR: `veydan:safety:1:` and the 128 hex digits of `d` (lower case).
//! - The mark of a check: the hex of `SHA-256(d)`, what a device keeps to
//!   know whether the code it checked is still the code of now.
//!
//! The generation of a key is not in the code: the code is of the keys
//! themselves, so a record that only repeats a key changes nothing.

use sha2::{Digest, Sha256, Sha512};

use crate::kem::KemPublicKey;

/// The domain of the digest, with its version and a closing zero byte.
pub const LABEL: &[u8] = b"veydan-pq-safety/1\0";

/// What a QR of a safety code starts with; the 128 hex digits of `d` follow.
pub const QR_PREFIX: &str = "veydan:safety:1:";

/// The number of groups of five digits.
pub const GROUPS: usize = 12;

/// The safety code of two people, the same whichever of them computes it.
#[derive(Clone, PartialEq, Eq)]
pub struct SafetyCode {
    digest: [u8; 64],
}

impl std::fmt::Debug for SafetyCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SafetyCode").field("mark", &self.mark()).finish()
    }
}

/// One side: the x-only public key of the account and the hash of its protection key.
fn side(pubkey: &[u8; 32], kem: &KemPublicKey) -> [u8; 64] {
    let mut out = [0u8; 64];
    out[..32].copy_from_slice(pubkey);
    out[32..].copy_from_slice(&Sha256::digest(kem.as_bytes()));
    out
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 0x0f)] as char);
    }
    out
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let digit = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    text.as_bytes().chunks(2).map(|p| Some((digit(p[0])? << 4) | digit(p[1])?)).collect()
}

impl SafetyCode {
    /// The code of the pair: one person's x-only public key and protection
    /// key, the other's. The order of the arguments does not matter.
    pub fn of(a_pubkey: &[u8; 32], a_kem: &KemPublicKey, b_pubkey: &[u8; 32], b_kem: &KemPublicKey) -> Self {
        let a = side(a_pubkey, a_kem);
        let b = side(b_pubkey, b_kem);
        let (low, high) = if a <= b { (a, b) } else { (b, a) };
        let mut h = Sha512::new();
        h.update(LABEL);
        h.update(low);
        h.update(high);
        let mut digest = [0u8; 64];
        digest.copy_from_slice(&h.finalize());
        Self { digest }
    }

    /// `d`, the 64 bytes everything else is read from.
    pub fn digest(&self) -> &[u8; 64] {
        &self.digest
    }

    /// The twelve groups of five digits, as both people read them.
    pub fn groups(&self) -> Vec<String> {
        self.digest[..GROUPS * 5]
            .chunks(5)
            .map(|piece| {
                let n = piece.iter().fold(0u64, |n, b| (n << 8) | u64::from(*b));
                format!("{:05}", n % 100_000)
            })
            .collect()
    }

    /// The text of the QR of the code.
    pub fn qr(&self) -> String {
        format!("{QR_PREFIX}{}", hex(&self.digest))
    }

    /// Whether the text of a scanned QR is this code: the prefix and the
    /// whole of `d`, in either case of the hex digits.
    pub fn matches_qr(&self, text: &str) -> bool {
        let Some(rest) = text.trim().strip_prefix(QR_PREFIX) else { return false };
        if rest.len() != 128 {
            return false;
        }
        unhex(rest).is_some_and(|d| d.as_slice() == self.digest.as_slice())
    }

    /// The mark of a check of this code (`SHA-256(d)` in hex): kept with
    /// the check, compared with the mark of the code of now.
    pub fn mark(&self) -> String {
        hex(&Sha256::digest(self.digest))
    }

    /// Whether the text is a QR of a safety code at all (of any pair), to
    /// tell «not a safety code» from «another code».
    pub fn is_qr(text: &str) -> bool {
        text.trim().strip_prefix(QR_PREFIX).is_some_and(|rest| rest.len() == 128 && unhex(rest).is_some())
    }
}
