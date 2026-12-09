// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The secret and its generation as a device stores them.

use super::Stream;
use crate::device::{CorruptError, EarlierSecrets, PqIdentity, EARLIER_MAX, EARLIER_SECS, EARLIER_VERSION, STORED_LEN, STORED_VERSION};
use crate::secret::AccountSecret;

fn identity(name: &'static str, generation: u32) -> (PqIdentity, [u8; 32]) {
    let bytes = Stream::new(name).block();
    (
        PqIdentity {
            secret: AccountSecret::from_bytes(bytes),
            generation,
        },
        bytes,
    )
}

#[test]
fn the_stored_form_is_the_version_the_generation_and_the_secret() {
    let (pq, bytes) = identity("stored", 0x0102_0304);
    let stored = pq.to_stored();
    assert_eq!(stored.len(), STORED_LEN);
    assert_eq!(STORED_LEN, 37);
    assert_eq!(stored[0], STORED_VERSION);
    assert_eq!(&stored[1..5], &[1, 2, 3, 4]);
    assert_eq!(&stored[5..], &bytes);

    let back = PqIdentity::from_stored(&stored[..]).unwrap();
    assert_eq!(back.generation, 0x0102_0304);
    assert!(back.same_secret(&pq.secret));
    assert_eq!(
        back.secret.kem().public_key().as_bytes(),
        pq.secret.kem().public_key().as_bytes()
    );
}

#[test]
fn every_other_form_is_corrupt() {
    let (pq, _) = identity("corrupt", 7);
    let stored = pq.to_stored();
    let mut cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        stored[..36].to_vec(),
        [&stored[..], &[0]].concat(),
        vec![0u8; 32],
    ];
    for version in [0x00, 0x02, 0xff] {
        let mut v = stored.to_vec();
        v[0] = version;
        cases.push(v);
    }
    let mut zero = stored.to_vec();
    zero[1..5].copy_from_slice(&[0, 0, 0, 0]);
    cases.push(zero);
    for case in cases {
        assert_eq!(
            PqIdentity::from_stored(&case).unwrap_err(),
            CorruptError,
            "{} bytes",
            case.len()
        );
    }
}

#[test]
fn the_debug_of_a_stored_secret_names_the_generation_alone() {
    let (pq, bytes) = identity("debug", 3);
    let text = format!("{pq:?}");
    assert_eq!(text, "PqIdentity { generation: 3, .. }");
    assert!(!text.contains(&hex::encode(bytes)));
    assert_eq!(
        CorruptError.to_string(),
        "the stored secret of the account is corrupt"
    );
}

#[test]
fn the_same_secret_is_told_from_another() {
    let (pq, bytes) = identity("same", 1);
    assert!(pq.same_secret(&AccountSecret::from_bytes(bytes)));
    let mut other = bytes;
    other[31] ^= 1;
    assert!(!pq.same_secret(&AccountSecret::from_bytes(other)));
}

#[test]
fn the_earlier_secrets_are_stored_latest_first_and_read_back() {
    let mut kept = EarlierSecrets::default();
    assert_eq!(&kept.to_stored()[..], &[EARLIER_VERSION, 0]);
    assert!(EarlierSecrets::from_stored(&[EARLIER_VERSION, 0]).unwrap().is_empty());

    let (first, first_bytes) = identity("earlier one", 1);
    let (second, second_bytes) = identity("earlier two", 0x0102_0304);
    kept.keep(first, 1_000);
    kept.keep(second, 2_000);
    let stored = kept.to_stored();
    assert_eq!(stored.len(), 2 + 44 * 2);
    assert_eq!(&stored[..2], &[EARLIER_VERSION, 2]);
    assert_eq!(&stored[2..6], &[1, 2, 3, 4], "the latest replaced is the first");
    assert_eq!(&stored[6..14], &2_000i64.to_be_bytes());
    assert_eq!(&stored[14..46], &second_bytes);
    assert_eq!(&stored[46..50], &[0, 0, 0, 1]);
    assert_eq!(&stored[50..58], &1_000i64.to_be_bytes());
    assert_eq!(&stored[58..], &first_bytes);

    let back = EarlierSecrets::from_stored(&stored).unwrap();
    let read: Vec<(u32, i64)> = back.entries().iter().map(|e| (e.identity.generation, e.replaced_at)).collect();
    assert_eq!(read, vec![(0x0102_0304, 2_000), (1, 1_000)]);
    assert_eq!(&back.entries()[1].identity.secret.to_bytes()[..], &first_bytes);
    let text = format!("{back:?}");
    assert!(text.contains("generation: 1") && !text.contains(&hex::encode(first_bytes)), "{text}");
}

#[test]
fn a_third_replacement_drops_the_oldest_and_the_same_secret_is_kept_once() {
    let mut kept = EarlierSecrets::default();
    for (n, name) in ["a", "b", "c"].into_iter().enumerate() {
        kept.keep(identity(name, n as u32 + 1).0, 100 + n as i64);
    }
    let gens: Vec<u32> = kept.entries().iter().map(|e| e.identity.generation).collect();
    assert_eq!(gens, vec![3, 2], "generation 1 went");
    assert_eq!(kept.entries().len(), EARLIER_MAX);

    kept.keep(identity("b", 2).0, 500);
    let read: Vec<(u32, i64)> = kept.entries().iter().map(|e| (e.identity.generation, e.replaced_at)).collect();
    assert_eq!(read, vec![(2, 500), (3, 102)], "kept once, under its latest replacement");
}

#[test]
fn an_earlier_secret_goes_thirty_days_after_it_was_replaced() {
    let mut kept = EarlierSecrets::default();
    kept.keep(identity("old", 1).0, 1_000);
    kept.keep(identity("newer", 2).0, 1_000 + 86_400);
    assert!(!kept.prune(1_000 + EARLIER_SECS - 1));
    assert_eq!(kept.entries().len(), 2);
    assert!(kept.prune(1_000 + EARLIER_SECS));
    assert_eq!(kept.entries().iter().map(|e| e.identity.generation).collect::<Vec<_>>(), vec![2]);
    assert!(kept.prune(1_000 + 86_400 + EARLIER_SECS));
    assert!(kept.is_empty());

    // Replaced while the clock stood ahead: the term runs from now.
    let mut ahead = EarlierSecrets::default();
    ahead.keep(identity("ahead", 5).0, 9_000_000);
    assert!(ahead.prune(1_000));
    assert_eq!(ahead.entries()[0].replaced_at, 1_000);
    // A replacement drops what is past its term by itself.
    let mut late = EarlierSecrets::default();
    late.keep(identity("x", 1).0, 0);
    late.keep(identity("y", 2).0, EARLIER_SECS);
    assert_eq!(late.entries().iter().map(|e| e.identity.generation).collect::<Vec<_>>(), vec![2]);
}

#[test]
fn every_other_form_of_the_earlier_secrets_is_corrupt() {
    let mut kept = EarlierSecrets::default();
    kept.keep(identity("one", 1).0, 10);
    kept.keep(identity("two", 2).0, 20);
    let stored = kept.to_stored().to_vec();
    let mut cases: Vec<Vec<u8>> = vec![Vec::new(), vec![EARLIER_VERSION], stored[..stored.len() - 1].to_vec(), [&stored[..], &[0]].concat()];
    for version in [0x00, 0x02, 0xff] {
        let mut v = stored.clone();
        v[0] = version;
        cases.push(v);
    }
    // A count that does not match the bytes, and one over the bound.
    let mut one = stored.clone();
    one[1] = 1;
    cases.push(one);
    let mut three = [&stored[..], &stored[2..46]].concat();
    three[1] = 3;
    cases.push(three);
    // Generation 0 and a time before 1970.
    let mut zero = stored.clone();
    zero[2..6].copy_from_slice(&[0; 4]);
    cases.push(zero);
    let mut negative = stored.clone();
    negative[6] = 0x80;
    cases.push(negative);
    for case in cases {
        assert_eq!(EarlierSecrets::from_stored(&case).err(), Some(CorruptError), "{} bytes", case.len());
    }
}
