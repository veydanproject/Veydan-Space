// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Input nobody made on purpose: noise of every length, right lengths of
//! noise, real values cut and scribbled on. Every parser may fail; none
//! may panic, and nothing but the real value opens.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

use super::{person, public_of, Stream};
use crate::kem::{KemPublicKey, CT_LEN, EK_LEN};
use crate::record::KeyRecord;
use crate::{body, envelope, wrap};

const ROUNDS: usize = 300;

/// Text of printable and unprintable characters.
fn noise_text(stream: &mut Stream, len: usize) -> String {
    String::from_utf8_lossy(&stream.bytes(len)).into_owned()
}

/// `value` with one byte overwritten, or cut, or with noise appended.
fn scribbled(stream: &mut Stream, value: &[u8]) -> Vec<u8> {
    let mut out = value.to_vec();
    match stream.below(3) {
        0 => {
            let at = stream.below(out.len());
            out[at] = out[at].wrapping_add(1 + stream.below(255) as u8);
        }
        1 => out.truncate(stream.below(out.len())),
        _ => {
            let extra = 1 + stream.below(64);
            out.extend_from_slice(&stream.bytes(extra));
        }
    }
    out
}

#[test]
fn noise_is_no_wrap() {
    let anna = person("anna");
    let wrapper = public_of(&Stream::new("noise wrapper").secret_key());
    let mut stream = Stream::new("noise wraps");
    for round in 0..ROUNDS {
        // Text of any length; base64 of noise of any length; base64 of
        // noise of a length a wrap has, with the right first byte.
        let len = stream.below(4000);
        let text = noise_text(&mut stream, len);
        assert!(wrap::open(&anna.nsec, &anna.kem, &wrapper, &text).is_err());
        let _ = wrap::is_hybrid(&text);

        let len = stream.below(3000);
        let encoded = B64.encode(stream.bytes(len));
        assert!(wrap::open(&anna.nsec, &anna.kem, &wrapper, &encoded).is_err());
        assert!(!wrap::is_hybrid(&encoded) || encoded.starts_with('U'));

        let steps = stream.below(8);
        let mut framed = stream.bytes(1 + CT_LEN + 99 + 32 * steps);
        framed[0] = wrap::VERSION;
        if round % 2 == 0 {
            framed[1 + CT_LEN] = 0x02;
        }
        let encoded = B64.encode(&framed);
        assert!(wrap::is_hybrid(&encoded));
        assert!(wrap::open(&anna.nsec, &anna.kem, &wrapper, &encoded).is_err());
    }
}

#[test]
fn a_scribbled_wrap_is_no_wrap() {
    let anna = person("anna");
    let wrapper = Stream::new("scribbled wrapper").secret_key();
    let content =
        wrap::seal(&wrapper, &anna.npub, anna.kem.public_key(), "a seal").expect("a wrap");
    let raw = B64.decode(&content).expect("base64");
    let mut stream = Stream::new("scribbled wraps");
    for _ in 0..ROUNDS {
        // The bytes scribbled on, then the text itself.
        let changed = B64.encode(scribbled(&mut stream, &raw));
        assert!(wrap::open(&anna.nsec, &anna.kem, &public_of(&wrapper), &changed).is_err());
        let _ = wrap::is_hybrid(&changed);
        let changed =
            String::from_utf8_lossy(&scribbled(&mut stream, content.as_bytes())).into_owned();
        // A character of base64 changed in the last quantum may spell the
        // same bytes only if it is the same character.
        assert!(
            changed == content
                || wrap::open(&anna.nsec, &anna.kem, &public_of(&wrapper), &changed).is_err()
        );
        let _ = wrap::is_hybrid(&changed);
    }
    assert!(wrap::open(&anna.nsec, &anna.kem, &public_of(&wrapper), &content).is_ok());
}

#[test]
fn noise_is_no_envelope() {
    let anna = person("anna");
    let sealed = envelope::seal(&anna.npub, anna.kem.public_key(), b"context", &[1u8; 32])
        .expect("an envelope");
    let mut stream = Stream::new("noise envelopes");
    for _ in 0..ROUNDS {
        let len = stream.below(2600);
        assert!(envelope::open(&anna.nsec, &anna.kem, b"context", &stream.bytes(len)).is_err());
        // The right length and the right first bytes: half of the noise is
        // the x of a point, and ML-KEM takes any ciphertext.
        let mut framed = stream.bytes(envelope::LEN);
        framed[0] = envelope::VERSION;
        framed[33 + CT_LEN] = 0x02;
        assert!(envelope::open(&anna.nsec, &anna.kem, b"context", &framed).is_err());
        assert!(envelope::open(
            &anna.nsec,
            &anna.kem,
            b"context",
            &scribbled(&mut stream, &sealed)
        )
        .is_err());
        let len = stream.below(300);
        assert!(envelope::open(&anna.nsec, &anna.kem, &stream.bytes(len), &sealed).is_err());
    }
    assert!(envelope::open(&anna.nsec, &anna.kem, b"context", &sealed).is_ok());
}

#[test]
fn noise_is_no_key_and_no_record() {
    let anna = person("anna");
    let key = anna.kem.public_key();
    let record = KeyRecord {
        kem: key.clone(),
        generation: 1,
    }
    .to_content();
    let mut stream = Stream::new("noise keys");
    let mut taken = 0;
    for _ in 0..ROUNDS {
        let len = stream.below(2 * EK_LEN);
        assert!(KemPublicKey::from_bytes(&stream.bytes(len)).is_err());
        // 1184 bytes of noise pass the check of FIPS 203 only when each of
        // the 768 coefficients happens to be below q: never.
        taken += usize::from(KemPublicKey::from_bytes(&stream.bytes(EK_LEN)).is_ok());
        let len = stream.below(2000);
        assert!(KemPublicKey::from_base64(&noise_text(&mut stream, len)).is_err());
        let _ = KemPublicKey::from_base64(&B64.encode(scribbled(&mut stream, key.as_bytes())));

        let len = stream.below(3000);
        assert!(KeyRecord::parse(&noise_text(&mut stream, len)).is_err());
        let changed =
            String::from_utf8_lossy(&scribbled(&mut stream, record.as_bytes())).into_owned();
        if let Ok(parsed) = KeyRecord::parse(&changed) {
            // What still reads is a record with a valid key: a changed
            // digit of gen, a changed character of the key.
            assert_eq!(KeyRecord::parse(&parsed.to_content()), Ok(parsed));
        }
    }
    assert_eq!(taken, 0);
}

#[test]
fn noise_is_no_body() {
    let mut stream = Stream::new("noise bodies");
    for _ in 0..ROUNDS {
        let key = stream.block();
        let len = stream.below(700);
        let mut payload = stream.bytes(len);
        assert!(body::decrypt(&key, &payload).is_err());
        if let Some(first) = payload.first_mut() {
            *first = 0x02;
        }
        assert!(body::decrypt(&key, &payload).is_err());
    }
}
