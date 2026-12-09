// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The ML-KEM-768 key of an account (FIPS 203). The decapsulation key is
//! made from a seed of 64 bytes, `d ‖ z`, and from nothing else: it is
//! never read from outside, so the check of a decapsulation key (FIPS 203
//! §7.3) has nothing to check. An encapsulation key comes from other
//! people and is checked when parsed (§7.2: the length, then every
//! coefficient below q).
//!
//! This is the only module that names the ML-KEM library. libcrux keeps a
//! key in its expanded form (2400 bytes); it is held here and erased when
//! dropped.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use libcrux_ml_kem::mlkem768::{self, MlKem768Ciphertext, MlKem768PrivateKey, MlKem768PublicKey};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

/// The name of the algorithm in a key record.
pub const ALG: &str = "ml-kem-768";
/// Bytes of an encapsulation (public) key.
pub const EK_LEN: usize = 1184;
/// Bytes of a ciphertext.
pub const CT_LEN: usize = 1088;
/// Bytes of a shared secret.
pub const SS_LEN: usize = 32;
/// Bytes of the seed of a key, `d ‖ z`.
pub const SEED_LEN: usize = 64;
/// Bytes of the expanded decapsulation key.
const DK_LEN: usize = 2400;
/// Characters of an encapsulation key in base64.
pub const EK_BASE64_LEN: usize = EK_LEN.div_ceil(3) * 4;

/// Why bytes are no encapsulation key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KemKeyError {
    #[error("an ML-KEM-768 key is 1184 bytes, not {0}")]
    Length(usize),
    #[error("the key is not base64")]
    Encoding,
    /// FIPS 203 §7.2: a coefficient of the key is not below q.
    #[error("the key does not pass the check of FIPS 203")]
    Modulus,
    /// Every coefficient of the vector of the key is zero: what is sealed
    /// to such a key hides nothing (the message stands in the ciphertext
    /// under the noise alone), whoever holds a secret for it or none. No
    /// key made from a seed is this one.
    ///
    /// That one vector is all this refuses. A key with a single
    /// coefficient that is not zero passes, so the check is no test of
    /// how strong a key is: it does not tell a key made from a seed from
    /// one with a small or chosen vector, and it does nothing against a
    /// key ground to be the smaller of two (the rule that settles two
    /// keys under one generation compares their bytes). Whoever can sign
    /// a record of an account can still put there a key of their own
    /// making.
    #[error("the key is degenerate: its vector is zero")]
    Degenerate,
}

/// The encapsulation key of a person: what a hybrid seal is made to,
/// beside the npub. Checked when built.
///
/// Its 1184 bytes are on the heap and the key is a pointer wide: whoever
/// seals holds keys across awaits (the two of every seal of a message, the
/// key of my account while my copies are named), and inline each of them
/// made every future above it 1.2 KB larger, past what the bridge thread of
/// Android takes for a command (`command_futures` of the apps).
#[derive(Clone, PartialEq, Eq)]
pub struct KemPublicKey(Box<[u8; EK_LEN]>);

impl std::fmt::Debug for KemPublicKey {
    /// The first 8 bytes of the SHA-256 of the key: enough to tell two
    /// keys apart in a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let digest = Sha256::digest(self.0.as_slice());
        f.write_str("KemPublicKey(")?;
        for byte in &digest[..8] {
            write!(f, "{byte:02x}")?;
        }
        f.write_str(")")
    }
}

impl KemPublicKey {
    /// From the 1184 bytes, with the input check of FIPS 203 §7.2, and
    /// never the key whose vector is all zero ([`KemKeyError::Degenerate`]:
    /// that one vector and no other).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, KemKeyError> {
        let key: [u8; EK_LEN] = bytes
            .try_into()
            .map_err(|_| KemKeyError::Length(bytes.len()))?;
        if !mlkem768::validate_public_key(&MlKem768PublicKey::from(&key)) {
            return Err(KemKeyError::Modulus);
        }
        // The vector t̂ is all of the key but its last 32 bytes (the seed
        // of the matrix).
        if key[..EK_LEN - 32].iter().all(|b| *b == 0) {
            return Err(KemKeyError::Degenerate);
        }
        Ok(Self(Box::new(key)))
    }

    pub fn as_bytes(&self) -> &[u8; EK_LEN] {
        &self.0
    }

    /// Standard base64 with padding, 1580 characters.
    pub fn to_base64(&self) -> String {
        B64.encode(self.0.as_slice())
    }

    /// From standard base64 with padding, checked as [`Self::from_bytes`].
    pub fn from_base64(text: &str) -> Result<Self, KemKeyError> {
        // Nothing of another length decodes to 1184 bytes; a long string is
        // refused before it is decoded.
        if text.len() != EK_BASE64_LEN {
            return Err(KemKeyError::Encoding);
        }
        let bytes = B64.decode(text).map_err(|_| KemKeyError::Encoding)?;
        Self::from_bytes(&bytes)
    }

    /// `ML-KEM.Encaps_internal(ek, m)`: the ciphertext and the shared
    /// secret. `m` is 32 fresh random bytes, used once.
    ///
    /// The library takes `m` by value and gives the shared secret back as
    /// a plain array: the copy it gives is erased here once it is under
    /// `Zeroizing`; what the library keeps on its own stack while it runs
    /// is the library's.
    pub(crate) fn encapsulate(&self, m: &[u8; 32]) -> ([u8; CT_LEN], Zeroizing<[u8; SS_LEN]>) {
        let (ct, mut ss) = mlkem768::encapsulate(&MlKem768PublicKey::from(self.as_bytes()), *m);
        let shared = Zeroizing::new(ss);
        ss.zeroize();
        (*ct.as_slice(), shared)
    }
}

/// The decapsulation key of an account. Debug names the type and nothing
/// else; the key is erased when the value is dropped.
pub struct KemSecret {
    dk: MlKem768PrivateKey,
    ek: KemPublicKey,
}

impl std::fmt::Debug for KemSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KemSecret")
    }
}

impl Drop for KemSecret {
    fn drop(&mut self) {
        self.dk[0..DK_LEN].zeroize();
    }
}

impl KemSecret {
    /// `ML-KEM.KeyGen_internal(d, z)` with `d` the first 32 bytes of the
    /// seed and `z` the last 32.
    ///
    /// The library takes the seed by value: the caller's copy is under
    /// `Zeroizing` (`AccountSecret::kem`), the one the library works on
    /// while it runs is the library's.
    pub(crate) fn from_seed(seed: &[u8; SEED_LEN]) -> Self {
        let (dk, ek) = mlkem768::generate_key_pair(*seed).into_parts();
        Self {
            dk,
            ek: KemPublicKey(Box::new(*ek.as_slice())),
        }
    }

    /// The public half: what goes into the key record.
    pub fn public_key(&self) -> &KemPublicKey {
        &self.ek
    }

    /// `ML-KEM.Decaps_internal(dk, c)`. It has no failure: a ciphertext
    /// that was not made to this key gives a secret nobody else knows
    /// (the implicit rejection of FIPS 203), in the same time.
    pub(crate) fn decapsulate(&self, ct: &[u8; CT_LEN]) -> Zeroizing<[u8; SS_LEN]> {
        // As in `encapsulate`: the array the library returns is erased
        // once its copy is under `Zeroizing`.
        let mut ss = mlkem768::decapsulate(&self.dk, &MlKem768Ciphertext::from(ct));
        let shared = Zeroizing::new(ss);
        ss.zeroize();
        shared
    }

    /// The expanded key, for the checks against another implementation.
    #[cfg(test)]
    pub(crate) fn expanded(&self) -> &[u8; DK_LEN] {
        self.dk.as_slice()
    }

    /// From an expanded key somebody else made: the known answers of NIST
    /// for decapsulation give one.
    #[cfg(test)]
    pub(crate) fn from_expanded(dk: &[u8; DK_LEN]) -> Self {
        let mut ek = [0u8; EK_LEN];
        // FIPS 203: dk = dk_pke (1152) ‖ ek (1184) ‖ H(ek) (32) ‖ z (32).
        ek.copy_from_slice(&dk[1152..1152 + EK_LEN]);
        Self {
            dk: MlKem768PrivateKey::from(dk),
            ek: KemPublicKey(Box::new(ek)),
        }
    }
}
