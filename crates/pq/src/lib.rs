// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Post-quantum protection of Veydan (`internal/pq-plan.md` §3; the bytes
//! are in `internal/messenger-wire.md` §2a): everything that has to hold
//! against somebody who records a ciphertext today and gets a quantum
//! computer later. The crate knows no relay, no event and no screen.
//!
//! - [`secret`]: the secret of an account (`pqs`, 32 random bytes that are
//!   never derived from the nsec) and the keys derived from it by label.
//! - [`kem`]: the ML-KEM-768 key (FIPS 203) made from the secret, and the
//!   public half other people seal to.
//! - [`wrap`]: the hybrid outer layer of a gift wrap, in place of the
//!   NIP-44 encryption from the one-time key to the receiver.
//! - [`envelope`]: the hybrid envelope of a 32-byte secret (a group key).
//! - [`record`]: the content of the key record a person publishes.
//! - [`device`]: the secret and its generation as a device stores them,
//!   and the secrets of earlier generations it keeps to open with.
//! - [`safety`]: the safety code of two people, compared outside the
//!   network to know each protection key is the other's.
//!
//! A hybrid seal is to a person, that is to two public keys: the npub
//! (secp256k1, as NIP-44 uses it) and the ML-KEM-768 key. Whoever opens it
//! needs both secrets: the nsec alone, which a quantum computer finds from
//! the npub, opens nothing. The construction composes reviewed parts and
//! invents none: ML-KEM-768 of libcrux, the ECDH of libsecp256k1,
//! HKDF-SHA256 as the combiner, the body of NIP-44 v2.
//!
//! Opening has one answer for every failure ([`OpenError`]); everything
//! secret the crate holds is erased when dropped; the Debug output of a
//! secret names its type and nothing else.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod body;
pub mod device;
pub mod envelope;
mod hybrid;
pub mod kem;
pub mod record;
pub mod safety;
pub mod secret;
pub mod wrap;

#[cfg(test)]
mod tests;

/// The secp256k1 this crate is built on: the types of its functions.
pub use secp256k1;

pub use device::{EarlierSecrets, PqIdentity};
pub use kem::{KemKeyError, KemPublicKey, KemSecret};
pub use record::{KeyRecord, RecordError};
pub use safety::SafetyCode;
pub use secret::{AccountSecret, Label};

/// A hybrid seal did not open. One value for every cause — a content that
/// is no hybrid seal, another receiver, another key, a changed byte, a
/// plaintext that is no text: the caller learns nothing from the failure,
/// and neither does whoever watches the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the seal does not open")]
pub struct OpenError;

/// Why nothing was sealed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SealError {
    /// The plaintext of a wrap is 1 to [`wrap::MAX_PLAINTEXT`] bytes: what
    /// the content of one event carries.
    #[error("a plaintext of {0} bytes does not fit a wrap")]
    Length(usize),
    #[error("the system random source failed")]
    Random,
}

/// 32 bytes of the system random source.
pub(crate) fn random32() -> Result<zeroize::Zeroizing<[u8; 32]>, SealError> {
    let mut out = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut out[..]).map_err(|_| SealError::Random)?;
    Ok(out)
}
