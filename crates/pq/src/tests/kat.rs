// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The known answers of NIST for ML-KEM-768 (`kat/ml-kem-768-acvp.json`:
//! where they come from and what was kept is said in the file).

use serde::Deserialize;

use super::{sha256_hex, unhex, unhex_n};
use crate::kem::{KemKeyError, KemPublicKey, KemSecret};

#[derive(Deserialize)]
struct Kat {
    keygen: Vec<KeyGen>,
    encapsulation: Vec<Encapsulation>,
    decapsulation: Vec<Decapsulation>,
    ek_check: Vec<EkCheck>,
}

#[derive(Deserialize)]
struct KeyGen {
    #[serde(rename = "tcId")]
    id: u32,
    d: String,
    z: String,
    ek_sha256: String,
    dk_sha256: String,
}

#[derive(Deserialize)]
struct Encapsulation {
    #[serde(rename = "tcId")]
    id: u32,
    ek: String,
    m: String,
    c_sha256: String,
    k: String,
}

#[derive(Deserialize)]
struct Decapsulation {
    #[serde(rename = "tcId")]
    id: u32,
    reason: String,
    dk: String,
    c: String,
    k: String,
}

#[derive(Deserialize)]
struct EkCheck {
    #[serde(rename = "tcId")]
    id: u32,
    reason: String,
    passed: bool,
    ek: String,
}

fn kat() -> Kat {
    serde_json::from_str(include_str!("../../kat/ml-kem-768-acvp.json")).expect("the vectors")
}

#[test]
fn the_seed_of_nist_gives_the_key_of_nist() {
    let cases = kat().keygen;
    assert_eq!(cases.len(), 25);
    for case in cases {
        // The seed of this crate is d ‖ z, in that order.
        let mut seed = [0u8; 64];
        seed[..32].copy_from_slice(&unhex(&case.d));
        seed[32..].copy_from_slice(&unhex(&case.z));
        let key = KemSecret::from_seed(&seed);
        assert_eq!(
            sha256_hex(key.public_key().as_bytes()),
            case.ek_sha256,
            "ek of test {}",
            case.id
        );
        assert_eq!(
            sha256_hex(key.expanded()),
            case.dk_sha256,
            "dk of test {}",
            case.id
        );
    }
}

#[test]
fn the_randomness_of_nist_gives_the_ciphertext_and_the_secret_of_nist() {
    let cases = kat().encapsulation;
    assert_eq!(cases.len(), 25);
    for case in cases {
        let ek = KemPublicKey::from_bytes(&unhex(&case.ek)).expect("a key of NIST");
        let (ct, ss) = ek.encapsulate(&unhex_n(&case.m));
        assert_eq!(sha256_hex(&ct), case.c_sha256, "c of test {}", case.id);
        assert_eq!(hex::encode(&ss[..]), case.k, "k of test {}", case.id);
    }
}

/// Half of the ciphertexts of NIST were changed after they were made: for
/// those the answer is the secret of the implicit rejection, and
/// decapsulation gives it like any other.
#[test]
fn a_ciphertext_of_nist_valid_or_modified_gives_the_secret_of_nist() {
    let cases = kat().decapsulation;
    assert_eq!(cases.len(), 10);
    let mut modified = 0;
    for case in cases {
        let key = KemSecret::from_expanded(&unhex_n(&case.dk));
        let ss = key.decapsulate(&unhex_n(&case.c));
        assert_eq!(
            hex::encode(&ss[..]),
            case.k,
            "k of test {} ({})",
            case.id,
            case.reason
        );
        modified += usize::from(case.reason == "modified ciphertext");
    }
    assert_eq!(modified, 5);
}

#[test]
fn an_encapsulation_key_is_taken_exactly_when_nist_takes_it() {
    let cases = kat().ek_check;
    assert_eq!(cases.len(), 10);
    let mut refused = 0;
    for case in cases {
        let parsed = KemPublicKey::from_bytes(&unhex(&case.ek));
        assert_eq!(
            parsed.is_ok(),
            case.passed,
            "test {} ({})",
            case.id,
            case.reason
        );
        if !case.passed {
            assert_eq!(parsed, Err(KemKeyError::Modulus));
            refused += 1;
        }
    }
    assert_eq!(refused, 5);
}

/// libcrux picks its code by the processor: NEON on arm64, AVX2 where an
/// x86-64 has it, and portable code everywhere else (a 32-bit Android, an
/// old x86-64). The tests above run what this machine picks; this one
/// runs the portable code on the same known answers, so that both are
/// checked wherever the tests run.
#[test]
fn the_portable_code_of_the_library_gives_the_answers_of_nist_too() {
    use libcrux_ml_kem::mlkem768::{
        portable, MlKem768Ciphertext, MlKem768PrivateKey, MlKem768PublicKey,
    };
    let kat = kat();
    for case in kat.keygen {
        let mut seed = [0u8; 64];
        seed[..32].copy_from_slice(&unhex(&case.d));
        seed[32..].copy_from_slice(&unhex(&case.z));
        let pair = portable::generate_key_pair(seed);
        assert_eq!(
            sha256_hex(pair.pk()),
            case.ek_sha256,
            "ek of test {}",
            case.id
        );
        assert_eq!(
            sha256_hex(pair.sk()),
            case.dk_sha256,
            "dk of test {}",
            case.id
        );
    }
    for case in kat.encapsulation {
        let ek = MlKem768PublicKey::from(unhex_n::<1184>(&case.ek));
        assert!(portable::validate_public_key(&ek));
        let (ct, ss) = portable::encapsulate(&ek, unhex_n(&case.m));
        assert_eq!(
            sha256_hex(ct.as_slice()),
            case.c_sha256,
            "c of test {}",
            case.id
        );
        assert_eq!(hex::encode(ss), case.k, "k of test {}", case.id);
    }
    for case in kat.decapsulation {
        let dk = MlKem768PrivateKey::from(unhex_n::<2400>(&case.dk));
        let ss = portable::decapsulate(&dk, &MlKem768Ciphertext::from(unhex_n::<1088>(&case.c)));
        assert_eq!(hex::encode(ss), case.k, "k of test {}", case.id);
    }
    for case in kat.ek_check {
        let ek = MlKem768PublicKey::from(unhex_n::<1184>(&case.ek));
        assert_eq!(
            portable::validate_public_key(&ek),
            case.passed,
            "test {}",
            case.id
        );
    }
}
