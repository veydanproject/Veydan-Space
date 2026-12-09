// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The presence key: made from the user's secret and an epoch, the same on
//! every device of the user, and of no use to find the user's own key. For
//! an account with the post-quantum protection it stands on the half of
//! the account secret too ([`Form::Hybrid`]; internal/messenger-wire.md §8,
//! «Ключи при защите»).

use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use nostr::key::{Keys, SecretKey};
use sha2::Sha256;
use zeroize::Zeroizing;

/// The key of the HMAC; changing it changes every presence key.
pub const CONTEXT: &[u8] = b"veydan-presence-v1";

/// The salt of the HKDF of the hybrid keys.
pub const HYBRID_SALT: &[u8] = b"veydan-presence/2";

/// The first byte of the `info` of the hybrid keys: the version of the
/// construction.
const HYBRID_VERSION: u8 = 0x02;

type HmacSha256 = Hmac<Sha256>;

/// What a hybrid key is for: the byte after the version in its `info`, so
/// that no key of one use is a key of another even from equal halves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Presence = 1,
    Focus = 2,
    FocusContent = 3,
}

/// The half of the account secret the hybrid keys stand on: the 32 bytes
/// of its label `presence/1` (`veydan_pq::Label::Presence`), and the
/// generation of the secret they were derived from. The caller derives
/// them: this crate takes no post-quantum code.
#[derive(Clone)]
pub struct PqHalf {
    bytes: Zeroizing<[u8; 32]>,
    generation: u32,
}

impl PqHalf {
    pub fn new(bytes: Zeroizing<[u8; 32]>, generation: u32) -> Self {
        Self { bytes, generation }
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// What tells this half from another of the same generation, for the
    /// caches of the keys (two secrets under one generation): the first 8
    /// bytes of SHA-256 over `veydan-half-tag/1` and the half, hex. One
    /// way: nothing of the half is learnt from it.
    pub fn tag(&self) -> String {
        half_tag(&self.bytes)
    }
}

/// [`PqHalf::tag`] of 32 bytes; the same for every half of the account
/// secret.
pub fn half_tag(bytes: &[u8; 32]) -> String {
    use sha2::Digest;
    let digest = Sha256::new().chain_update(b"veydan-half-tag/1").chain_update(bytes).finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

impl std::fmt::Debug for PqHalf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PqHalf(generation {})", self.generation)
    }
}

/// How the keys of my presence and focus are made: from the nsec alone
/// (an account without the protection: the keys of before, byte for byte)
/// or from it and the half of the account secret.
#[derive(Clone, Debug)]
pub enum Form {
    Classical,
    Hybrid(PqHalf),
}

impl Form {
    /// The generation of the secret, for the hybrid form.
    pub fn generation(&self) -> Option<u32> {
        match self {
            Form::Classical => None,
            Form::Hybrid(half) => Some(half.generation),
        }
    }

    /// What tells two forms apart for the caches of the keys: the
    /// generation and the tag of the half (`classical` without one).
    pub fn tag(&self) -> String {
        match self {
            Form::Classical => "classical".into(),
            Form::Hybrid(half) => format!("{}:{}", half.generation, half.tag()),
        }
    }
}

/// The 32 bytes of the key of before, with no counter: HMAC-SHA256 with
/// key `context` of the user's 32 secret bytes and the epoch, four bytes
/// little endian.
pub(crate) fn classical_bytes(context: &[u8], keys: &Keys, epoch: u32) -> Zeroizing<[u8; 32]> {
    let mut mac = HmacSha256::new_from_slice(context).expect("hmac takes a key of any length");
    mac.update(keys.secret_key().as_secret_bytes());
    mac.update(&epoch.to_le_bytes());
    Zeroizing::new(mac.finalize().into_bytes().into())
}

/// The 32 bytes of a hybrid key: HKDF-SHA256 with salt [`HYBRID_SALT`] of
/// the half of the account secret followed by the key of before
/// (`classical_bytes` of `context`), `info` = 0x02 ‖ purpose ‖ npub ‖
/// generation (u32 BE) ‖ epoch (u32 BE), and the counter byte after it
/// when given.
pub(crate) fn hybrid_bytes(
    purpose: Purpose,
    context: &[u8],
    keys: &Keys,
    half: &PqHalf,
    epoch: u32,
    counter: Option<u8>,
) -> Zeroizing<[u8; 32]> {
    let k_cl = classical_bytes(context, keys, epoch);
    let mut ikm = Zeroizing::new([0u8; 64]);
    ikm[..32].copy_from_slice(&half.bytes[..]);
    ikm[32..].copy_from_slice(&k_cl[..]);
    let mut info = Vec::with_capacity(43);
    info.push(HYBRID_VERSION);
    info.push(purpose as u8);
    info.extend_from_slice(&keys.public_key().to_bytes());
    info.extend_from_slice(&half.generation.to_be_bytes());
    info.extend_from_slice(&epoch.to_be_bytes());
    info.extend(counter);
    let mut okm = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(HYBRID_SALT), &ikm[..])
        .expand(&info, &mut okm[..])
        .expect("HKDF-SHA256 yields 32 bytes");
    okm
}

/// A signing key of `purpose` in `form`: the key of before for the
/// classical form ([`derive_with`]); for the hybrid one, [`hybrid_bytes`],
/// with a counter byte 1, 2, … should they not be a secret of secp256k1.
pub(crate) fn signing_key(purpose: Purpose, context: &[u8], keys: &Keys, form: &Form, epoch: u32) -> Keys {
    let Form::Hybrid(half) = form else { return derive_with(context, keys, epoch) };
    let mut counter: Option<u8> = None;
    loop {
        let bytes = hybrid_bytes(purpose, context, keys, half, epoch, counter);
        if let Ok(secret) = SecretKey::from_slice(&bytes[..]) {
            return Keys::new(secret);
        }
        // 255 misses in a row cannot happen; wrapping keeps the loop total.
        counter = Some(counter.unwrap_or(0).wrapping_add(1));
    }
}

/// The presence key of `epoch` in `form` ([`derive`] for the classical one).
pub fn derive_in(keys: &Keys, form: &Form, epoch: u32) -> Keys {
    signing_key(Purpose::Presence, CONTEXT, keys, form, epoch)
}

/// The presence key of `epoch`: HMAC-SHA256 with key [`CONTEXT`] of the
/// user's 32 secret bytes followed by the epoch as four bytes, little
/// endian. Should the 32 bytes not be a secret of secp256k1 (zero, or not
/// below the order of the curve: about one in 2^128), a counter byte 1, 2,
/// … is put after the epoch until they are.
pub fn derive(keys: &Keys, epoch: u32) -> Keys {
    derive_with(CONTEXT, keys, epoch)
}

/// The same construction under another HMAC key: the focus key
/// (`crate::focus`) is made so, with a context of its own, so that no key
/// of one use is a key of another.
pub(crate) fn derive_with(context: &[u8], keys: &Keys, epoch: u32) -> Keys {
    let mut message = Vec::with_capacity(37);
    message.extend_from_slice(keys.secret_key().as_secret_bytes());
    message.extend_from_slice(&epoch.to_le_bytes());
    let mut counter: u8 = 0;
    loop {
        let mut mac = HmacSha256::new_from_slice(context).expect("hmac takes a key of any length");
        mac.update(&message);
        let bytes = mac.finalize().into_bytes();
        if let Ok(secret) = SecretKey::from_slice(&bytes) {
            return Keys::new(secret);
        }
        // 255 misses in a row cannot happen; wrapping keeps the loop total.
        counter = counter.wrapping_add(1);
        message.truncate(36);
        message.push(counter);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_same_every_time_another_for_each_epoch() {
        let me = Keys::generate();
        let a = derive(&me, 0);
        assert_eq!(a.secret_key().to_secret_hex(), derive(&me, 0).secret_key().to_secret_hex());
        assert_eq!(a.public_key(), derive(&me, 0).public_key());
        let b = derive(&me, 1);
        assert_ne!(a.public_key(), b.public_key());
        assert_ne!(a.public_key(), derive(&me, u32::MAX).public_key());
        assert_ne!(a.public_key(), derive(&Keys::generate(), 0).public_key(), "another user, another key");
    }

    #[test]
    fn never_the_users_own_key() {
        let me = Keys::generate();
        for epoch in [0, 1, 2, 1000] {
            let p = derive(&me, epoch);
            assert_ne!(p.public_key(), me.public_key());
            assert_ne!(p.secret_key().to_secret_hex(), me.secret_key().to_secret_hex());
        }
    }

    /// Computed outside Rust, with OpenSSL 3.5.7:
    ///
    /// ```sh
    /// S=$(printf '\\x01%.0s' $(seq 32))
    /// printf "$S\x00\x00\x00\x00" | openssl dgst -sha256 -mac HMAC -macopt key:veydan-presence-v1
    /// printf "$S\x01\x00\x00\x00" | openssl dgst -sha256 -mac HMAC -macopt key:veydan-presence-v1
    /// ```
    ///
    /// that is, HMAC-SHA256 keyed by the ASCII of `veydan-presence-v1` over
    /// 32 bytes 0x01 and the epoch as four bytes little endian. Both are
    /// below the order of the curve, so no counter byte is added.
    /// The golden set of the hybrid keys, recomputed with OpenSSL by
    /// `golden/check-openssl.py`.
    pub(crate) fn golden() -> (Keys, PqHalf, serde_json::Value) {
        let g: serde_json::Value = serde_json::from_str(include_str!("../golden/presence-v2.json")).unwrap();
        let keys = Keys::parse(g["inputs"]["nsec_hex"].as_str().unwrap()).unwrap();
        assert_eq!(keys.public_key().to_hex(), g["inputs"]["npub_hex"].as_str().unwrap());
        let mut k_pq = [0u8; 32];
        k_pq.copy_from_slice(&hex::decode(g["k_pq_hex"].as_str().unwrap()).unwrap());
        let half = PqHalf::new(Zeroizing::new(k_pq), g["inputs"]["generation"].as_u64().unwrap() as u32);
        (keys, half, g)
    }

    pub(crate) fn vector<'a>(g: &'a serde_json::Value, purpose: &str, epoch: u64) -> &'a serde_json::Value {
        g["vectors"].as_array().unwrap().iter().find(|v| v["purpose"] == purpose && v["epoch"] == epoch).unwrap()
    }

    #[test]
    fn the_hybrid_key_is_fixed() {
        let (keys, half, g) = golden();
        for epoch in [0, 5] {
            let v = vector(&g, "presence", epoch);
            assert_eq!(hex::encode(&classical_bytes(CONTEXT, &keys, epoch as u32)[..]), v["k_cl_hex"].as_str().unwrap());
            assert_eq!(hex::encode(&hybrid_bytes(Purpose::Presence, CONTEXT, &keys, &half, epoch as u32, None)[..]), v["okm_hex"].as_str().unwrap());
            let k = derive_in(&keys, &Form::Hybrid(half.clone()), epoch as u32);
            assert_eq!(k.secret_key().to_secret_hex(), v["okm_hex"].as_str().unwrap());
            assert_eq!(k.public_key().to_hex(), v["public_hex"].as_str().unwrap());
        }
    }

    #[test]
    fn the_classical_form_is_the_key_of_before_and_the_hybrid_another() {
        let me = Keys::generate();
        let half = PqHalf::new(Zeroizing::new([7u8; 32]), 1);
        for epoch in [0, 1, 9] {
            assert_eq!(derive_in(&me, &Form::Classical, epoch).secret_key().to_secret_hex(), derive(&me, epoch).secret_key().to_secret_hex());
            let hybrid = derive_in(&me, &Form::Hybrid(half.clone()), epoch);
            assert_ne!(hybrid.public_key(), derive(&me, epoch).public_key());
            assert_ne!(hybrid.public_key(), me.public_key());
        }
        let other_gen = derive_in(&me, &Form::Hybrid(PqHalf::new(Zeroizing::new([7u8; 32]), 2)), 0);
        assert_ne!(other_gen.public_key(), derive_in(&me, &Form::Hybrid(half.clone()), 0).public_key(), "another generation, another key");
        let other_half = derive_in(&me, &Form::Hybrid(PqHalf::new(Zeroizing::new([8u8; 32]), 1)), 0);
        assert_ne!(other_half.public_key(), derive_in(&me, &Form::Hybrid(half), 0).public_key(), "the nsec alone does not make it");
    }

    #[test]
    fn the_way_the_key_is_made_is_fixed() {
        let me = Keys::parse(&"01".repeat(32)).unwrap();
        assert_eq!(
            derive(&me, 0).secret_key().to_secret_hex(),
            "cf749c034f1fd11e16624ddc6869fa92cb92cf299cd45753c555cc0b929d7fcf"
        );
        assert_eq!(
            derive(&me, 1).secret_key().to_secret_hex(),
            "e4f7065ebb4701417c67ef536d8cd7e67393080ea89c1a3373712d938748b7d9"
        );
    }
}
