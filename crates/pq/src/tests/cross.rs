// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! ML-KEM-768 of this crate (libcrux) against the one of AWS-LC, the
//! library the TLS of the apps runs on: two implementations that share no
//! code have to agree on every key, ciphertext and secret.

use aws_lc_rs::kem::{Ciphertext, DecapsulationKey, EncapsulationKey, ML_KEM_768};

use super::{person, Stream};
use crate::kem::{KemPublicKey, KemSecret, CT_LEN, EK_LEN};

const ROUNDS: usize = 16;

/// The key of this crate as AWS-LC holds it.
fn theirs(ours: &KemSecret) -> DecapsulationKey {
    DecapsulationKey::new(&ML_KEM_768, ours.expanded()).expect("AWS-LC takes the expanded key")
}

/// FIPS 203: dk = dk_pke (1152) ‖ ek (1184) ‖ H(ek) (32) ‖ z (32).
#[test]
fn the_expanded_key_holds_the_public_key_where_fips_203_puts_it() {
    let ours = person("cross public").kem;
    assert_eq!(
        &ours.expanded()[1152..1152 + EK_LEN],
        &ours.public_key().as_bytes()[..]
    );
}

#[test]
fn aws_lc_opens_what_this_crate_encapsulates() {
    let ours = person("cross ours to theirs").kem;
    let theirs = theirs(&ours);
    let mut stream = Stream::new("cross m");
    for _ in 0..ROUNDS {
        let (ct, ss) = ours.public_key().encapsulate(&stream.block());
        let opened = theirs
            .decapsulate(Ciphertext::from(&ct[..]))
            .expect("decapsulation");
        assert_eq!(opened.as_ref(), &ss[..]);
    }
}

#[test]
fn this_crate_opens_what_aws_lc_encapsulates() {
    let ours = person("cross theirs to ours").kem;
    let ek = EncapsulationKey::new(&ML_KEM_768, ours.public_key().as_bytes())
        .expect("AWS-LC takes the public key");
    for _ in 0..ROUNDS {
        let (ct, ss) = ek.encapsulate().expect("encapsulation");
        let ct: [u8; CT_LEN] = ct.as_ref().try_into().expect("1088 bytes");
        assert_eq!(&ours.decapsulate(&ct)[..], ss.as_ref());
    }
}

#[test]
fn a_key_made_by_aws_lc_works_here_in_both_directions() {
    for _ in 0..4 {
        let theirs = DecapsulationKey::generate(&ML_KEM_768).expect("a key");
        let expanded = theirs.key_bytes().expect("bytes");
        let ours = KemSecret::from_expanded(expanded.as_ref().try_into().expect("2400 bytes"));
        let their_ek = theirs.encapsulation_key().expect("a public key");
        let ek_bytes: [u8; EK_LEN] = their_ek
            .key_bytes()
            .expect("bytes")
            .as_ref()
            .try_into()
            .expect("1184 bytes");
        // The public key of AWS-LC passes the check of FIPS 203 here.
        let ek = KemPublicKey::from_bytes(&ek_bytes).expect("a valid key");
        assert_eq!(&ek, ours.public_key());

        let (ct, ss) = their_ek.encapsulate().expect("encapsulation");
        assert_eq!(
            &ours.decapsulate(ct.as_ref().try_into().expect("1088 bytes"))[..],
            ss.as_ref()
        );

        let (ct, ss) = ek.encapsulate(&Stream::new("cross their key").block());
        assert_eq!(
            theirs
                .decapsulate(Ciphertext::from(&ct[..]))
                .expect("decapsulation")
                .as_ref(),
            &ss[..]
        );
    }
}

/// A changed ciphertext is not an error in either library: both give the
/// same secret of the implicit rejection, which is not the secret sealed.
#[test]
fn both_reject_a_changed_ciphertext_implicitly_and_alike() {
    let ours = person("cross rejection").kem;
    let theirs = theirs(&ours);
    let mut stream = Stream::new("cross rejection m");
    for _ in 0..ROUNDS {
        let (mut ct, ss) = ours.public_key().encapsulate(&stream.block());
        ct[stream.below(CT_LEN)] ^= 1 << stream.below(8);
        let here = ours.decapsulate(&ct);
        let there = theirs
            .decapsulate(Ciphertext::from(&ct[..]))
            .expect("decapsulation");
        assert_eq!(&here[..], there.as_ref());
        assert_ne!(&here[..], &ss[..]);
    }
}
