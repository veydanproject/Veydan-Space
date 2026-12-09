// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What a hybrid seal promises: the wrap and the envelope. The first
//! tests are the point of the whole plan: the nsec alone opens nothing.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use nostr::nips::nip44;

use super::secret::hkdf_by_hand;
use super::{person, public_of, Person, Stream};
use crate::hybrid::{self, Transcript};
use crate::kem::{CT_LEN, EK_LEN};
use crate::{body, envelope, wrap, OpenError, SealError};

const SEAL: &str = "{\"kind\":13,\"content\":\"a seal\"}";

/// A wrap of `SEAL` from a one-time key to `to`: the key and the content.
fn wrapped(to: &Person, name: &'static str) -> (secp256k1::SecretKey, String) {
    let wrapper = Stream::new(name).secret_key();
    let content = wrap::seal(&wrapper, &to.npub, to.kem.public_key(), SEAL).expect("a wrap");
    (wrapper, content)
}

fn nostr_secret(key: &secp256k1::SecretKey) -> nostr::key::SecretKey {
    nostr::key::SecretKey::from_slice(&key.secret_bytes()).expect("a key")
}

fn nostr_public(key: &secp256k1::XOnlyPublicKey) -> nostr::key::PublicKey {
    nostr::key::PublicKey::from_slice(&key.serialize()).expect("a key")
}

// ─── The wrap ───────────────────────────────────────────────────────────────

#[test]
fn a_wrap_opens_for_the_one_it_was_sealed_to() {
    let anna = person("anna");
    let (wrapper, content) = wrapped(&anna, "a wrap");
    assert_eq!(
        wrap::open(&anna.nsec, &anna.kem, &public_of(&wrapper), &content).as_deref(),
        Ok(SEAL)
    );
}

/// The main test of the plan. Somebody who has the nsec of the receiver —
/// a quantum computer gives it from the npub — and everything public has
/// the classical shared secret and no way in: not through NIP-44, not
/// with an ML-KEM key of their own, not with the hybrid key computed from
/// everything but the secret of ML-KEM.
#[test]
fn a_wrap_sealed_hybrid_does_not_open_with_the_nsec_alone() {
    let anna = person("anna");
    let (wrapper, content) = wrapped(&anna, "a wrap");
    let wrapper_pub = public_of(&wrapper);

    // NIP-44 with the right nsec: an unknown version.
    assert!(nip44::decrypt(
        &nostr_secret(&anna.nsec),
        &nostr_public(&wrapper_pub),
        &content
    )
    .is_err());

    // The right nsec with the ML-KEM key of another secret.
    let thief = person("thief");
    assert_eq!(
        wrap::open(&anna.nsec, &thief.kem, &wrapper_pub, &content),
        Err(OpenError)
    );

    // By hand: the classical secret is right, the transcript is right, the
    // secret of ML-KEM is what a key that is not Anna's gives, or nothing.
    let raw = B64.decode(&content).expect("base64");
    let ct: &[u8; CT_LEN] = raw[1..1 + CT_LEN].try_into().expect("a ciphertext");
    let payload = &raw[1 + CT_LEN..];
    let ss_x = hybrid::ecdh_x(&anna.nsec, &wrapper_pub);
    let transcript = Transcript {
        version: wrap::VERSION,
        ct,
        sender: &wrapper_pub.serialize(),
        ek: anna.kem.public_key().as_bytes(),
        receiver: &anna.npub.serialize(),
        context: &[],
    };
    for guess in [*thief.kem.decapsulate(ct), [0u8; 32], *ss_x] {
        let key = hybrid::key(wrap::LABEL, &guess, &ss_x, &transcript);
        assert!(body::decrypt(&key, payload).is_err());
    }
    // The classical secret alone, as the key of NIP-44 or as the hybrid key.
    assert!(body::decrypt(&ss_x, payload).is_err());
    let conversation =
        nip44::v2::ConversationKey::derive(&nostr_secret(&anna.nsec), &nostr_public(&wrapper_pub))
            .expect("a key");
    assert!(nip44::v2::decrypt_to_bytes(&conversation, payload).is_err());
    // And with the secret of ML-KEM the same steps open it.
    let key = hybrid::key(wrap::LABEL, &anna.kem.decapsulate(ct), &ss_x, &transcript);
    assert_eq!(
        &body::decrypt(&key, payload).expect("it opens")[..],
        SEAL.as_bytes()
    );
}

/// The other half: the secret of the account without the nsec. Whoever
/// breaks ML-KEM-768 still faces the ECDH.
#[test]
fn a_wrap_sealed_hybrid_does_not_open_with_the_kem_secret_alone() {
    let anna = person("anna");
    let (wrapper, content) = wrapped(&anna, "a wrap");
    let wrapper_pub = public_of(&wrapper);
    let thief = person("thief");
    assert_eq!(
        wrap::open(&thief.nsec, &anna.kem, &wrapper_pub, &content),
        Err(OpenError)
    );

    let raw = B64.decode(&content).expect("base64");
    let ct: &[u8; CT_LEN] = raw[1..1 + CT_LEN].try_into().expect("a ciphertext");
    let ss_m = anna.kem.decapsulate(ct);
    let transcript = Transcript {
        version: wrap::VERSION,
        ct,
        sender: &wrapper_pub.serialize(),
        ek: anna.kem.public_key().as_bytes(),
        receiver: &anna.npub.serialize(),
        context: &[],
    };
    for guess in [*hybrid::ecdh_x(&thief.nsec, &wrapper_pub), [0u8; 32], *ss_m] {
        let key = hybrid::key(wrap::LABEL, &ss_m, &guess, &transcript);
        assert!(body::decrypt(&key, &raw[1 + CT_LEN..]).is_err());
    }
    assert!(body::decrypt(&ss_m, &raw[1 + CT_LEN..]).is_err());
}

#[test]
fn a_wrap_does_not_open_for_another_person_or_under_another_wrapper() {
    let anna = person("anna");
    let mark = person("mark");
    let (wrapper, content) = wrapped(&anna, "a wrap");
    assert_eq!(
        wrap::open(&mark.nsec, &mark.kem, &public_of(&wrapper), &content),
        Err(OpenError)
    );
    // The pubkey of the event is an input of the key: a wrap copied under
    // another one-time key does not open.
    let other = Stream::new("another wrapper").secret_key();
    assert_eq!(
        wrap::open(&anna.nsec, &anna.kem, &public_of(&other), &content),
        Err(OpenError)
    );
    // Nor does it open from the sender's side.
    assert_eq!(
        wrap::open(&wrapper, &anna.kem, &anna.npub, &content),
        Err(OpenError)
    );
}

/// One bit anywhere — the version byte, the ML-KEM ciphertext, the nonce,
/// the ciphertext, the mac — and the answer is the same one error. A
/// changed ML-KEM ciphertext is not told from a changed mac: ML-KEM
/// rejects implicitly, and the mac fails under the key it then gives.
#[test]
fn any_flipped_bit_of_a_wrap_fails_with_the_same_error() {
    let anna = person("anna");
    let (wrapper, content) = wrapped(&anna, "a wrap");
    let wrapper_pub = public_of(&wrapper);
    let raw = B64.decode(&content).expect("base64");
    let mut stream = Stream::new("bits of a wrap");
    let mut tried = 0;
    for at in 0..raw.len() {
        // Every bit of the version byte and of the bytes at each border,
        // one bit of every other byte.
        let borders = [
            0,
            1,
            CT_LEN,
            CT_LEN + 1,
            CT_LEN + 2,
            CT_LEN + 33,
            CT_LEN + 34,
            raw.len() - 33,
            raw.len() - 32,
            raw.len() - 1,
        ];
        let bits: Vec<usize> = if borders.contains(&at) {
            (0..8).collect()
        } else {
            vec![stream.below(8)]
        };
        for bit in bits {
            let mut changed = raw.clone();
            changed[at] ^= 1 << bit;
            assert_eq!(
                wrap::open(&anna.nsec, &anna.kem, &wrapper_pub, &B64.encode(&changed)),
                Err(OpenError),
                "byte {at} bit {bit}"
            );
            tried += 1;
        }
    }
    assert!(tried > raw.len());
    assert_eq!(
        wrap::open(&anna.nsec, &anna.kem, &wrapper_pub, &content).as_deref(),
        Ok(SEAL)
    );
}

#[test]
fn a_wrap_cut_or_extended_does_not_open() {
    let anna = person("anna");
    let (wrapper, content) = wrapped(&anna, "a wrap");
    let wrapper_pub = public_of(&wrapper);
    let raw = B64.decode(&content).expect("base64");
    for len in [
        0,
        1,
        CT_LEN,
        CT_LEN + 1,
        CT_LEN + 99,
        raw.len() - 32,
        raw.len() - 1,
    ] {
        assert_eq!(
            wrap::open(
                &anna.nsec,
                &anna.kem,
                &wrapper_pub,
                &B64.encode(&raw[..len])
            ),
            Err(OpenError),
            "{len}"
        );
    }
    for extra in [1, 32, 64] {
        let mut longer = raw.clone();
        longer.resize(raw.len() + extra, 0);
        assert_eq!(
            wrap::open(&anna.nsec, &anna.kem, &wrapper_pub, &B64.encode(&longer)),
            Err(OpenError),
            "{extra}"
        );
    }
    // Base64 that says the same bytes another way is refused as well.
    assert_eq!(
        wrap::open(&anna.nsec, &anna.kem, &wrapper_pub, &format!("{content}\n")),
        Err(OpenError)
    );
    assert_eq!(
        wrap::open(
            &anna.nsec,
            &anna.kem,
            &wrapper_pub,
            content.trim_end_matches('=')
        )
        .is_ok(),
        !content.ends_with('=')
    );
}

#[test]
fn a_nip44_payload_is_not_mistaken_for_a_hybrid_one() {
    let anna = person("anna");
    let wrapper = Stream::new("a classical wrap").secret_key();
    let conversation =
        nip44::v2::ConversationKey::derive(&nostr_secret(&wrapper), &nostr_public(&anna.npub))
            .expect("a key");
    let mut stream = Stream::new("classical payloads");
    // Short and long, up to the longest: a NIP-44 content as long as a
    // hybrid one is still not one.
    for len in [1, 100, 1100, 1189, 4000, 65535, 65536, wrap::MAX_PLAINTEXT] {
        let plaintext = "a".repeat(len);
        let payload = nip44::v2::encrypt_to_bytes_with_nonce(
            &conversation,
            plaintext.as_bytes(),
            stream.block(),
        )
        .expect("a payload");
        let content = B64.encode(payload);
        assert!(content.starts_with('A'));
        assert!(!wrap::is_hybrid(&content), "{len}");
        assert_eq!(
            wrap::open(&anna.nsec, &anna.kem, &public_of(&wrapper), &content),
            Err(OpenError),
            "{len}"
        );
        // NIP-44 itself opens it, as before.
        assert_eq!(
            nip44::decrypt(
                &nostr_secret(&anna.nsec),
                &nostr_public(&public_of(&wrapper)),
                &content
            )
            .expect("it opens"),
            plaintext
        );
    }
}

#[test]
fn a_hybrid_content_is_not_mistaken_for_a_nip44_payload() {
    let anna = person("anna");
    let (wrapper, content) = wrapped(&anna, "a wrap");
    assert!(wrap::is_hybrid(&content));
    assert!(content.starts_with('U'));
    let refused = nip44::decrypt(
        &nostr_secret(&anna.nsec),
        &nostr_public(&public_of(&wrapper)),
        &content,
    );
    assert!(refused.is_err());
    // The byte 0x50 is no version of NIP-44, whatever follows it.
    assert!(B64.decode(&content).expect("base64")[0] == wrap::VERSION && wrap::VERSION != 0x02);
}

/// A device without the secret of the account tells a hybrid wrap by its
/// frame alone, and keeps it.
#[test]
fn the_frame_alone_tells_a_hybrid_content() {
    let anna = person("anna");
    let (_, content) = wrapped(&anna, "a wrap");
    assert!(wrap::is_hybrid(&content));
    // The shortest and the longest content.
    let shortest = B64.encode([&[wrap::VERSION][..], &vec![0u8; CT_LEN + 99]].concat());
    assert!(wrap::is_hybrid(&shortest));
    assert_eq!(shortest.len(), 1584);
    assert!(!wrap::is_hybrid(&shortest[..shortest.len() - 4]));
    // A byte short of the frame in as many characters: the padding tells.
    let short = B64.encode([&[wrap::VERSION][..], &vec![0u8; CT_LEN + 98]].concat());
    assert_eq!(short.len(), 1584);
    assert!(!wrap::is_hybrid(&short));
    // The longest: the frame of a plaintext of the bound, 81920 bytes
    // under six bytes of length (110776 characters). The longest of
    // before the extended length (65535 bytes, 88924 characters) lies
    // within, and three bytes past the bound are one quantum too many.
    assert_eq!(wrap::MAX_PLAINTEXT, 81_920);
    let framed =
        |payload: usize| B64.encode([&[wrap::VERSION][..], &vec![0u8; CT_LEN + payload]].concat());
    let longest = framed(81_920 + 71);
    assert_eq!(longest.len(), 110_776);
    assert!(wrap::is_hybrid(&longest));
    assert_eq!(framed(65_536 + 67).len(), 88_924);
    assert!(wrap::is_hybrid(&framed(65_536 + 67)));
    assert!(wrap::is_hybrid(&framed(65_536 + 71)));
    // A byte and two more are as many characters as the longest, and
    // are told by their padding; three more are a quantum more.
    assert_eq!(framed(81_920 + 71 + 1).len(), 110_776);
    assert!(!wrap::is_hybrid(&framed(81_920 + 71 + 1)));
    assert!(!wrap::is_hybrid(&framed(81_920 + 71 + 2)));
    assert!(!wrap::is_hybrid(&framed(81_920 + 71 + 3)));
    assert!(!wrap::is_hybrid(&framed(98_304 + 71)));
    // What the frame lets through and no key opens is refused whole.
    assert_eq!(
        wrap::open(&anna.nsec, &anna.kem, &anna.npub, &longest),
        Err(OpenError)
    );
    // Another first byte, no base64, a length base64 never has.
    for version in [0x00, 0x01, 0x02, 0x4f, 0x51, 0xff] {
        assert!(
            !wrap::is_hybrid(&B64.encode([&[version][..], &vec![0u8; CT_LEN + 99]].concat())),
            "{version}"
        );
    }
    assert!(!wrap::is_hybrid(""));
    assert!(!wrap::is_hybrid("U"));
    assert!(!wrap::is_hybrid(&"*".repeat(shortest.len())));
    assert!(!wrap::is_hybrid(&format!("{shortest}=")));
    assert!(!wrap::is_hybrid(&format!("#{}", &shortest[1..])));
    // It is the frame and no more: a framed content of noise is «hybrid»
    // and does not open.
    assert_eq!(
        wrap::open(&anna.nsec, &anna.kem, &anna.npub, &shortest),
        Err(OpenError)
    );
}

#[test]
fn a_plaintext_of_every_length_goes_through_and_the_layer_adds_1089_bytes() {
    let anna = person("anna");
    let wrapper = Stream::new("lengths").secret_key();
    assert_eq!(wrap::OVERHEAD, 1089);
    for len in [
        1,
        2,
        32,
        33,
        300,
        1000,
        5000,
        65535,
        65536,
        65537,
        81919,
        wrap::MAX_PLAINTEXT,
    ] {
        let plaintext = "я".repeat(len / 2) + &"a".repeat(len % 2);
        assert_eq!(plaintext.len(), len);
        let content =
            wrap::seal(&wrapper, &anna.npub, anna.kem.public_key(), &plaintext).expect("a wrap");
        assert_eq!(
            wrap::open(&anna.nsec, &anna.kem, &public_of(&wrapper), &content).as_deref(),
            Ok(&plaintext[..])
        );
        assert!(wrap::is_hybrid(&content), "{len}");
        // The same seal by NIP-44, for the difference.
        let classical = nip44::v2::encrypt_to_bytes_with_nonce(
            &nip44::v2::ConversationKey::derive(&nostr_secret(&wrapper), &nostr_public(&anna.npub))
                .expect("a key"),
            plaintext.as_bytes(),
            [1u8; 32],
        )
        .expect("a payload");
        assert_eq!(
            B64.decode(&content).expect("base64").len(),
            classical.len() + 1089,
            "{len}"
        );
        // 1089 bytes are 363 quanta of base64: the same 1452 characters every time.
        assert_eq!(content.len() - B64.encode(&classical).len(), 1452, "{len}");
    }
}

#[test]
fn an_empty_or_too_long_plaintext_is_not_sealed() {
    let anna = person("anna");
    let wrapper = Stream::new("lengths").secret_key();
    assert_eq!(
        wrap::seal(&wrapper, &anna.npub, anna.kem.public_key(), ""),
        Err(SealError::Length(0))
    );
    // The longest goes, in 110776 characters; one byte more does not.
    let longest = "a".repeat(wrap::MAX_PLAINTEXT);
    let content =
        wrap::seal(&wrapper, &anna.npub, anna.kem.public_key(), &longest).expect("a wrap");
    assert_eq!(content.len(), 110_776);
    assert!(content.len() + 16 * 1024 < wrap::EVENT_BYTES);
    let long = "a".repeat(wrap::MAX_PLAINTEXT + 1);
    assert_eq!(
        wrap::seal(&wrapper, &anna.npub, anna.kem.public_key(), &long),
        Err(SealError::Length(81_921))
    );
    // And a content that holds one, made by hand with the right key,
    // does not open: the bound is the reader's too.
    let (m, nonce) = ([7u8; 32], [8u8; 32]);
    let (ct, ss_m) = anna.kem.public_key().encapsulate(&m);
    let key = hybrid::key(
        wrap::LABEL,
        &ss_m,
        &hybrid::ecdh_x(&wrapper, &anna.npub),
        &hybrid::Transcript {
            version: wrap::VERSION,
            ct: &ct,
            sender: &hybrid::xonly_of(&wrapper),
            ek: anna.kem.public_key().as_bytes(),
            receiver: &anna.npub.serialize(),
            context: &[],
        },
    );
    let by_hand = |plaintext: &str| {
        let payload = nip44::v2::encrypt_to_bytes_with_nonce(
            &nip44::v2::ConversationKey::new(*key),
            plaintext.as_bytes(),
            nonce,
        )
        .expect("a payload");
        B64.encode([&[wrap::VERSION][..], &ct[..], &payload[..]].concat())
    };
    assert_eq!(
        wrap::open(
            &anna.nsec,
            &anna.kem,
            &public_of(&wrapper),
            &by_hand(&longest)
        )
        .as_deref(),
        Ok(&longest[..])
    );
    let past = by_hand(&long);
    assert!(!wrap::is_hybrid(&past));
    assert_eq!(
        wrap::open(&anna.nsec, &anna.kem, &public_of(&wrapper), &past),
        Err(OpenError)
    );
}

#[test]
fn two_seals_of_the_same_text_share_no_byte_run() {
    let anna = person("anna");
    let wrapper = Stream::new("twice").secret_key();
    let a = B64
        .decode(wrap::seal(&wrapper, &anna.npub, anna.kem.public_key(), SEAL).expect("a wrap"))
        .expect("base64");
    let b = B64
        .decode(wrap::seal(&wrapper, &anna.npub, anna.kem.public_key(), SEAL).expect("a wrap"))
        .expect("base64");
    assert_eq!(a.len(), b.len());
    // The ML-KEM ciphertext, the nonce, the ciphertext and the mac all differ.
    for range in [
        1..1 + CT_LEN,
        2 + CT_LEN..34 + CT_LEN,
        34 + CT_LEN..a.len() - 32,
        a.len() - 32..a.len(),
    ] {
        assert_ne!(a[range.clone()], b[range]);
    }
}

#[test]
fn a_plaintext_that_is_no_text_does_not_open() {
    // Sealed by hand under the right key: the body opens, the bytes are no UTF-8.
    let anna = person("anna");
    let wrapper = Stream::new("no text").secret_key();
    let m = [3u8; 32];
    let (ct, ss_m) = anna.kem.public_key().encapsulate(&m);
    let key = hybrid::key(
        wrap::LABEL,
        &ss_m,
        &hybrid::ecdh_x(&wrapper, &anna.npub),
        &Transcript {
            version: wrap::VERSION,
            ct: &ct,
            sender: &hybrid::xonly_of(&wrapper),
            ek: anna.kem.public_key().as_bytes(),
            receiver: &anna.npub.serialize(),
            context: &[],
        },
    );
    let seal = |plaintext: &[u8]| {
        let payload = body::encrypt(&key, &[4u8; 32], plaintext).expect("a payload");
        B64.encode([&[wrap::VERSION][..], &ct, &payload].concat())
    };
    assert_eq!(
        wrap::open(&anna.nsec, &anna.kem, &public_of(&wrapper), &seal(b"text")).as_deref(),
        Ok("text")
    );
    assert_eq!(
        wrap::open(
            &anna.nsec,
            &anna.kem,
            &public_of(&wrapper),
            &seal(&[0xff, 0xfe, 0x80])
        ),
        Err(OpenError)
    );
}

// ─── The hybrid key ─────────────────────────────────────────────────────────

/// The key written out with HMAC alone, field by field as the wire
/// document gives it.
#[test]
fn the_hybrid_key_is_hkdf_of_both_secrets_over_the_whole_transcript() {
    let mut stream = Stream::new("the key by hand");
    let (ss_m, ss_x, sender, receiver) = (
        stream.block(),
        stream.block(),
        stream.block(),
        stream.block(),
    );
    let ct: [u8; CT_LEN] = stream.bytes(CT_LEN).try_into().expect("1088 bytes");
    let ek: [u8; EK_LEN] = stream.bytes(EK_LEN).try_into().expect("1184 bytes");
    for (label, version, context) in [
        (wrap::LABEL, wrap::VERSION, &b""[..]),
        (envelope::LABEL, envelope::VERSION, &b"a group"[..]),
    ] {
        let key = hybrid::key(
            label,
            &ss_m,
            &ss_x,
            &Transcript {
                version,
                ct: &ct,
                sender: &sender,
                ek: &ek,
                receiver: &receiver,
                context,
            },
        );
        let ikm = [&ss_m[..], &ss_x[..]].concat();
        let info = [
            &[version][..],
            &ct[..],
            &sender[..],
            &ek[..],
            &receiver[..],
            context,
        ]
        .concat();
        assert_eq!(ikm.len(), 64);
        assert_eq!(info.len(), 1 + 1088 + 32 + 1184 + 32 + context.len());
        assert_eq!(&key[..], &hkdf_by_hand(label, &ikm, &info, 32)[..]);
    }
    assert_eq!(wrap::LABEL, b"veydan-pq-wrap/1");
    assert_eq!(envelope::LABEL, b"veydan-pq-env/1");
    assert_eq!((wrap::VERSION, envelope::VERSION), (0x50, 0x51));
}

#[test]
fn the_hybrid_key_changes_with_every_input() {
    let mut stream = Stream::new("every input");
    let (ss_m, ss_x, sender, receiver) = (
        stream.block(),
        stream.block(),
        stream.block(),
        stream.block(),
    );
    let ct: [u8; CT_LEN] = stream.bytes(CT_LEN).try_into().expect("1088 bytes");
    let ek: [u8; EK_LEN] = stream.bytes(EK_LEN).try_into().expect("1184 bytes");
    let base = || Transcript {
        version: 0x51,
        ct: &ct,
        sender: &sender,
        ek: &ek,
        receiver: &receiver,
        context: b"context",
    };
    let key = hybrid::key(b"label", &ss_m, &ss_x, &base());
    let flip = |bytes: &[u8]| {
        let mut out = bytes.to_vec();
        *out.last_mut().expect("a byte") ^= 1;
        out
    };
    let mut others = vec![
        hybrid::key(b"labem", &ss_m, &ss_x, &base()),
        hybrid::key(
            b"label",
            &flip(&ss_m).try_into().expect("32"),
            &ss_x,
            &base(),
        ),
        hybrid::key(
            b"label",
            &ss_m,
            &flip(&ss_x).try_into().expect("32"),
            &base(),
        ),
        // The two secrets are not interchangeable.
        hybrid::key(b"label", &ss_x, &ss_m, &base()),
        hybrid::key(
            b"label",
            &ss_m,
            &ss_x,
            &Transcript {
                version: 0x50,
                ..base()
            },
        ),
        hybrid::key(
            b"label",
            &ss_m,
            &ss_x,
            &Transcript {
                ct: &flip(&ct).try_into().expect("ct"),
                ..base()
            },
        ),
        hybrid::key(
            b"label",
            &ss_m,
            &ss_x,
            &Transcript {
                sender: &flip(&sender).try_into().expect("32"),
                ..base()
            },
        ),
        hybrid::key(
            b"label",
            &ss_m,
            &ss_x,
            &Transcript {
                ek: &flip(&ek).try_into().expect("ek"),
                ..base()
            },
        ),
        hybrid::key(
            b"label",
            &ss_m,
            &ss_x,
            &Transcript {
                receiver: &flip(&receiver).try_into().expect("32"),
                ..base()
            },
        ),
        // The sender and the receiver are not interchangeable either.
        hybrid::key(
            b"label",
            &ss_m,
            &ss_x,
            &Transcript {
                sender: &receiver,
                receiver: &sender,
                ..base()
            },
        ),
        hybrid::key(
            b"label",
            &ss_m,
            &ss_x,
            &Transcript {
                context: b"contexu",
                ..base()
            },
        ),
        hybrid::key(
            b"label",
            &ss_m,
            &ss_x,
            &Transcript {
                context: b"context ",
                ..base()
            },
        ),
        hybrid::key(
            b"label",
            &ss_m,
            &ss_x,
            &Transcript {
                context: b"",
                ..base()
            },
        ),
    ];
    others.push(key.clone());
    for (i, a) in others.iter().enumerate() {
        for b in &others[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

// ─── The envelope ───────────────────────────────────────────────────────────

const GROUP_KEY: [u8; 32] = [0xc4; 32];
const CONTEXT: &[u8] = b"group 3f2a9c1e, key 7";

#[test]
fn an_envelope_opens_for_the_one_it_was_sealed_to_under_its_context() {
    let anna = person("anna");
    let sealed = envelope::seal(&anna.npub, anna.kem.public_key(), CONTEXT, &GROUP_KEY)
        .expect("an envelope");
    assert_eq!(sealed.len(), envelope::LEN);
    assert_eq!(envelope::LEN, 1220);
    assert_eq!(B64.encode(sealed).len(), 1628);
    assert_eq!(
        *envelope::open(&anna.nsec, &anna.kem, CONTEXT, &sealed).expect("it opens"),
        GROUP_KEY
    );
    // No context is a context too.
    let bare =
        envelope::seal(&anna.npub, anna.kem.public_key(), b"", &GROUP_KEY).expect("an envelope");
    assert_eq!(
        *envelope::open(&anna.nsec, &anna.kem, b"", &bare).expect("it opens"),
        GROUP_KEY
    );
}

#[test]
fn an_envelope_does_not_open_with_the_nsec_alone_nor_with_the_kem_secret_alone() {
    let anna = person("anna");
    let thief = person("thief");
    let sealed = envelope::seal(&anna.npub, anna.kem.public_key(), CONTEXT, &GROUP_KEY)
        .expect("an envelope");
    assert_eq!(
        envelope::open(&anna.nsec, &thief.kem, CONTEXT, &sealed),
        Err(OpenError)
    );
    assert_eq!(
        envelope::open(&thief.nsec, &anna.kem, CONTEXT, &sealed),
        Err(OpenError)
    );
    assert_eq!(
        envelope::open(&thief.nsec, &thief.kem, CONTEXT, &sealed),
        Err(OpenError)
    );

    // By hand with the nsec: the classical secret and the transcript are
    // right, the secret of ML-KEM is not there.
    let ct: &[u8; CT_LEN] = sealed[1..1 + CT_LEN].try_into().expect("a ciphertext");
    let onetime: [u8; 32] = sealed[1 + CT_LEN..33 + CT_LEN].try_into().expect("a key");
    let ss_x = hybrid::ecdh_x(
        &anna.nsec,
        &secp256k1::XOnlyPublicKey::from_byte_array(&onetime).expect("a key"),
    );
    let transcript = Transcript {
        version: envelope::VERSION,
        ct,
        sender: &onetime,
        ek: anna.kem.public_key().as_bytes(),
        receiver: &anna.npub.serialize(),
        context: CONTEXT,
    };
    for guess in [*thief.kem.decapsulate(ct), [0u8; 32], *ss_x] {
        assert!(body::decrypt(
            &hybrid::key(envelope::LABEL, &guess, &ss_x, &transcript),
            &sealed[33 + CT_LEN..]
        )
        .is_err());
    }
    let key = hybrid::key(
        envelope::LABEL,
        &anna.kem.decapsulate(ct),
        &ss_x,
        &transcript,
    );
    assert_eq!(
        &body::decrypt(&key, &sealed[33 + CT_LEN..]).expect("it opens")[..],
        &GROUP_KEY[..]
    );
}

#[test]
fn an_envelope_opens_only_under_the_context_it_was_sealed_under() {
    let anna = person("anna");
    let sealed = envelope::seal(&anna.npub, anna.kem.public_key(), CONTEXT, &GROUP_KEY)
        .expect("an envelope");
    for context in [
        &b""[..],
        b"group 3f2a9c1e, key 8",
        b"group 3f2a9c1e, key 7 ",
        b"group 3f2a9c1e",
    ] {
        assert_eq!(
            envelope::open(&anna.nsec, &anna.kem, context, &sealed),
            Err(OpenError)
        );
    }
}

#[test]
fn any_flipped_bit_of_an_envelope_fails_with_the_same_error() {
    let anna = person("anna");
    let sealed = envelope::seal(&anna.npub, anna.kem.public_key(), CONTEXT, &GROUP_KEY)
        .expect("an envelope");
    let mut stream = Stream::new("bits of an envelope");
    for at in 0..sealed.len() {
        // Every bit of the version byte, of the one-time key and of the
        // payload; one bit of every byte of the ML-KEM ciphertext.
        let bits: Vec<usize> = if at == 0 || at > CT_LEN {
            (0..8).collect()
        } else {
            vec![stream.below(8)]
        };
        for bit in bits {
            let mut changed = sealed;
            changed[at] ^= 1 << bit;
            assert_eq!(
                envelope::open(&anna.nsec, &anna.kem, CONTEXT, &changed),
                Err(OpenError),
                "byte {at} bit {bit}"
            );
        }
    }
    for len in [
        0,
        1,
        envelope::LEN - 1,
        envelope::LEN + 1,
        2 * envelope::LEN,
    ] {
        let mut other = sealed.to_vec();
        other.resize(len, 0);
        assert_eq!(
            envelope::open(&anna.nsec, &anna.kem, CONTEXT, &other),
            Err(OpenError),
            "{len}"
        );
    }
}

#[test]
fn every_envelope_has_a_one_time_key_of_its_own() {
    let anna = person("anna");
    let a = envelope::seal(&anna.npub, anna.kem.public_key(), CONTEXT, &GROUP_KEY)
        .expect("an envelope");
    let b = envelope::seal(&anna.npub, anna.kem.public_key(), CONTEXT, &GROUP_KEY)
        .expect("an envelope");
    for range in [
        1..1 + CT_LEN,
        1 + CT_LEN..33 + CT_LEN,
        34 + CT_LEN..66 + CT_LEN,
        66 + CT_LEN..100 + CT_LEN,
        100 + CT_LEN..envelope::LEN,
    ] {
        assert_ne!(a[range.clone()], b[range]);
    }
}

/// The same one-time key, the same randomness and the same receiver give
/// one key to a wrap and another to an envelope: nothing sealed as one
/// opens as the other.
#[test]
fn an_envelope_is_no_wrap_and_a_wrap_is_no_envelope() {
    let anna = person("anna");
    let onetime = Stream::new("one key for both").secret_key();
    let (m, nonce) = ([5u8; 32], [6u8; 32]);
    let text = "0123456789abcdef0123456789abcdef";
    let secret: [u8; 32] = text.as_bytes().try_into().expect("32 bytes");
    let wrapped = wrap::seal_with(
        &onetime,
        &anna.npub,
        anna.kem.public_key(),
        text,
        &m,
        &nonce,
    )
    .expect("a wrap");
    let sealed = envelope::seal_with(
        &anna.npub,
        anna.kem.public_key(),
        b"",
        &secret,
        &onetime,
        &m,
        &nonce,
    )
    .expect("an envelope");
    let raw = B64.decode(&wrapped).expect("base64");
    // The same ML-KEM ciphertext and nonce, another ciphertext and mac.
    assert_eq!(raw[1..1 + CT_LEN], sealed[1..1 + CT_LEN]);
    assert_ne!(raw[34 + CT_LEN..], sealed[66 + CT_LEN..]);

    // The wrap dressed as an envelope, the envelope dressed as a wrap.
    let as_envelope = [
        &[envelope::VERSION][..],
        &raw[1..1 + CT_LEN],
        &hybrid::xonly_of(&onetime),
        &raw[1 + CT_LEN..],
    ]
    .concat();
    assert_eq!(as_envelope.len(), envelope::LEN);
    assert_eq!(
        envelope::open(&anna.nsec, &anna.kem, b"", &as_envelope),
        Err(OpenError)
    );
    let as_wrap = B64.encode(
        [
            &[wrap::VERSION][..],
            &sealed[1..1 + CT_LEN],
            &sealed[33 + CT_LEN..],
        ]
        .concat(),
    );
    assert!(wrap::is_hybrid(&as_wrap));
    assert_eq!(
        wrap::open(&anna.nsec, &anna.kem, &public_of(&onetime), &as_wrap),
        Err(OpenError)
    );
    // Both open as what they are.
    assert_eq!(
        wrap::open(&anna.nsec, &anna.kem, &public_of(&onetime), &wrapped).as_deref(),
        Ok(text)
    );
    assert_eq!(
        *envelope::open(&anna.nsec, &anna.kem, b"", &sealed).expect("it opens"),
        secret
    );
}
