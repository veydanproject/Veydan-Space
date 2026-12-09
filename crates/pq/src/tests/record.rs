// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The content of the key record and the public key in it.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

use super::person;
use crate::kem::{KemKeyError, KemPublicKey, EK_BASE64_LEN, EK_LEN};
use crate::record::{KeyRecord, RecordError, MAX_CONTENT};

fn record() -> KeyRecord {
    KeyRecord {
        kem: person("record").kem.public_key().clone(),
        generation: 7,
    }
}

/// A content with `key` as the key and the rest as given.
fn content(v: &str, alg: &str, key: &str, tail: &str) -> String {
    format!("{{\"v\":{v},\"kem\":{{\"alg\":\"{alg}\",\"key\":\"{key}\"}}{tail}}}")
}

#[test]
fn a_record_is_written_as_the_contract_says_and_reads_back() {
    let record = record();
    let text = record.to_content();
    let key = record.kem.to_base64();
    assert_eq!(key.len(), 1580);
    assert_eq!(key.len(), EK_BASE64_LEN);
    assert_eq!(text, format!("{{\"v\":1,\"kem\":{{\"alg\":\"ml-kem-768\",\"key\":\"{key}\"}},\"gen\":7,\"sig\":null}}"));
    assert_eq!(text.len(), 1642);
    assert_eq!(KeyRecord::parse(&text), Ok(record.clone()));
    assert_eq!(record.to_content(), text);
}

#[test]
fn fields_a_reader_does_not_know_are_passed_by() {
    let record = record();
    let key = record.kem.to_base64();
    for tail in [
        ",\"gen\":7",
        ",\"gen\":7,\"sig\":null",
        ",\"gen\":7,\"sig\":{\"alg\":\"ml-dsa-65\",\"key\":\"AAAA\"}",
        ",\"gen\":7,\"sig\":null,\"later\":[1,2,{\"a\":null}]",
        ",\"later\":\"x\",\"gen\":7",
    ] {
        assert_eq!(
            KeyRecord::parse(&content("1", "ml-kem-768", &key, tail)),
            Ok(record.clone()),
            "{tail}"
        );
    }
    let inside = format!(
        "{{\"v\":1,\"kem\":{{\"alg\":\"ml-kem-768\",\"later\":1,\"key\":\"{key}\"}},\"gen\":7}}"
    );
    assert_eq!(KeyRecord::parse(&inside), Ok(record));
}

#[test]
fn another_version_or_algorithm_is_refused() {
    let key = record().kem.to_base64();
    assert_eq!(
        KeyRecord::parse(&content("2", "ml-kem-768", &key, ",\"gen\":7")),
        Err(RecordError::Version(2))
    );
    assert_eq!(
        KeyRecord::parse(&content("0", "ml-kem-768", &key, ",\"gen\":7")),
        Err(RecordError::Version(0))
    );
    for alg in ["ml-kem-1024", "ml-kem-512", "ML-KEM-768", "x25519", ""] {
        assert_eq!(
            KeyRecord::parse(&content("1", alg, &key, ",\"gen\":7")),
            Err(RecordError::Algorithm),
            "{alg}"
        );
    }
}

#[test]
fn a_key_of_another_length_or_no_base64_is_refused() {
    let bytes = *record().kem.as_bytes();
    for len in [0, 32, 800, EK_LEN - 1, EK_LEN + 1, 1568] {
        let mut other = bytes.to_vec();
        other.resize(len, 0);
        let parsed = KeyRecord::parse(&content(
            "1",
            "ml-kem-768",
            &B64.encode(&other),
            ",\"gen\":7",
        ));
        assert!(matches!(parsed, Err(RecordError::Key(_))), "{len}");
        assert_eq!(
            KemPublicKey::from_bytes(&other),
            Err(KemKeyError::Length(len))
        );
    }
    let good = B64.encode(bytes);
    // The right number of characters that are no base64, base64 without
    // its padding, base64 of the URL alphabet.
    let broken = format!("{}*", &good[..good.len() - 1]);
    let unpadded = good.trim_end_matches('=').to_owned();
    let url = good.replace('+', "-").replace('/', "_");
    assert_ne!(url, good, "the key of the test has no + or /");
    for key in [broken, unpadded, url] {
        assert_eq!(
            KemPublicKey::from_base64(&key),
            Err(KemKeyError::Encoding),
            "{key}"
        );
        assert_eq!(
            KeyRecord::parse(&content("1", "ml-kem-768", &key, ",\"gen\":7")),
            Err(RecordError::Key(KemKeyError::Encoding))
        );
    }
}

/// A key whose vector is zero passes the check of FIPS 203 and hides
/// nothing of what is sealed to it: it is no key here, whatever its seed
/// of the matrix, alone and in a record. One coefficient that is not zero
/// makes it a key again: the all-zero vector is the only one refused, and
/// the check says nothing of any other weak or chosen key.
#[test]
fn a_key_whose_vector_is_zero_is_refused() {
    let mut bytes = *record().kem.as_bytes();
    bytes[..1152].fill(0);
    assert_eq!(KemPublicKey::from_bytes(&bytes), Err(KemKeyError::Degenerate));
    assert_eq!(KemPublicKey::from_bytes(&[0u8; 1184]), Err(KemKeyError::Degenerate));
    assert_eq!(
        KeyRecord::parse(&content("1", "ml-kem-768", &B64.encode(bytes), ",\"gen\":7")),
        Err(RecordError::Key(KemKeyError::Degenerate))
    );
    bytes[1151] = 0x10;
    assert!(KemPublicKey::from_bytes(&bytes).is_ok());
}

/// FIPS 203 §7.2: a key whose coefficient is not below q = 3329 is no key.
/// The first coefficient is the low 12 bits of the first two bytes.
#[test]
fn a_key_with_a_coefficient_not_below_q_is_refused() {
    let mut bytes = *record().kem.as_bytes();
    bytes[0] = 0xff;
    bytes[1] |= 0x0f;
    assert_eq!(KemPublicKey::from_bytes(&bytes), Err(KemKeyError::Modulus));
    assert_eq!(
        KeyRecord::parse(&content(
            "1",
            "ml-kem-768",
            &B64.encode(bytes),
            ",\"gen\":7"
        )),
        Err(RecordError::Key(KemKeyError::Modulus))
    );
    // q itself is not below q; q - 1 is.
    bytes[0] = 0x01;
    bytes[1] = (bytes[1] & 0xf0) | 0x0d;
    assert_eq!(KemPublicKey::from_bytes(&bytes), Err(KemKeyError::Modulus));
    bytes[0] = 0x00;
    assert!(KemPublicKey::from_bytes(&bytes).is_ok());
}

#[test]
fn a_malformed_record_is_refused() {
    let key = record().kem.to_base64();
    let cases = [
        String::new(),
        "null".to_owned(),
        "[]".to_owned(),
        "{}".to_owned(),
        "not json".to_owned(),
        // No gen, a gen that is no u32.
        content("1", "ml-kem-768", &key, ""),
        content("1", "ml-kem-768", &key, ",\"gen\":-1"),
        content("1", "ml-kem-768", &key, ",\"gen\":4294967296"),
        content("1", "ml-kem-768", &key, ",\"gen\":1.5"),
        content("1", "ml-kem-768", &key, ",\"gen\":\"7\""),
        // A version that is no number.
        content("\"1\"", "ml-kem-768", &key, ",\"gen\":7"),
        content("1.0", "ml-kem-768", &key, ",\"gen\":7"),
        // A field written twice: which one would a reader take?
        content("1", "ml-kem-768", &key, ",\"gen\":7,\"gen\":8"),
        content("1", "ml-kem-768", &key, ",\"gen\":7,\"v\":1"),
        format!("{{\"v\":1,\"kem\":{{\"alg\":\"ml-kem-768\",\"key\":\"{key}\",\"key\":\"{key}\"}},\"gen\":7}}"),
        // No kem, a kem that is no object, something after the record.
        "{\"v\":1,\"gen\":7}".to_owned(),
        "{\"v\":1,\"kem\":\"ml-kem-768\",\"gen\":7}".to_owned(),
        content("1", "ml-kem-768", &key, ",\"gen\":7") + "{}",
    ];
    for case in cases {
        assert_eq!(
            KeyRecord::parse(&case),
            Err(RecordError::Malformed),
            "{}",
            &case[..case.len().min(60)]
        );
    }
    assert_eq!(
        KeyRecord::parse(&content("1", "ml-kem-768", &key, ",\"gen\":4294967295"))
            .map(|r| r.generation),
        Ok(u32::MAX)
    );
}

#[test]
fn a_record_far_longer_than_a_record_is_not_read() {
    let key = record().kem.to_base64();
    let padded = content(
        "1",
        "ml-kem-768",
        &key,
        &format!(",\"gen\":7,\"later\":\"{}\"", "a".repeat(MAX_CONTENT)),
    );
    assert_eq!(
        KeyRecord::parse(&padded),
        Err(RecordError::TooLong(padded.len()))
    );
}

#[test]
fn a_public_key_goes_through_base64_and_bytes_unchanged() {
    let key = person("base64").kem.public_key().clone();
    assert_eq!(KemPublicKey::from_base64(&key.to_base64()), Ok(key.clone()));
    assert_eq!(KemPublicKey::from_bytes(key.as_bytes()), Ok(key.clone()));
    assert_eq!(B64.decode(key.to_base64()).expect("base64"), key.as_bytes());
}
