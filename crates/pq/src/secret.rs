// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The secret of an account, `pqs` (`internal/pq-plan.md` §3): 32 random
//! bytes that are not derived from the nsec, and the keys derived from
//! them. Every derivation is HKDF-SHA256 of the 32 bytes with the salt
//! `veydan-pq` and one label per purpose, so that a derived key says
//! nothing about the others or about the secret.
//!
//! | label | bytes | what |
//! |---|---|---|
//! | `kem/1` | 64 | the seed `d ‖ z` of the ML-KEM-768 key ([`AccountSecret::kem`]) |
//! | `sig/1` | — | reserved for the seed of a signature key; derived by nobody |
//! | `vault/1` | 32 | [`Label::Vault`] |
//! | `presence/1` | 32 | [`Label::Presence`] |
//! | `relations/1` | 32 | [`Label::Relations`] |
//!
//! The secret leaves this type only as its 32 bytes
//! ([`AccountSecret::to_bytes`]): for the secret store of the device, the
//! link of a new device and the escrow.

use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::kem::{KemSecret, SEED_LEN};

pub const PQS_LEN: usize = 32;
/// The salt of every label derived from the secret.
pub const HKDF_SALT: &[u8] = b"veydan-pq";
/// Bytes a derivation by [`Label`] yields.
pub const DERIVED_LEN: usize = 32;
/// The label of the seed of the ML-KEM-768 key. It is no [`Label`]: 32
/// bytes derived under it would be the first half of the seed.
const KEM_INFO: &[u8] = b"kem/1";
/// Reserved for the seed of a post-quantum signature key
/// (`internal/pq-plan.md` §8). Nothing derives under it.
pub const SIG_INFO_RESERVED: &[u8] = b"sig/1";

/// The purposes a caller derives a key for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Label {
    /// The second input of the passphrase of the Veydan Cloud vault.
    Vault,
    /// The keys of presence and focus.
    Presence,
    /// The key of the snapshot of relations.
    Relations,
}

impl Label {
    pub const ALL: [Label; 3] = [Label::Vault, Label::Presence, Label::Relations];

    /// The `info` of HKDF.
    pub const fn info(self) -> &'static [u8] {
        match self {
            Label::Vault => b"vault/1",
            Label::Presence => b"presence/1",
            Label::Relations => b"relations/1",
        }
    }
}

/// The system random source gave nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the system random source failed")]
pub struct RandomError;

/// The 32 bytes. Debug names the type and nothing else; the bytes are
/// erased when the value is dropped.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct AccountSecret([u8; PQS_LEN]);

impl std::fmt::Debug for AccountSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccountSecret")
    }
}

impl AccountSecret {
    /// A fresh secret from the system random source.
    pub fn generate() -> Result<Self, RandomError> {
        // Filled in place and erased when it leaves the scope, on the
        // error path too: no copy of the secret is left on the stack.
        let mut bytes = Zeroizing::new([0u8; PQS_LEN]);
        getrandom::fill(&mut bytes[..]).map_err(|_| RandomError)?;
        Ok(Self(*bytes))
    }

    /// From the 32 bytes the secret store, a linked device or the escrow
    /// kept. The array is moved in and erased here; a copy the caller kept
    /// (a `Copy` array passed from a variable) is the caller's to erase.
    pub fn from_bytes(mut bytes: [u8; PQS_LEN]) -> Self {
        let secret = Self(bytes);
        bytes.zeroize();
        secret
    }

    /// The 32 bytes, for the secret store, the link of a device and the
    /// escrow. Nothing else of the secret leaves the type.
    pub fn to_bytes(&self) -> Zeroizing<[u8; PQS_LEN]> {
        Zeroizing::new(self.0)
    }

    /// HKDF-SHA256(secret, salt `veydan-pq`, info of the label), 32 bytes.
    pub fn derive(&self, label: Label) -> Zeroizing<[u8; DERIVED_LEN]> {
        self.expand(label.info())
    }

    /// The ML-KEM-768 key of the account: `ML-KEM.KeyGen_internal(d, z)` of
    /// FIPS 203 with `d ‖ z` = HKDF-SHA256(secret, salt `veydan-pq`, info
    /// `kem/1`, 64 bytes). The same secret gives the same key on every
    /// device.
    pub fn kem(&self) -> KemSecret {
        let seed: Zeroizing<[u8; SEED_LEN]> = self.expand(KEM_INFO);
        KemSecret::from_seed(&seed)
    }

    fn expand<const N: usize>(&self, info: &[u8]) -> Zeroizing<[u8; N]> {
        const { assert!(N <= 255 * 32) };
        let mut out = Zeroizing::new([0u8; N]);
        let hkdf = Hkdf::<Sha256>::new(Some(HKDF_SALT), &self.0);
        if hkdf.expand(info, &mut out[..]).is_err() {
            unreachable!("HKDF-SHA256 yields up to 8160 bytes");
        }
        out
    }
}
