// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Pure key functions over `nostr::Keys`. No I/O, no storage.
//!
//! The backup of the key is one of two strings under one password. An
//! account without a post-quantum secret gets the NIP-49 `ncryptsec1…` it
//! always got, which any Nostr app reads. An account with one gets
//! `vbackup1…` (backup v2, `internal/pq-plan.md` D7), which carries the
//! nsec, the secret and its generation, and which is ours alone:
//!
//! ```text
//! string    = bech32("vbackup", bytes)          BIP-173, as NIP-19; lower case; 216 characters
//! bytes     = header ‖ ct                        126 bytes
//! header    = 0x02 ‖ log_n ‖ salt(16) ‖ nonce(24)
//! key       = scrypt(NFKC(password), salt, N = 2^log_n, r = 8, p = 1, 32 bytes)       as NIP-49
//! ct        = XChaCha20-Poly1305(key, nonce, aad, plaintext)                          84 bytes
//! aad       = "veydan-backup/2" ‖ header
//! plaintext = nsec(32) ‖ gen (u32, big-endian, at least 1) ‖ pqs(32)                  68 bytes
//! ```
//!
//! The KDF, its cost and the cipher are NIP-49's. What is not: the prefix
//! (a Nostr app must not take the string for a key it can import, and
//! having imported the nsec alone call the account restored); the "key
//! security" byte, which NIP-49 authenticates and which this app always
//! wrote as "unknown" and never read; and the AAD, which here is a label
//! with the version and everything of the string that is not ciphertext.

use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32, Hrp};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use messenger_core::{MessengerError, Result};
use nostr::nips::nip06::FromMnemonic;
use nostr::nips::nip49::{EncryptedSecretKey, KeySecurity};
use nostr::key::{Keys, SecretKey};
use nostr::nips::nip19::{FromBech32, ToBech32};
use unicode_normalization::UnicodeNormalization;
use zeroize::Zeroizing;

/// The prefix of a backup v2: `vbackup1…`.
pub const BACKUP_HRP: &str = "vbackup";
/// The first byte of a backup v2 and the number in the label of its AAD.
pub const BACKUP_VERSION: u8 = 2;
pub const BACKUP_AAD: &[u8] = b"veydan-backup/2";
/// The scrypt cost of a backup this app writes: 64 MiB, as its NIP-49
/// backups.
pub const BACKUP_LOG_N: u8 = 16;
/// The largest scrypt cost a reader runs (256 MiB): the byte is in the
/// open, and a string nobody of ours wrote must not be able to ask for
/// more. The ceiling `nostr` puts on NIP-49.
pub const BACKUP_MAX_LOG_N: u8 = 18;
/// The length of the post-quantum secret of an account.
pub const BACKUP_PQS_LEN: usize = 32;
/// The length of a backup v2 string.
pub const BACKUP_STRING_LEN: usize = 216;

/// [`decrypt_backup`], [`decrypt_ncryptsec`] (`Crypto`): the password does
/// not open the backup, or a character of it was changed — one error for
/// both. The screens word it by its code (`crate::error_code`).
pub const ERR_WRONG_PASSWORD: &str = "wrong password or corrupted backup";
/// [`decrypt_ncryptsec`] (`Invalid`): the string is not an `ncryptsec1…`.
pub const ERR_NOT_NCRYPTSEC_PREFIX: &str = "backup must start with ncryptsec1";
/// [`decrypt_ncryptsec`] (`Invalid`): `ncryptsec1…` that NIP-49 does not read.
pub const ERR_NOT_NCRYPTSEC: &str = "not a valid ncryptsec";
/// [`decrypt_backup`] (`Invalid`): neither prefix of a backup.
pub const ERR_NOT_BACKUP_PREFIX: &str = "backup must start with ncryptsec1 or vbackup1";
/// [`decrypt_backup`] (`Invalid`): `vbackup1…` that is not of the form, or
/// whose opened bytes are not what a writer of ours seals.
pub const ERR_NOT_VBACKUP: &str = "not a valid vbackup";
/// The errors (`Invalid`) of a string that is no backup at all: the screens
/// word them as one (`crate::error_code`). A backup of another version or
/// of a cost out of range is not among them.
pub const ERR_NOT_A_BACKUP: [&str; 4] = [
    ERR_NOT_NCRYPTSEC_PREFIX,
    ERR_NOT_NCRYPTSEC,
    ERR_NOT_BACKUP_PREFIX,
    ERR_NOT_VBACKUP,
];

const BACKUP_SALT_LEN: usize = 16;
const BACKUP_NONCE_LEN: usize = 24;
const BACKUP_HEADER_LEN: usize = 2 + BACKUP_SALT_LEN + BACKUP_NONCE_LEN;
const BACKUP_PLAIN_LEN: usize = 32 + 4 + BACKUP_PQS_LEN;
const BACKUP_BYTES_LEN: usize = BACKUP_HEADER_LEN + BACKUP_PLAIN_LEN + 16;

pub fn generate() -> Keys {
    Keys::generate()
}

/// Accepts `nsec1…` or 64-char hex.
pub fn parse_secret(input: &str) -> Result<Keys> {
    let s = input.trim();
    if s.is_empty() {
        return Err(MessengerError::Invalid("secret key is empty".into()));
    }
    Keys::parse(s).map_err(|_| MessengerError::Invalid("not a valid nsec or hex secret key".into()))
}

pub fn from_secret_bytes(bytes: &[u8]) -> Result<Keys> {
    let sk = SecretKey::from_slice(bytes)
        .map_err(|_| MessengerError::Crypto("secret key must be 32 bytes".into()))?;
    Ok(Keys::new(sk))
}

/// NIP-06: BIP-39 mnemonic (+ optional passphrase) → key pair, account 0.
pub fn from_mnemonic(mnemonic: &str, passphrase: &str) -> Result<Keys> {
    let words = mnemonic.split_whitespace().collect::<Vec<_>>().join(" ");
    if words.is_empty() {
        return Err(MessengerError::Invalid("mnemonic is empty".into()));
    }
    let pass = if passphrase.is_empty() { None } else { Some(passphrase.to_string()) };
    Keys::from_mnemonic(words, pass)
        .map_err(|_| MessengerError::Invalid("not a valid BIP-39 mnemonic".into()))
}

pub fn npub(keys: &Keys) -> String {
    keys.public_key().to_bech32().expect("bech32 encoding of a public key cannot fail")
}

pub fn nsec(keys: &Keys) -> String {
    keys.secret_key().to_bech32().expect("bech32 encoding of a secret key cannot fail")
}

/// NIP-49 backup string. `log_n` is the scrypt cost exponent; 16 for real
/// backups, small values only in tests.
pub fn encrypt_ncryptsec(keys: &Keys, password: &str, log_n: u8) -> Result<String> {
    if password.is_empty() {
        return Err(MessengerError::Invalid("backup password is empty".into()));
    }
    let enc = EncryptedSecretKey::new(keys.secret_key(), password, log_n, KeySecurity::Unknown)
        .map_err(|e| MessengerError::Crypto(e.to_string()))?;
    enc.to_bech32().map_err(|e| MessengerError::Crypto(e.to_string()))
}

pub fn decrypt_ncryptsec(ncryptsec: &str, password: &str) -> Result<Keys> {
    let s = ncryptsec.trim();
    if !s.starts_with("ncryptsec1") {
        return Err(MessengerError::Invalid(ERR_NOT_NCRYPTSEC_PREFIX.into()));
    }
    let enc = EncryptedSecretKey::from_bech32(s)
        .map_err(|_| MessengerError::Invalid(ERR_NOT_NCRYPTSEC.into()))?;
    let sk = enc
        .decrypt(password)
        .map_err(|_| MessengerError::Crypto(ERR_WRONG_PASSWORD.into()))?;
    Ok(Keys::new(sk))
}

/// The backup of an account under `password`: with the post-quantum
/// secret and its generation, a backup v2 (`vbackup1…`); without one, the
/// NIP-49 `ncryptsec1…` an account always got. The scrypt cost is
/// [`BACKUP_LOG_N`].
pub fn encrypt_backup(
    keys: &Keys,
    pq: Option<(&[u8; BACKUP_PQS_LEN], u32)>,
    password: &str,
) -> Result<String> {
    encrypt_backup_with(keys, pq, password, BACKUP_LOG_N)
}

/// `encrypt_backup` with the scrypt cost given: [`BACKUP_LOG_N`] for real
/// backups, small values only in tests.
pub fn encrypt_backup_with(
    keys: &Keys,
    pq: Option<(&[u8; BACKUP_PQS_LEN], u32)>,
    password: &str,
    log_n: u8,
) -> Result<String> {
    let Some((pqs, generation)) = pq else {
        return encrypt_ncryptsec(keys, password, log_n);
    };
    let mut salt = [0u8; BACKUP_SALT_LEN];
    let mut nonce = [0u8; BACKUP_NONCE_LEN];
    getrandom::fill(&mut salt).map_err(|e| MessengerError::Crypto(e.to_string()))?;
    getrandom::fill(&mut nonce).map_err(|e| MessengerError::Crypto(e.to_string()))?;
    seal_backup(keys, pqs, generation, password, log_n, salt, nonce)
}

/// Opens either backup with its password: the keys, and the post-quantum
/// secret with its generation when the string is a backup v2. `None` is
/// an `ncryptsec`, which has no place for the secret: whether the account
/// has one is not known from it.
#[allow(clippy::type_complexity)]
pub fn decrypt_backup(
    text: &str,
    password: &str,
) -> Result<(Keys, Option<(Zeroizing<[u8; BACKUP_PQS_LEN]>, u32)>)> {
    let s = text.trim();
    if s.starts_with("ncryptsec1") {
        return Ok((decrypt_ncryptsec(s, password)?, None));
    }
    if !s.starts_with("vbackup1") {
        return Err(MessengerError::Invalid(ERR_NOT_BACKUP_PREFIX.into()));
    }
    let (keys, pqs, generation) = open_backup(s, password)?;
    Ok((keys, Some((pqs, generation))))
}

/// The key of a backup v2: scrypt of the NFKC form of the password, as
/// NIP-49 derives its own.
fn backup_key(password: &str, salt: &[u8; BACKUP_SALT_LEN], log_n: u8) -> Result<Zeroizing<[u8; 32]>> {
    let password: Zeroizing<String> = Zeroizing::new(password.nfkc().collect());
    let params =
        scrypt::Params::new(log_n, 8, 1).map_err(|_| MessengerError::Invalid("backup scrypt cost is out of range".into()))?;
    let mut key = Zeroizing::new([0u8; 32]);
    scrypt::scrypt(password.as_bytes(), salt, &params, key.as_mut_slice())
        .map_err(|e| MessengerError::Crypto(e.to_string()))?;
    Ok(key)
}

fn backup_header(log_n: u8, salt: &[u8; BACKUP_SALT_LEN], nonce: &[u8; BACKUP_NONCE_LEN]) -> [u8; BACKUP_HEADER_LEN] {
    let mut header = [0u8; BACKUP_HEADER_LEN];
    header[0] = BACKUP_VERSION;
    header[1] = log_n;
    header[2..2 + BACKUP_SALT_LEN].copy_from_slice(salt);
    header[2 + BACKUP_SALT_LEN..].copy_from_slice(nonce);
    header
}

/// The label and the open header: everything of the string that is not
/// ciphertext.
fn backup_aad(header: &[u8; BACKUP_HEADER_LEN]) -> Vec<u8> {
    [BACKUP_AAD, header.as_slice()].concat()
}

/// A backup v2 with the salt and the nonce given. Private: a nonce is
/// never the caller's to choose, and the fixed vector of the tests is made
/// here.
fn seal_backup(
    keys: &Keys,
    pqs: &[u8; BACKUP_PQS_LEN],
    generation: u32,
    password: &str,
    log_n: u8,
    salt: [u8; BACKUP_SALT_LEN],
    nonce: [u8; BACKUP_NONCE_LEN],
) -> Result<String> {
    if generation == 0 {
        return Err(MessengerError::Invalid("the generation of the secret starts at 1".into()));
    }
    let mut plaintext = Zeroizing::new([0u8; BACKUP_PLAIN_LEN]);
    plaintext[..32].copy_from_slice(keys.secret_key().as_secret_bytes());
    plaintext[32..36].copy_from_slice(&generation.to_be_bytes());
    plaintext[36..].copy_from_slice(pqs);
    seal_backup_plaintext(plaintext.as_slice(), password, log_n, salt, nonce)
}

fn seal_backup_plaintext(
    plaintext: &[u8],
    password: &str,
    log_n: u8,
    salt: [u8; BACKUP_SALT_LEN],
    nonce: [u8; BACKUP_NONCE_LEN],
) -> Result<String> {
    if password.is_empty() {
        return Err(MessengerError::Invalid("backup password is empty".into()));
    }
    // What a reader would refuse is not written.
    if log_n > BACKUP_MAX_LOG_N {
        return Err(MessengerError::Invalid("backup scrypt cost is out of range".into()));
    }
    let header = backup_header(log_n, &salt, &nonce);
    let key = backup_key(password, &salt, log_n)?;
    let ct = XChaCha20Poly1305::new(key.as_slice().into())
        .encrypt(&XNonce::from(nonce), Payload { msg: plaintext, aad: &backup_aad(&header) })
        .map_err(|_| MessengerError::Crypto("backup encryption failed".into()))?;
    let bytes = [header.as_slice(), ct.as_slice()].concat();
    bech32::encode::<Bech32>(Hrp::parse_unchecked(BACKUP_HRP), &bytes).map_err(|e| MessengerError::Crypto(e.to_string()))
}

/// The bytes of a backup v2 string: BIP-173 bech32 (not bech32m) in lower
/// case under the prefix `vbackup`, the padding of the last character
/// zero, 126 bytes. One string for one sequence of bytes.
fn backup_bytes(s: &str) -> Result<Vec<u8>> {
    let invalid = || MessengerError::Invalid(ERR_NOT_VBACKUP.into());
    if s.len() != BACKUP_STRING_LEN || s.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(invalid());
    }
    let checked = CheckedHrpstring::new::<Bech32>(s).map_err(|_| invalid())?;
    if checked.hrp() != Hrp::parse_unchecked(BACKUP_HRP) {
        return Err(invalid());
    }
    checked.validate_segwit_padding().map_err(|_| invalid())?;
    let bytes: Vec<u8> = checked.byte_iter().collect();
    if bytes.len() != BACKUP_BYTES_LEN {
        return Err(invalid());
    }
    Ok(bytes)
}

/// Opens a backup v2. The form, the version and the cost are checked
/// before any work; a wrong password and a changed character both end in
/// the same error.
fn open_backup(s: &str, password: &str) -> Result<(Keys, Zeroizing<[u8; BACKUP_PQS_LEN]>, u32)> {
    let bytes = backup_bytes(s)?;
    if bytes[0] != BACKUP_VERSION {
        return Err(MessengerError::Invalid(format!("backup version {} is not supported", bytes[0])));
    }
    let log_n = bytes[1];
    if log_n > BACKUP_MAX_LOG_N {
        return Err(MessengerError::Invalid("backup scrypt cost is out of range".into()));
    }
    let mut header = [0u8; BACKUP_HEADER_LEN];
    header.copy_from_slice(&bytes[..BACKUP_HEADER_LEN]);
    let mut salt = [0u8; BACKUP_SALT_LEN];
    salt.copy_from_slice(&header[2..2 + BACKUP_SALT_LEN]);
    let mut nonce = [0u8; BACKUP_NONCE_LEN];
    nonce.copy_from_slice(&header[2 + BACKUP_SALT_LEN..]);
    let key = backup_key(password, &salt, log_n)?;
    let plaintext = Zeroizing::new(
        XChaCha20Poly1305::new(key.as_slice().into())
            .decrypt(
                &XNonce::from(nonce),
                Payload { msg: &bytes[BACKUP_HEADER_LEN..], aad: &backup_aad(&header) },
            )
            .map_err(|_| MessengerError::Crypto(ERR_WRONG_PASSWORD.into()))?,
    );
    // The tag held: what follows is what a writer of ours sealed.
    let invalid = || MessengerError::Invalid(ERR_NOT_VBACKUP.into());
    if plaintext.len() != BACKUP_PLAIN_LEN {
        return Err(invalid());
    }
    let keys = from_secret_bytes(&plaintext[..32]).map_err(|_| invalid())?;
    let generation = u32::from_be_bytes([plaintext[32], plaintext[33], plaintext[34], plaintext[35]]);
    if generation == 0 {
        return Err(invalid());
    }
    let mut pqs = Zeroizing::new([0u8; BACKUP_PQS_LEN]);
    pqs.copy_from_slice(&plaintext[36..]);
    Ok((keys, pqs, generation))
}

#[cfg(test)]
mod tests {
    use super::*;

    // NIP-06 test vector.
    const MNEMONIC: &str = "leader monkey parrot ring guide accident before fence cannon height naive bean";
    const MNEMONIC_HEX: &str = "7f7ff03d123792d6ac594bfa67bf6d0c0ab55b6b1fdb6249303fe861f1ccba9a";
    const MNEMONIC_NPUB: &str = "npub1zutzeysacnf9rru6zqwmxd54mud0k44tst6l70ja5mhv8jjumytsd2x7nu";

    #[test]
    fn generate_gives_distinct_keys() {
        let a = generate();
        let b = generate();
        assert_ne!(a.public_key(), b.public_key());
        assert!(npub(&a).starts_with("npub1"));
        assert!(nsec(&a).starts_with("nsec1"));
    }

    #[test]
    fn parse_secret_accepts_nsec_and_hex() {
        let k = generate();
        let from_nsec = parse_secret(&format!("  {}  ", nsec(&k))).unwrap();
        let from_hex = parse_secret(&k.secret_key().to_secret_hex()).unwrap();
        assert_eq!(from_nsec.public_key(), k.public_key());
        assert_eq!(from_hex.public_key(), k.public_key());
        assert!(parse_secret("").is_err());
        assert!(parse_secret("nsec1notakey").is_err());
        assert!(parse_secret(&npub(&k)).is_err());
    }

    #[test]
    fn secret_bytes_roundtrip() {
        let k = generate();
        let back = from_secret_bytes(&k.secret_key().to_secret_bytes()).unwrap();
        assert_eq!(back.public_key(), k.public_key());
        assert!(from_secret_bytes(&[1u8; 31]).is_err());
    }

    #[test]
    fn nip06_vector() {
        let k = from_mnemonic(MNEMONIC, "").unwrap();
        assert_eq!(k.secret_key().to_secret_hex(), MNEMONIC_HEX);
        assert_eq!(npub(&k), MNEMONIC_NPUB);
        assert!(from_mnemonic("", "").is_err());
        assert!(from_mnemonic("not a valid mnemonic at all", "").is_err());
    }

    #[test]
    fn ncryptsec_roundtrip_and_wrong_password() {
        let k = generate();
        let enc = encrypt_ncryptsec(&k, "correct horse", 8).unwrap();
        assert!(enc.starts_with("ncryptsec1"));
        let back = decrypt_ncryptsec(&enc, "correct horse").unwrap();
        assert_eq!(back.public_key(), k.public_key());
        assert!(decrypt_ncryptsec(&enc, "wrong").is_err());
        assert!(decrypt_ncryptsec("nsec1abc", "x").is_err());
        assert!(encrypt_ncryptsec(&k, "", 8).is_err());
    }

    // The backup password is normalized (NIP-49, NFKC) on both sides, so a
    // keyboard that types a letter composed or decomposed, or in fullwidth
    // form, still opens the backup. Pinned here in case the nostr crate is
    // bumped or replaced.
    #[test]
    fn ncryptsec_password_is_unicode_normalized() {
        let k = generate();
        let composed = "пароль-\u{0439}";
        let decomposed = "пароль-\u{0438}\u{0306}";
        assert_ne!(composed, decomposed);
        let enc = encrypt_ncryptsec(&k, composed, 8).unwrap();
        let back = decrypt_ncryptsec(&enc, decomposed).unwrap();
        assert_eq!(back.public_key(), k.public_key());

        let enc = encrypt_ncryptsec(&k, "\u{ff50}\u{ff41}\u{ff53}\u{ff53}word123", 8).unwrap();
        let back = decrypt_ncryptsec(&enc, "password123").unwrap();
        assert_eq!(back.public_key(), k.public_key());
        assert!(decrypt_ncryptsec(&enc, "Password123").is_err());
    }

    // ── Backup v2 ───────────────────────────────────────────────────────

    use bech32::primitives::iter::{ByteIterExt, Fe32IterExt};
    use bech32::{Bech32m, Fe32};

    const PASSWORD: &str = "correct horse battery staple";
    const GENERATION: u32 = 2;
    const SALT: [u8; 16] = [0x11; 16];
    const NONCE: [u8; 24] = [0x22; 24];
    /// Small: the form is under test, not the cost.
    const FAST: u8 = 4;

    /// 0x50, 0x51, … 0x6f, as in `crates/recovery/golden/recovery-v2.json`.
    fn pqs() -> [u8; 32] {
        std::array::from_fn(|i| 0x50 + i as u8)
    }

    fn vector_keys() -> Keys {
        from_mnemonic(MNEMONIC, "").unwrap()
    }

    /// The bytes of a string under any prefix and either checksum.
    fn bytes_of(s: &str) -> Vec<u8> {
        bech32::decode(s).unwrap().1
    }

    fn vbackup_of(bytes: &[u8]) -> String {
        bech32::encode::<Bech32>(Hrp::parse_unchecked(BACKUP_HRP), bytes).unwrap()
    }

    /// The fixed vector of backup v2: these inputs give this string, on
    /// every platform and in every later version. The real cost (2^16).
    /// Recomputed by other code: `crates/recovery/golden/check-openssl.py`.
    const VECTOR: &str = "vbackup1qggpzyg3zyg3zyg3zyg3zyg3zyg3zg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg39ps7qczt92df97ruwyswhn2jwnqc2x6qk5c34uv408d38s84fvn9emvewyg2fm28v7glx2fnxtgkhr78lkk62l6cgvs3nzfk8fzzht3nndar3cgj0ud39nzvr0jzemctadt5vcsf5stfz";

    #[test]
    fn backup_v2_fixed_vector() {
        let keys = vector_keys();
        assert_eq!(keys.secret_key().to_secret_hex(), MNEMONIC_HEX);
        let made = seal_backup(&keys, &pqs(), GENERATION, PASSWORD, BACKUP_LOG_N, SALT, NONCE).unwrap();
        assert_eq!(made, VECTOR);
        assert_eq!(VECTOR.len(), BACKUP_STRING_LEN);
        assert!(VECTOR.starts_with("vbackup1"));
        let bytes = bytes_of(VECTOR);
        assert_eq!(bytes.len(), 126);
        assert_eq!(bytes[..2], [0x02, 16]);
        assert_eq!(bytes[2..18], SALT);
        assert_eq!(bytes[18..42], NONCE);
        let (back, pq) = decrypt_backup(VECTOR, PASSWORD).unwrap();
        assert_eq!(back.public_key(), keys.public_key());
        assert_eq!(npub(&back), MNEMONIC_NPUB);
        let (secret, generation) = pq.unwrap();
        assert_eq!((*secret, generation), (pqs(), GENERATION));
    }

    #[test]
    fn backup_v2_roundtrip_and_wrong_password() {
        let k = generate();
        let enc = encrypt_backup_with(&k, Some((&pqs(), 7)), "correct horse", FAST).unwrap();
        assert!(enc.starts_with("vbackup1"));
        assert_eq!(enc.len(), BACKUP_STRING_LEN);
        assert_eq!(enc, enc.to_lowercase());
        let (back, pq) = decrypt_backup(&format!("  {enc}\n"), "correct horse").unwrap();
        assert_eq!(back.public_key(), k.public_key());
        let (secret, generation) = pq.unwrap();
        assert_eq!((*secret, generation), (pqs(), 7));
        assert!(matches!(decrypt_backup(&enc, "wrong"), Err(MessengerError::Crypto(_))));
        // Fresh salt and nonce every time.
        let again = encrypt_backup_with(&k, Some((&pqs(), 7)), "correct horse", FAST).unwrap();
        assert_ne!(bytes_of(&again)[2..42], bytes_of(&enc)[2..42]);
        // What is refused before anything is sealed.
        assert!(matches!(encrypt_backup_with(&k, Some((&pqs(), 7)), "", FAST), Err(MessengerError::Invalid(_))));
        assert!(matches!(encrypt_backup_with(&k, Some((&pqs(), 0)), "pw", FAST), Err(MessengerError::Invalid(_))));
        assert!(matches!(
            encrypt_backup_with(&k, Some((&pqs(), 7)), "pw", BACKUP_MAX_LOG_N + 1),
            Err(MessengerError::Invalid(_))
        ));
        // The largest generation.
        let enc = encrypt_backup_with(&k, Some((&pqs(), u32::MAX)), "pw", FAST).unwrap();
        assert_eq!(decrypt_backup(&enc, "pw").unwrap().1.unwrap().1, u32::MAX);
    }

    // An account without the secret gets the NIP-49 string it always got,
    // and `decrypt_backup` reads it as an account without one.
    #[test]
    fn backup_without_the_secret_is_an_ncryptsec() {
        let k = generate();
        let enc = encrypt_backup_with(&k, None, "correct horse", 8).unwrap();
        assert!(enc.starts_with("ncryptsec1"));
        assert_eq!(decrypt_ncryptsec(&enc, "correct horse").unwrap().public_key(), k.public_key());
        let (back, pq) = decrypt_backup(&enc, "correct horse").unwrap();
        assert_eq!(back.public_key(), k.public_key());
        assert!(pq.is_none());
        assert!(decrypt_backup(&enc, "wrong").is_err());
        assert!(encrypt_backup_with(&k, None, "", 8).is_err());
        // Neither kind of backup.
        assert!(matches!(decrypt_backup(&nsec(&k), "x"), Err(MessengerError::Invalid(_))));
        assert!(matches!(decrypt_backup("", "x"), Err(MessengerError::Invalid(_))));
    }

    // The two strings never pass for one another: not ours through the
    // NIP-49 path, not our bytes under the NIP-49 prefix in a Nostr
    // library, not NIP-49's bytes under our prefix.
    #[test]
    fn backup_v2_is_not_an_ncryptsec_and_the_reverse() {
        let k = generate();
        let ours = encrypt_backup_with(&k, Some((&pqs(), 1)), "pw", FAST).unwrap();
        assert!(matches!(decrypt_ncryptsec(&ours, "pw"), Err(MessengerError::Invalid(_))));
        assert!(EncryptedSecretKey::from_bech32(&ours).is_err());
        let as_ncryptsec = bech32::encode::<Bech32>(Hrp::parse_unchecked("ncryptsec"), &bytes_of(&ours)).unwrap();
        assert!(as_ncryptsec.starts_with("ncryptsec1"));
        assert!(EncryptedSecretKey::from_bech32(&as_ncryptsec).is_err());
        assert!(decrypt_ncryptsec(&as_ncryptsec, "pw").is_err());
        assert!(decrypt_backup(&as_ncryptsec, "pw").is_err());

        let theirs = encrypt_ncryptsec(&k, "pw", FAST).unwrap();
        let as_vbackup = vbackup_of(&bytes_of(&theirs));
        assert!(as_vbackup.starts_with("vbackup1"));
        assert!(matches!(decrypt_backup(&as_vbackup, "pw"), Err(MessengerError::Invalid(_))));
    }

    #[test]
    fn backup_v2_strict_form() {
        let k = generate();
        let good = seal_backup(&k, &pqs(), 3, "pw", FAST, SALT, NONCE).unwrap();
        let bytes = bytes_of(&good);
        assert!(decrypt_backup(&good, "pw").is_ok());
        let invalid = |s: &str| matches!(decrypt_backup(s, "pw"), Err(MessengerError::Invalid(_)));
        let crypto = |s: &str| matches!(decrypt_backup(s, "pw"), Err(MessengerError::Crypto(_)));

        // Another version, said before the key is derived: a cost no
        // reader runs beside it does not get its say.
        for v in [0u8, 1, 3, 0x50] {
            let mut b = bytes.clone();
            b[0] = v;
            assert!(invalid(&vbackup_of(&b)), "{v}");
            b[1] = 60;
            match decrypt_backup(&vbackup_of(&b), "pw") {
                Err(MessengerError::Invalid(m)) => assert!(m.contains("version"), "{m}"),
                other => panic!("{other:?}"),
            }
        }
        // A cost above the ceiling, refused before any work; one under it
        // that is not the one sealed is another key.
        for log_n in [BACKUP_MAX_LOG_N + 1, 40, 64, 255] {
            let mut b = bytes.clone();
            b[1] = log_n;
            assert!(invalid(&vbackup_of(&b)), "{log_n}");
        }
        let mut b = bytes.clone();
        b[1] = FAST + 1;
        assert!(crypto(&vbackup_of(&b)));
        // Cost 0 is no scrypt at all.
        let mut b = bytes.clone();
        b[1] = 0;
        assert!(decrypt_backup(&vbackup_of(&b), "pw").is_err());
        // A changed byte of the salt, the nonce, the ciphertext, the tag.
        for at in [2, 17, 18, 41, 42, 73, 109, 110, 125] {
            let mut b = bytes.clone();
            b[at] ^= 1;
            assert!(crypto(&vbackup_of(&b)), "{at}");
        }
        // A byte less, a byte more, nothing.
        assert!(invalid(&vbackup_of(&bytes[..125])));
        assert!(invalid(&vbackup_of(&[bytes.as_slice(), &[0]].concat())));
        assert!(invalid(&vbackup_of(&[])));
        // The other checksum, the upper case BIP-173 allows, a changed
        // character, another prefix of the same length.
        let hrp = Hrp::parse_unchecked(BACKUP_HRP);
        assert!(invalid(&bech32::encode::<Bech32m>(hrp, &bytes).unwrap()));
        assert!(invalid(&good.to_uppercase()));
        let mut changed = good.clone().into_bytes();
        changed[100] = if changed[100] == b'q' { b'p' } else { b'q' };
        assert!(invalid(std::str::from_utf8(&changed).unwrap()));
        assert!(invalid(&bech32::encode::<Bech32>(Hrp::parse_unchecked("vbackupx"), &bytes).unwrap()));
        // The two bits of padding in the last character of the data: set,
        // they would be a second string for the same bytes.
        let mut fes: Vec<Fe32> = bytes.iter().copied().bytes_to_fes().collect();
        assert_eq!(fes.len(), 202);
        let last = fes[201].to_u8();
        assert_eq!(last & 0b11, 0);
        fes[201] = Fe32::try_from(last | 1).unwrap();
        let padded: String = fes.into_iter().with_checksum::<Bech32>(&hrp).chars().collect();
        assert_eq!(padded.len(), BACKUP_STRING_LEN);
        assert_eq!(bytes_of(&padded), bytes);
        assert!(invalid(&padded));
    }

    // A plaintext no writer of ours makes, under a good tag.
    #[test]
    fn backup_v2_plaintext_is_checked() {
        let k = generate();
        let plain = |generation: u32, len: usize| {
            let mut p = vec![0u8; len];
            p[..32].copy_from_slice(k.secret_key().as_secret_bytes());
            p[32..36].copy_from_slice(&generation.to_be_bytes());
            p
        };
        let sealed = |p: &[u8]| seal_backup_plaintext(p, "pw", FAST, SALT, NONCE).unwrap();
        assert!(decrypt_backup(&sealed(&plain(1, 68)), "pw").is_ok());
        // Generation 0.
        assert!(matches!(decrypt_backup(&sealed(&plain(0, 68)), "pw"), Err(MessengerError::Invalid(_))));
        // A secret of 31 and of 33 bytes: the string is not 216 characters.
        assert_ne!(sealed(&plain(1, 67)).len(), BACKUP_STRING_LEN);
        assert!(matches!(decrypt_backup(&sealed(&plain(1, 67)), "pw"), Err(MessengerError::Invalid(_))));
        assert!(matches!(decrypt_backup(&sealed(&plain(1, 69)), "pw"), Err(MessengerError::Invalid(_))));
        // An nsec that is no key of the curve.
        let mut zero = plain(1, 68);
        zero[..32].fill(0);
        assert!(matches!(decrypt_backup(&sealed(&zero), "pw"), Err(MessengerError::Invalid(_))));
    }

    // The AAD is the label and the whole open header: the same key, nonce
    // and plaintext under NIP-49's AAD, or under the label alone, is not a
    // backup v2.
    #[test]
    fn backup_v2_aad_is_the_label_and_the_header() {
        let k = generate();
        let good = seal_backup(&k, &pqs(), 3, "pw", FAST, SALT, NONCE).unwrap();
        let bytes = bytes_of(&good);
        let key = backup_key("pw", &SALT, FAST).unwrap();
        let cipher = XChaCha20Poly1305::new(key.as_slice().into());
        let mut plaintext = [0u8; 68];
        plaintext[..32].copy_from_slice(k.secret_key().as_secret_bytes());
        plaintext[32..36].copy_from_slice(&3u32.to_be_bytes());
        plaintext[36..].copy_from_slice(&pqs());
        let under = |aad: &[u8]| {
            let ct = cipher.encrypt(&XNonce::from(NONCE), Payload { msg: &plaintext, aad }).unwrap();
            vbackup_of(&[&bytes[..42], ct.as_slice()].concat())
        };
        let mut aad = b"veydan-backup/2".to_vec();
        aad.extend_from_slice(&bytes[..42]);
        assert_eq!(under(&aad), good);
        for other in [&b"veydan-backup/2"[..], &[0x02], &[], &[b"veydan-backup/1".as_slice(), &bytes[..42]].concat()] {
            assert!(matches!(decrypt_backup(&under(other), "pw"), Err(MessengerError::Crypto(_))));
        }
    }

    // The password is normalized as NIP-49 normalizes it.
    #[test]
    fn backup_v2_password_is_unicode_normalized() {
        let k = generate();
        let composed = "пароль-\u{0439}";
        let decomposed = "пароль-\u{0438}\u{0306}";
        let enc = encrypt_backup_with(&k, Some((&pqs(), 1)), composed, FAST).unwrap();
        assert_eq!(decrypt_backup(&enc, decomposed).unwrap().0.public_key(), k.public_key());
        let enc = encrypt_backup_with(&k, Some((&pqs(), 1)), "\u{ff50}\u{ff41}\u{ff53}\u{ff53}word123", FAST).unwrap();
        assert_eq!(decrypt_backup(&enc, "password123").unwrap().0.public_key(), k.public_key());
        assert!(decrypt_backup(&enc, "Password123").is_err());
    }

    /// Prints the fixed vector: run by hand if the format ever changes.
    #[test]
    #[ignore = "prints the fixed vector of backup v2; run by hand on a format change"]
    fn print_backup_v2_vector() {
        println!("{}", seal_backup(&vector_keys(), &pqs(), GENERATION, PASSWORD, BACKUP_LOG_N, SALT, NONCE).unwrap());
    }
}
