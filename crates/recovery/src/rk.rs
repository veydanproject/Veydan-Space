// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The Recovery Key (`internal/cloud-recovery.md` §3): 16 random bytes shown
//! once as 12 English BIP-39 words, and the keys derived from them. Every
//! derivation is HKDF-SHA256 of the 16 bytes (never of the words) with the
//! salt `veydan-recovery` and one label per purpose, so that a leaked
//! derived key says nothing about the others.
//!
//! The passphrase of the `cloud` sync vault is derived here as well: from
//! the nsec, not from the key, as `internal/vcloud-plan.md` 4.8 defines.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bip39::{Language, Mnemonic};
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use secp256k1::{Secp256k1, SecretKey};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::kdf;

pub const RK_LEN: usize = 16;
pub const RK_WORDS: usize = 12;
/// The salt of every label derived from the key.
pub const HKDF_SALT: &[u8] = b"veydan-recovery";
/// The salt and the info of the sync-vault passphrase, derived from the nsec.
pub const CLOUD_SALT: &[u8] = b"veydan-cloud";
pub const SYNC_VAULT_PASSPHRASE_INFO: &[u8] = b"sync-vault-passphrase/1";
/// The passphrase v2 of the sync vault (`internal/cloud-recovery.md` 14.2):
/// the salt, which carries the label and its version, and the first byte
/// of the `info`, the version of the construction.
pub const VAULT_PASS_V2_SALT: &[u8] = b"veydan-vault-pass/2";
pub const VAULT_PASS_V2_VERSION: u8 = 0x02;
/// Bytes of the id of a vault: it is written as 32 hex characters.
pub const VAULT_ID_LEN: usize = 16;
/// Bytes a derivation yields.
pub const DERIVED_LEN: usize = 32;
/// Draws of the random source before `generate` gives up: a draw fails
/// only when it gives no secp256k1 scalar, about once in 2^128.
const GENERATE_ATTEMPTS: usize = 8;

/// The labels of §3, without the common prefix in their names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Label {
    /// A secp256k1 scalar: the key `auth` that reads the escrow.
    EscrowAuth,
    /// The password of the Argon2id that keys the escrow.
    EscrowEnc,
    /// The first 16 bytes are the `commit` of every share of a generation.
    ShareCommit,
    /// The HMAC key of the `mac` of a share.
    ShareMac,
    /// Its hex is the input of the lock's `derive_kek` for the wrap v2.
    LockWrap,
}

impl Label {
    pub const ALL: [Label; 5] = [
        Label::EscrowAuth,
        Label::EscrowEnc,
        Label::ShareCommit,
        Label::ShareMac,
        Label::LockWrap,
    ];

    /// The `info` of HKDF.
    pub const fn info(self) -> &'static [u8] {
        match self {
            Label::EscrowAuth => b"veydan-recovery/escrow-auth/1",
            Label::EscrowEnc => b"veydan-recovery/escrow-enc/1",
            Label::ShareCommit => b"veydan-recovery/share-commit/1",
            Label::ShareMac => b"veydan-recovery/share-mac/1",
            Label::LockWrap => b"veydan-recovery/lock-wrap/1",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RkError {
    #[error("a recovery key is 12 words, not {0}")]
    WordCount(usize),
    #[error("word {0} is not in the list")]
    UnknownWord(usize),
    #[error("the words do not pass the checksum")]
    Checksum,
    #[error("the entropy gives no escrow key")]
    InvalidScalar,
    #[error("the system random source failed")]
    Random,
}

/// The 16 bytes of entropy. Debug names the type and nothing else.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct RecoveryKey([u8; RK_LEN]);

impl std::fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecoveryKey")
    }
}

impl RecoveryKey {
    /// A fresh key from the system random source. A draw whose
    /// `escrow-auth` scalar is not a valid secp256k1 key is thrown away.
    pub fn generate() -> Result<Self, RkError> {
        for _ in 0..GENERATE_ATTEMPTS {
            let bytes: [u8; RK_LEN] = kdf::random_array().map_err(|_| RkError::Random)?;
            if let Ok(rk) = Self::from_bytes(bytes) {
                return Ok(rk);
            }
        }
        Err(RkError::Random)
    }

    /// From the entropy, checked for a valid `escrow-auth` scalar. The
    /// array is moved in and erased here; a copy the caller kept (a `Copy`
    /// array passed from a variable) is the caller's to erase.
    pub fn from_bytes(mut bytes: [u8; RK_LEN]) -> Result<Self, RkError> {
        let rk = Self(bytes);
        bytes.zeroize();
        let check = rk.escrow_auth()?;
        drop(check);
        Ok(rk)
    }

    /// From the 12 words as a person typed them: any case, any whitespace.
    pub fn from_words(text: &str) -> Result<Self, RkError> {
        let normalized = normalize_words(text);
        let count = normalized.split(' ').filter(|w| !w.is_empty()).count();
        if count != RK_WORDS {
            return Err(RkError::WordCount(count));
        }
        let mnemonic =
            Mnemonic::parse_in_normalized(Language::English, &normalized).map_err(|e| match e {
                bip39::Error::UnknownWord(i) => RkError::UnknownWord(i),
                bip39::Error::BadWordCount(n) => RkError::WordCount(n),
                _ => RkError::Checksum,
            })?;
        let (mut entropy, len) = mnemonic.to_entropy_array();
        if len != RK_LEN {
            entropy.zeroize();
            return Err(RkError::WordCount(count));
        }
        let mut bytes = Zeroizing::new([0u8; RK_LEN]);
        bytes.copy_from_slice(&entropy[..RK_LEN]);
        entropy.zeroize();
        Self::from_bytes(*bytes)
    }

    pub fn as_bytes(&self) -> &[u8; RK_LEN] {
        &self.0
    }

    /// The 12 words, lower case, one space between them.
    pub fn words(&self) -> Zeroizing<String> {
        let list = Language::English.word_list();
        let indices = word_indices(&self.0);
        let mut out = String::with_capacity(RK_WORDS * 9);
        for (i, idx) in indices.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            out.push_str(list[*idx as usize]);
        }
        Zeroizing::new(out)
    }

    /// The 12 words one by one, for a screen that numbers them. The list
    /// holds pointers into the static word list; the caller drops it when
    /// the screen goes.
    pub fn word_list(&self) -> Vec<&'static str> {
        let list = Language::English.word_list();
        word_indices(&self.0)
            .iter()
            .map(|i| list[*i as usize])
            .collect()
    }

    /// HKDF-SHA256(key, salt `veydan-recovery`, info of the label), 32 bytes.
    pub fn derive(&self, label: Label) -> Zeroizing<[u8; DERIVED_LEN]> {
        hkdf(&self.0, HKDF_SALT, label.info())
    }

    /// The key `auth` of the escrow.
    pub fn escrow_auth(&self) -> Result<AuthKey, RkError> {
        AuthKey::from_scalar(self.derive(Label::EscrowAuth))
    }

    /// The password of the Argon2id that keys the escrow.
    pub fn escrow_enc(&self) -> Zeroizing<[u8; DERIVED_LEN]> {
        self.derive(Label::EscrowEnc)
    }

    /// The `commit` field of every share of a generation.
    pub fn share_commit(&self) -> [u8; 16] {
        let full = self.derive(Label::ShareCommit);
        let mut out = [0u8; 16];
        out.copy_from_slice(&full[..16]);
        out
    }

    /// The HMAC-SHA256 key of the `mac` of a share.
    pub fn share_mac_key(&self) -> Zeroizing<[u8; DERIVED_LEN]> {
        self.derive(Label::ShareMac)
    }

    /// The input of the lock's `derive_kek` for the recovery wrap v2: the
    /// hex of the derivation, 64 lower-case characters.
    pub fn lock_wrap_input(&self) -> Zeroizing<String> {
        Zeroizing::new(hex::encode(self.derive(Label::LockWrap).as_slice()))
    }
}

/// Lower case, trimmed, one space between the words.
pub fn normalize_words(text: &str) -> Zeroizing<String> {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        for ch in word.chars() {
            out.extend(ch.to_lowercase());
        }
    }
    Zeroizing::new(out)
}

/// 16 bytes of entropy and the 4-bit BIP-39 checksum as 12 indices of 11
/// bits.
fn word_indices(entropy: &[u8; RK_LEN]) -> Zeroizing<[u16; RK_WORDS]> {
    let checksum = Sha256::digest(entropy)[0] >> 4;
    // 132 bits in a 17-byte buffer: the 16 bytes and the checksum nibble.
    let mut bits = Zeroizing::new([0u8; 17]);
    bits[..RK_LEN].copy_from_slice(entropy);
    bits[RK_LEN] = checksum << 4;
    let mut out = Zeroizing::new([0u16; RK_WORDS]);
    for (w, slot) in out.iter_mut().enumerate() {
        let mut v = 0u16;
        for b in 0..11 {
            let bit = w * 11 + b;
            v = (v << 1) | ((bits[bit / 8] >> (7 - bit % 8)) & 1) as u16;
        }
        *slot = v;
    }
    out
}

/// The label `vault/1` of the post-quantum secret `pqs`, as `crates/pq`
/// derives it: the half of the passphrase v2 of the sync vault that comes
/// of the secret, for a device that holds the secret only as an escrow or a
/// link brought it, before the messenger takes it (a restore that follows
/// the vault made anew, internal/cloud-recovery.md 14.5 (г)).
pub fn vault_key(pqs: &[u8; 32]) -> Zeroizing<[u8; DERIVED_LEN]> {
    hkdf(pqs, b"veydan-pq", b"vault/1")
}

pub(crate) fn hkdf(ikm: &[u8], salt: &[u8], info: &[u8]) -> Zeroizing<[u8; DERIVED_LEN]> {
    let mut out = Zeroizing::new([0u8; DERIVED_LEN]);
    // 32 bytes is far below the 255 * 32 HKDF-SHA256 allows: expand cannot fail.
    if Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, out.as_mut_slice())
        .is_err()
    {
        out.zeroize();
    }
    out
}

/// The secp256k1 key `auth` derived from the Recovery Key: its x-only
/// public key is the address of the escrow and signs the request that
/// reads it.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct AuthKey {
    secret: [u8; 32],
    #[zeroize(skip)]
    public: [u8; 32],
}

impl std::fmt::Debug for AuthKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The public key gives the escrow address, which no log may hold.
        f.write_str("AuthKey")
    }
}

impl AuthKey {
    fn from_scalar(scalar: Zeroizing<[u8; 32]>) -> Result<Self, RkError> {
        let sk = SecretKey::from_byte_array(&scalar).map_err(|_| RkError::InvalidScalar)?;
        let secp = Secp256k1::new();
        let (xonly, _parity) = sk.x_only_public_key(&secp);
        Ok(Self {
            secret: *scalar,
            public: xonly.serialize(),
        })
    }

    /// The x-only public key, 32 bytes, as the pubkey of a nostr event.
    pub fn public_x_only(&self) -> [u8; 32] {
        self.public
    }

    pub fn secret_bytes(&self) -> &[u8; 32] {
        &self.secret
    }

    /// The secp256k1 secret key, to sign the NIP-98 request that reads the
    /// escrow. The caller erases it after use.
    pub fn secret_key(&self) -> Result<SecretKey, RkError> {
        SecretKey::from_byte_array(&self.secret).map_err(|_| RkError::InvalidScalar)
    }

    /// `hex(sha256(auth_pub))`: the `<id>` of `escrow/<id>`.
    pub fn escrow_address(&self) -> String {
        escrow_address(&self.public)
    }
}

/// The address of the escrow of an x-only public key: what vstore derives
/// from the signer of the request as well.
pub fn escrow_address(auth_pub: &[u8; 32]) -> String {
    hex::encode(Sha256::digest(auth_pub))
}

/// The x-only public key of an nsec: the npub as 32 bytes.
pub fn npub_of(nsec: &[u8; 32]) -> Option<[u8; 32]> {
    let sk = SecretKey::from_byte_array(nsec).ok()?;
    let secp = Secp256k1::new();
    Some(sk.x_only_public_key(&secp).0.serialize())
}

/// The passphrase of the `cloud` sync vault (`internal/vcloud-plan.md` 4.8):
/// base64 of HKDF-SHA256(nsec, salt `veydan-cloud`, info
/// `sync-vault-passphrase/1`). The manifest of the vault does not change.
pub fn sync_vault_passphrase(nsec: &[u8; 32]) -> Zeroizing<String> {
    let okm = sync_vault_classical(nsec);
    Zeroizing::new(B64.encode(okm.as_slice()))
}

/// The 32 bytes the passphrase v1 is the base64 of: the classical half of
/// the passphrase v2.
pub fn sync_vault_classical(nsec: &[u8; 32]) -> Zeroizing<[u8; DERIVED_LEN]> {
    hkdf(nsec, CLOUD_SALT, SYNC_VAULT_PASSPHRASE_INFO)
}

/// The id of a vault as the 16 bytes its 32 hex characters spell; `None`
/// for any other text. A vault of the backend `cloud` is made by the sync
/// engine, which names it so; an id of another form has no passphrase v2.
pub fn vault_id_bytes(vault_id: &str) -> Option<[u8; VAULT_ID_LEN]> {
    if vault_id.len() != 2 * VAULT_ID_LEN {
        return None;
    }
    let mut out = [0u8; VAULT_ID_LEN];
    hex::decode_to_slice(vault_id, &mut out).ok()?;
    Some(out)
}

/// The passphrase v2 of the `cloud` sync vault of an account that has a
/// post-quantum secret (`internal/cloud-recovery.md` 14.2): base64 of
///
/// ```text
/// HKDF-SHA256(salt = "veydan-vault-pass/2",
///             ikm  = k_pq ‖ k_cl,                                  32 + 32
///             info = 0x02 ‖ npub ‖ generation (u32, big-endian) ‖ vault id,
///             32 bytes)
/// ```
///
/// `k_pq` is the label `vault/1` of the secret of that generation, `k_cl`
/// the output of the passphrase v1 ([`sync_vault_classical`]): neither the
/// nsec nor the secret is an input here, both stay in the messenger. The
/// post-quantum half comes first and everything public is in `info`, as in
/// the combiner of `crates/pq`: the passphrase is a secret while either
/// half is. The manifest of the vault does not change: it is told from a
/// vault under the passphrase v1 by trying that one.
pub fn sync_vault_passphrase_v2(
    k_pq: &[u8; DERIVED_LEN],
    k_cl: &[u8; DERIVED_LEN],
    npub: &[u8; 32],
    generation: u32,
    vault_id: &[u8; VAULT_ID_LEN],
) -> Zeroizing<String> {
    let mut ikm = Zeroizing::new([0u8; 2 * DERIVED_LEN]);
    ikm[..DERIVED_LEN].copy_from_slice(k_pq);
    ikm[DERIVED_LEN..].copy_from_slice(k_cl);
    let mut info = Vec::with_capacity(1 + 32 + 4 + VAULT_ID_LEN);
    info.push(VAULT_PASS_V2_VERSION);
    info.extend_from_slice(npub);
    info.extend_from_slice(&generation.to_be_bytes());
    info.extend_from_slice(vault_id);
    let okm = hkdf(ikm.as_slice(), VAULT_PASS_V2_SALT, &info);
    Zeroizing::new(B64.encode(okm.as_slice()))
}

/// Salt and version byte of the seal of a vault's origin.
const VAULT_ORIGIN_SALT: &[u8] = b"veydan-vault-origin/1";
const VAULT_ORIGIN_VERSION: u8 = 0x01;

/// The seal of the origin of a Veydan Cloud sync vault
/// (internal/cloud-recovery.md 14.2): what a vault says of itself — its
/// kind, the vaults it was carried over from, how many times it was made
/// anew, the ways round its passphrase — is vouched for by the secret of
/// the account, not by the key of the vault alone.
///
/// ```text
/// key = HKDF-SHA256(salt "veydan-vault-origin/1", ikm = k_pq,
///                   info = 0x01 ‖ npub ‖ generation (u32, big-endian), 32 bytes)
/// mac = HMAC-SHA256(key, claim)
/// ```
///
/// `k_pq` is the label `vault/1` of the secret of that generation, as for
/// the passphrase v2 (another salt keeps the two apart); `claim` the bytes
/// `veydan_sync::origin::Origin::claim` writes.
pub fn vault_origin_seal(k_pq: &[u8; DERIVED_LEN], npub: &[u8; 32], generation: u32, claim: &[u8]) -> [u8; 32] {
    let mut info = Vec::with_capacity(1 + 32 + 4);
    info.push(VAULT_ORIGIN_VERSION);
    info.extend_from_slice(npub);
    info.extend_from_slice(&generation.to_be_bytes());
    let key = hkdf(k_pq, VAULT_ORIGIN_SALT, &info);
    let mut out = [0u8; 32];
    // A key of 32 bytes is one HMAC takes: `new_from_slice` cannot fail.
    if let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_slice()) {
        mac.update(claim);
        out.copy_from_slice(&mac.finalize().into_bytes());
    }
    out
}

/// Whether `mac` is the seal of `claim` ([`vault_origin_seal`]), compared
/// in constant time.
pub fn vault_origin_sealed(
    k_pq: &[u8; DERIVED_LEN],
    npub: &[u8; 32],
    generation: u32,
    claim: &[u8],
    mac: &[u8],
) -> bool {
    let made = vault_origin_seal(k_pq, npub, generation, claim);
    made.as_slice().ct_eq(mac).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RK: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];

    #[test]
    fn words_roundtrip_and_match_bip39() {
        let rk = RecoveryKey::from_bytes(RK).unwrap();
        let words = rk.words();
        assert_eq!(words.split(' ').count(), 12);
        let reference = Mnemonic::from_entropy(&RK).unwrap().to_string();
        assert_eq!(words.as_str(), reference);
        assert_eq!(RecoveryKey::from_words(&words).unwrap(), rk);
        assert_eq!(rk.word_list().len(), 12);
        assert_eq!(rk.word_list().join(" "), words.as_str());
    }

    #[test]
    fn bip39_test_vector() {
        // Trezor's BIP-39 vector for 16 zero bytes.
        let rk = RecoveryKey::from_bytes([0u8; 16]).unwrap();
        assert_eq!(
            rk.words().as_str(),
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
        );
        let rk = RecoveryKey::from_bytes([0x7f; 16]).unwrap();
        assert_eq!(
            rk.words().as_str(),
            "legal winner thank year wave sausage worth useful legal winner thank yellow"
        );
    }

    #[test]
    fn parse_normalizes_case_and_whitespace() {
        let rk = RecoveryKey::from_bytes(RK).unwrap();
        let words = rk.words();
        let messy = format!("  {}\n", words.replace(' ', "   ").to_uppercase());
        assert_eq!(RecoveryKey::from_words(&messy).unwrap(), rk);
        assert_eq!(
            normalize_words(" Abandon\tABOUT  ").as_str(),
            "abandon about"
        );
    }

    #[test]
    fn parse_errors() {
        assert_eq!(
            RecoveryKey::from_words("abandon abandon"),
            Err(RkError::WordCount(2))
        );
        let fifteen = ["abandon"; 15].join(" ");
        assert_eq!(
            RecoveryKey::from_words(&fifteen),
            Err(RkError::WordCount(15))
        );
        let bad_word = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon veydan";
        assert_eq!(
            RecoveryKey::from_words(bad_word),
            Err(RkError::UnknownWord(11))
        );
        let bad_checksum = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon";
        assert_eq!(
            RecoveryKey::from_words(bad_checksum),
            Err(RkError::Checksum)
        );
    }

    #[test]
    fn generate_gives_distinct_valid_keys() {
        let a = RecoveryKey::generate().unwrap();
        let b = RecoveryKey::generate().unwrap();
        assert_ne!(a, b);
        assert!(a.escrow_auth().is_ok());
        assert_eq!(format!("{a:?}"), "RecoveryKey");
    }

    #[test]
    fn labels_are_distinct_and_deterministic() {
        let rk = RecoveryKey::from_bytes(RK).unwrap();
        let mut seen = Vec::new();
        for label in Label::ALL {
            let a = rk.derive(label);
            let b = rk.derive(label);
            assert_eq!(a, b);
            assert!(!seen.contains(&*a), "{label:?}");
            seen.push(*a);
        }
        assert!(Label::ALL
            .iter()
            .all(|l| l.info().starts_with(b"veydan-recovery/") && l.info().ends_with(b"/1")));
        // A different key gives different derivations.
        let other = RecoveryKey::from_bytes([1u8; 16]).unwrap();
        assert_ne!(other.derive(Label::EscrowEnc), rk.derive(Label::EscrowEnc));
    }

    #[test]
    fn derived_shapes() {
        let rk = RecoveryKey::from_bytes(RK).unwrap();
        assert_eq!(rk.share_commit(), rk.derive(Label::ShareCommit)[..16]);
        assert_eq!(*rk.share_mac_key(), *rk.derive(Label::ShareMac));
        assert_eq!(*rk.escrow_enc(), *rk.derive(Label::EscrowEnc));
        let wrap = rk.lock_wrap_input();
        assert_eq!(wrap.len(), 64);
        assert_eq!(
            hex::decode(wrap.as_str()).unwrap(),
            rk.derive(Label::LockWrap).to_vec()
        );
    }

    #[test]
    fn auth_key_and_escrow_address() {
        let rk = RecoveryKey::from_bytes(RK).unwrap();
        let auth = rk.escrow_auth().unwrap();
        assert_eq!(auth.secret_bytes(), &*rk.derive(Label::EscrowAuth));
        let pub_from_sk = {
            let secp = Secp256k1::new();
            auth.secret_key()
                .unwrap()
                .x_only_public_key(&secp)
                .0
                .serialize()
        };
        assert_eq!(auth.public_x_only(), pub_from_sk);
        let address = auth.escrow_address();
        assert_eq!(address.len(), 64);
        assert_eq!(address, escrow_address(&auth.public_x_only()));
        assert_eq!(address, hex::encode(Sha256::digest(auth.public_x_only())));
        assert_eq!(format!("{auth:?}"), "AuthKey");
    }

    #[test]
    fn npub_of_nsec() {
        let nsec = [0x42u8; 32];
        let npub = npub_of(&nsec).unwrap();
        let secp = Secp256k1::new();
        let expected = SecretKey::from_byte_array(&nsec)
            .unwrap()
            .x_only_public_key(&secp)
            .0
            .serialize();
        assert_eq!(npub, expected);
        assert!(npub_of(&[0u8; 32]).is_none());
    }

    #[test]
    fn sync_vault_passphrase_vector() {
        let nsec = [0x42u8; 32];
        let a = sync_vault_passphrase(&nsec);
        let b = sync_vault_passphrase(&nsec);
        assert_eq!(a, b);
        // 32 bytes in standard base64 with padding.
        assert_eq!(a.len(), 44);
        assert!(a.ends_with('='));
        let raw = B64.decode(a.as_str()).unwrap();
        assert_eq!(raw.len(), 32);
        assert_eq!(
            raw,
            hkdf(&nsec, b"veydan-cloud", b"sync-vault-passphrase/1").to_vec()
        );
        assert_ne!(sync_vault_passphrase(&[0x43u8; 32]), a);
    }

    #[derive(serde::Deserialize)]
    struct VaultPassGolden {
        inputs: VaultPassInputs,
        k_cl_hex: String,
        k_pq_hex: String,
        passphrase_v1: String,
        vectors: Vec<VaultPassVector>,
    }

    #[derive(serde::Deserialize)]
    struct VaultPassInputs {
        nsec_hex: String,
        pqs_hex: String,
        npub_hex: String,
        vault_id: String,
    }

    #[derive(serde::Deserialize)]
    struct VaultPassVector {
        generation: u32,
        okm_hex: String,
        passphrase: String,
    }

    fn arr<const N: usize>(hex_text: &str) -> [u8; N] {
        let mut out = [0u8; N];
        hex::decode_to_slice(hex_text, &mut out).unwrap();
        out
    }

    /// `golden/vault-pass-v2.json`: the construction by its fixed vectors,
    /// and that each of the five inputs changes the passphrase.
    #[test]
    fn vault_pass_v2_vectors() {
        let g: VaultPassGolden = serde_json::from_str(include_str!("../golden/vault-pass-v2.json")).unwrap();
        let nsec: [u8; 32] = arr(&g.inputs.nsec_hex);
        let pqs: [u8; 32] = arr(&g.inputs.pqs_hex);
        let npub: [u8; 32] = arr(&g.inputs.npub_hex);
        assert_eq!(npub_of(&nsec).unwrap(), npub);
        let vault = vault_id_bytes(&g.inputs.vault_id).unwrap();

        // The two halves: the output of the passphrase v1, and the label
        // `vault/1` of the secret as `crates/pq` derives it.
        let k_cl = sync_vault_classical(&nsec);
        assert_eq!(hex::encode(k_cl.as_slice()), g.k_cl_hex);
        assert_eq!(sync_vault_passphrase(&nsec).as_str(), g.passphrase_v1);
        let k_pq = vault_key(&pqs);
        assert_eq!(hex::encode(k_pq.as_slice()), g.k_pq_hex);

        assert!(g.vectors.iter().any(|v| v.generation == 1));
        // A generation whose bytes tell the two byte orders apart.
        assert!(g.vectors.iter().any(|v| v.generation == 65536));
        for v in &g.vectors {
            let made = sync_vault_passphrase_v2(&k_pq, &k_cl, &npub, v.generation, &vault);
            assert_eq!(made.as_str(), v.passphrase, "generation {}", v.generation);
            assert_eq!(hex::encode(B64.decode(made.as_str()).unwrap()), v.okm_hex);
            assert_eq!(made.len(), 44);
            assert_ne!(made.as_str(), g.passphrase_v1);
        }

        let base = sync_vault_passphrase_v2(&k_pq, &k_cl, &npub, 1, &vault);
        let mut other = *k_pq;
        other[0] ^= 1;
        assert_ne!(sync_vault_passphrase_v2(&other, &k_cl, &npub, 1, &vault), base);
        let mut other = *k_cl;
        other[31] ^= 1;
        assert_ne!(sync_vault_passphrase_v2(&k_pq, &other, &npub, 1, &vault), base);
        let mut other = npub;
        other[7] ^= 1;
        assert_ne!(sync_vault_passphrase_v2(&k_pq, &k_cl, &other, 1, &vault), base);
        assert_ne!(sync_vault_passphrase_v2(&k_pq, &k_cl, &npub, 2, &vault), base);
        let mut other = vault;
        other[15] ^= 1;
        assert_ne!(sync_vault_passphrase_v2(&k_pq, &k_cl, &npub, 1, &other), base);
        // The halves do not commute.
        assert_ne!(sync_vault_passphrase_v2(&k_cl, &k_pq, &npub, 1, &vault), base);
    }

    #[derive(serde::Deserialize)]
    struct OriginSealGolden {
        inputs: OriginSealInputs,
        k_pq_hex: String,
        vectors: Vec<OriginSealVector>,
    }

    #[derive(serde::Deserialize)]
    struct OriginSealInputs {
        pqs_hex: String,
        npub_hex: String,
    }

    #[derive(serde::Deserialize)]
    struct OriginSealVector {
        generation: u32,
        claim_hex: String,
        mac_hex: String,
    }

    /// `golden/vault-origin-seal.json`: the seal by its fixed vectors, and
    /// that the secret, the account, the generation and every byte of the
    /// claim change it.
    #[test]
    fn vault_origin_seal_vectors() {
        let g: OriginSealGolden = serde_json::from_str(include_str!("../golden/vault-origin-seal.json")).unwrap();
        let pqs: [u8; 32] = arr(&g.inputs.pqs_hex);
        let npub: [u8; 32] = arr(&g.inputs.npub_hex);
        let k_pq = vault_key(&pqs);
        assert_eq!(hex::encode(k_pq.as_slice()), g.k_pq_hex);
        assert!(g.vectors.iter().any(|v| v.generation == 65536));
        for v in &g.vectors {
            let claim = hex::decode(&v.claim_hex).unwrap();
            let mac = vault_origin_seal(&k_pq, &npub, v.generation, &claim);
            assert_eq!(hex::encode(mac), v.mac_hex, "generation {}", v.generation);
            assert!(vault_origin_sealed(&k_pq, &npub, v.generation, &claim, &mac));
            assert!(!vault_origin_sealed(&k_pq, &npub, v.generation, &claim, &mac[..31]));
            assert!(!vault_origin_sealed(&k_pq, &npub, v.generation + 1, &claim, &mac));
            let mut other = *k_pq;
            other[0] ^= 1;
            assert!(!vault_origin_sealed(&other, &npub, v.generation, &claim, &mac));
            let mut other = npub;
            other[31] ^= 1;
            assert!(!vault_origin_sealed(&k_pq, &other, v.generation, &claim, &mac));
            for at in 0..claim.len() {
                let mut other = claim.clone();
                other[at] ^= 1;
                assert!(!vault_origin_sealed(&k_pq, &npub, v.generation, &other, &mac), "byte {at}");
            }
        }
        // The key of the seal is not the passphrase of the vault.
        let v = &g.vectors[0];
        let k_cl = [0u8; 32];
        let passphrase = sync_vault_passphrase_v2(&k_pq, &k_cl, &npub, v.generation, &[0u8; 16]);
        assert_ne!(hex::encode(B64.decode(passphrase.as_str()).unwrap()), v.mac_hex);
    }

    #[test]
    fn vault_id_is_32_hex_characters() {
        assert_eq!(vault_id_bytes("000102030405060708090a0b0c0d0e0f").unwrap()[15], 0x0f);
        assert!(vault_id_bytes("3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c").is_none());
        assert!(vault_id_bytes("0001").is_none());
        assert!(vault_id_bytes("zz0102030405060708090a0b0c0d0e0f").is_none());
    }
}
