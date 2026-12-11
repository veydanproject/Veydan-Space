// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The safety code of a pair (`safety`) against `golden/pq-safety.json`,
//! whose computed fields `golden/check-safety.py` makes a second time with
//! the standard library of Python alone; and what the code promises.

use std::collections::BTreeMap;

use base64::Engine;
use serde::Deserialize;

use crate::safety::{SafetyCode, GROUPS, QR_PREFIX};
use crate::secret::AccountSecret;
use crate::KemPublicKey;

use super::{unhex, unhex_n};

const GOLDEN: &str = include_str!("../../golden/pq-safety.json");

#[derive(Deserialize)]
struct Golden {
    people: BTreeMap<String, Person>,
    pairs: Vec<Pair>,
}

#[derive(Deserialize)]
struct Person {
    pubkey_hex: String,
    pqs_hex: String,
    kem_key_b64: String,
}

#[derive(Deserialize)]
struct Pair {
    a: String,
    b: String,
    d_hex: String,
    groups: Vec<String>,
    qr: String,
    mark: String,
}

fn golden() -> Golden {
    serde_json::from_str(GOLDEN).expect("the golden file")
}

/// The person's public key, and the protection key the crate makes from their secret.
fn keys(p: &Person) -> ([u8; 32], KemPublicKey) {
    let kem = AccountSecret::from_bytes(unhex_n(&p.pqs_hex)).kem().public_key().clone();
    let written = base64::engine::general_purpose::STANDARD.decode(&p.kem_key_b64).expect("base64");
    assert_eq!(kem.as_bytes().as_slice(), written.as_slice(), "the protection key of the file is the one made from its secret");
    (unhex_n(&p.pubkey_hex), kem)
}

fn code_of(g: &Golden, a: &str, b: &str) -> SafetyCode {
    let (a_pk, a_kem) = keys(&g.people[a]);
    let (b_pk, b_kem) = keys(&g.people[b]);
    SafetyCode::of(&a_pk, &a_kem, &b_pk, &b_kem)
}

#[test]
fn the_crate_gives_the_safety_codes_of_the_golden_file() {
    let g = golden();
    assert!(!g.pairs.is_empty());
    for pair in &g.pairs {
        let code = code_of(&g, &pair.a, &pair.b);
        assert_eq!(code.digest().as_slice(), unhex(&pair.d_hex).as_slice(), "{}+{}: d", pair.a, pair.b);
        assert_eq!(code.groups(), pair.groups, "{}+{}: the groups", pair.a, pair.b);
        assert_eq!(code.qr(), pair.qr, "{}+{}: the QR", pair.a, pair.b);
        assert_eq!(code.mark(), pair.mark, "{}+{}: the mark", pair.a, pair.b);
    }
}

#[test]
fn both_people_see_the_same_code() {
    let g = golden();
    for pair in &g.pairs {
        assert_eq!(code_of(&g, &pair.a, &pair.b), code_of(&g, &pair.b, &pair.a));
    }
}

#[test]
fn another_protection_key_gives_another_code() {
    // carol is bob with another protection key: what a replaced record shows.
    let g = golden();
    let bob = code_of(&g, "alice", "bob");
    let carol = code_of(&g, "alice", "carol");
    assert_ne!(bob.groups(), carol.groups());
    assert_ne!(bob.mark(), carol.mark());
    assert!(!bob.matches_qr(&carol.qr()));
    assert!(!carol.matches_qr(&bob.qr()));
}

#[test]
fn a_code_is_twelve_groups_of_five_digits() {
    let g = golden();
    for pair in &g.pairs {
        let groups = code_of(&g, &pair.a, &pair.b).groups();
        assert_eq!(groups.len(), GROUPS);
        assert!(groups.iter().all(|x| x.len() == 5 && x.bytes().all(|c| c.is_ascii_digit())), "{groups:?}");
    }
}

#[test]
fn a_qr_matches_its_code_alone() {
    let g = golden();
    let code = code_of(&g, "alice", "bob");
    let qr = code.qr();
    assert!(code.matches_qr(&qr));
    assert!(code.matches_qr(&format!("  {qr}\n")), "the spaces around a scanned text");
    assert!(code.matches_qr(&format!("{QR_PREFIX}{}", qr[QR_PREFIX.len()..].to_uppercase())), "the hex in upper case");
    assert!(SafetyCode::is_qr(&qr));

    let hex = &qr[QR_PREFIX.len()..];
    let mut changed = hex.as_bytes().to_vec();
    changed[127] = if changed[127] == b'0' { b'1' } else { b'0' };
    let changed = format!("{QR_PREFIX}{}", String::from_utf8(changed).expect("ascii"));
    assert!(!code.matches_qr(&changed), "one digit changed");
    assert!(SafetyCode::is_qr(&changed), "still a safety code, of another pair");

    for text in [
        String::new(),
        QR_PREFIX.to_string(),
        hex.to_string(),
        format!("veydan:safety:2:{hex}"),
        format!("{QR_PREFIX}{}", &hex[..126]),
        format!("{QR_PREFIX}{hex}00"),
        format!("{QR_PREFIX}{}zz", &hex[..126]),
        format!("{QR_PREFIX}{}é", &hex[..126]),
        "nostr:npub1xyz".to_string(),
    ] {
        assert!(!code.matches_qr(&text), "{text:?}");
        assert!(!SafetyCode::is_qr(&text), "{text:?}");
    }
}

#[test]
fn the_debug_output_names_the_mark_alone() {
    let g = golden();
    let code = code_of(&g, "alice", "bob");
    let text = format!("{code:?}");
    assert!(text.contains(&code.mark()));
    assert!(!text.contains(&code.qr()[QR_PREFIX.len()..]));
}
