// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The secret of an account and what is derived from it.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use super::{person, Stream};
use crate::secret::{AccountSecret, Label, HKDF_SALT, SIG_INFO_RESERVED};

/// HKDF-SHA256 written out with HMAC alone (RFC 5869), beside the crate
/// the code uses.
pub(super) fn hkdf_by_hand(salt: &[u8], ikm: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    let hmac = |key: &[u8], parts: &[&[u8]]| -> Vec<u8> {
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key");
        for part in parts {
            mac.update(part);
        }
        mac.finalize().into_bytes().to_vec()
    };
    let prk = hmac(salt, &[ikm]);
    let mut out = Vec::new();
    let mut block = Vec::new();
    let mut counter = 1u8;
    while out.len() < len {
        block = hmac(&prk, &[&block, info, &[counter]]);
        out.extend_from_slice(&block);
        counter += 1;
    }
    out.truncate(len);
    out
}

#[test]
fn the_same_secret_gives_the_same_key_on_every_device() {
    let bytes = Stream::new("one account").block();
    let phone = AccountSecret::from_bytes(bytes);
    let desktop = AccountSecret::from_bytes(bytes);
    assert_eq!(phone.kem().public_key(), desktop.kem().public_key());
    assert_eq!(phone.kem().expanded(), desktop.kem().expanded());
    for label in Label::ALL {
        assert_eq!(phone.derive(label), desktop.derive(label));
    }
    let other = AccountSecret::from_bytes(Stream::new("another account").block());
    assert_ne!(phone.kem().public_key(), other.kem().public_key());
}

#[test]
fn the_secret_comes_back_as_the_bytes_it_was_made_from() {
    let bytes = Stream::new("bytes").block();
    let secret = AccountSecret::from_bytes(bytes);
    assert_eq!(*secret.to_bytes(), bytes);
    assert_eq!(*secret.clone().to_bytes(), bytes);
}

#[test]
fn a_fresh_secret_is_not_the_one_before() {
    let a = AccountSecret::generate().expect("random");
    let b = AccountSecret::generate().expect("random");
    assert_ne!(*a.to_bytes(), *b.to_bytes());
    assert_ne!(*a.to_bytes(), [0u8; 32]);
}

#[test]
fn a_label_is_hkdf_sha256_of_the_secret_with_the_salt_veydan_pq() {
    assert_eq!(HKDF_SALT, b"veydan-pq");
    let bytes = Stream::new("labels").block();
    let secret = AccountSecret::from_bytes(bytes);
    let expected = [
        (Label::Vault, &b"vault/1"[..]),
        (Label::Presence, &b"presence/1"[..]),
        (Label::Relations, &b"relations/1"[..]),
    ];
    assert_eq!(expected.len(), Label::ALL.len());
    for (label, info) in expected {
        assert_eq!(label.info(), info);
        assert_eq!(
            &secret.derive(label)[..],
            &hkdf_by_hand(b"veydan-pq", &bytes, info, 32)[..]
        );
    }
    // The key of the account is the key of the 64 bytes under `kem/1`.
    let seed: [u8; 64] = hkdf_by_hand(b"veydan-pq", &bytes, b"kem/1", 64)
        .try_into()
        .expect("64 bytes");
    assert_eq!(
        secret.kem().expanded(),
        crate::kem::KemSecret::from_seed(&seed).expanded()
    );
}

#[test]
fn every_label_gives_its_own_key_and_none_is_a_part_of_the_kem_seed() {
    let bytes = Stream::new("separation").block();
    let secret = AccountSecret::from_bytes(bytes);
    let seed = hkdf_by_hand(b"veydan-pq", &bytes, b"kem/1", 64);
    let mut seen: Vec<[u8; 32]> = vec![bytes];
    for label in Label::ALL {
        let derived = *secret.derive(label);
        assert!(!seen.contains(&derived));
        assert_ne!(&derived[..], &seed[..32]);
        assert_ne!(&derived[..], &seed[32..]);
        seen.push(derived);
        // No caller derives under the label of the seed or the reserved one.
        assert_ne!(label.info(), b"kem/1");
        assert_ne!(label.info(), SIG_INFO_RESERVED);
    }
    assert_eq!(SIG_INFO_RESERVED, b"sig/1");
}

#[test]
fn the_debug_output_of_a_secret_names_its_type_and_nothing_else() {
    let anna = person("debug");
    assert_eq!(format!("{:?}", anna.pqs), "AccountSecret");
    assert_eq!(format!("{:?}", anna.kem), "KemSecret");
    // A public key shows a short print of itself, never its bytes.
    let shown = format!("{:?}", anna.kem.public_key());
    assert_eq!(shown.len(), "KemPublicKey()".len() + 16);
    assert!(!shown.contains(&hex::encode(&anna.kem.public_key().as_bytes()[..8])));
}

/// A public key is a pointer wide, and so is a key that may be missing:
/// its bytes are on the heap, and whoever holds keys across an await (the
/// two of every seal) keeps a small future (`command_futures` of the apps).
#[test]
fn a_public_key_is_held_on_the_heap() {
    use crate::kem::KemPublicKey;
    use std::mem::size_of;
    assert_eq!(size_of::<KemPublicKey>(), size_of::<usize>());
    assert_eq!(size_of::<Option<KemPublicKey>>(), size_of::<usize>());
    let anna = person("heap");
    let key = anna.kem.public_key();
    assert_eq!(&KemPublicKey::from_bytes(key.as_bytes()).unwrap(), key);
    assert_eq!(&KemPublicKey::from_base64(&key.to_base64()).unwrap(), key);
}
