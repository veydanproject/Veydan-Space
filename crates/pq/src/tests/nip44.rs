// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The classical half against NIP-44 v2: the ECDH of `hybrid.rs` and the
//! body of `body.rs` on the official vectors of the NIP (the file the
//! messenger keeps, `crates/messenger/evidence/tests/nip44.vectors.json`,
//! read where it lies and checked by the hash the NIP publishes), and the
//! body against the NIP-44 of the `nostr` crate, each opening the other:
//! also past 65535 bytes, where the vectors of the NIP end and `nostr`
//! writes the extended length, and at the bound of this crate.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chacha20::cipher::{KeyIvInit, StreamCipher};
use chacha20::ChaCha20;
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use nostr::nips::nip44::v2::{decrypt_to_bytes, encrypt_to_bytes_with_nonce, ConversationKey};
use secp256k1::{SecretKey, XOnlyPublicKey};
use serde_json::Value;
use sha2::Sha256;

use super::{sha256_hex, unhex_n, Stream};
use crate::body::{self, MessageKeys};
use crate::hybrid;

/// `sha256sum nip44.vectors.json` of NIP-44.
const OFFICIAL_SHA256: &str = "269ed0f69e4c192512cc779e78c555090cebc7c785b609e338a62afc3ce25040";

fn vectors() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../messenger/evidence/tests/nip44.vectors.json"
    );
    let text = std::fs::read(path)
        .unwrap_or_else(|e| panic!("the official vectors of NIP-44 at {path}: {e}"));
    assert_eq!(
        sha256_hex(&text),
        OFFICIAL_SHA256,
        "the vectors are not the published ones"
    );
    serde_json::from_slice::<Value>(&text).expect("the vectors are JSON")["v2"].take()
}

fn list<'a>(value: &'a Value, path: &[&str]) -> &'a Vec<Value> {
    let mut at = value;
    for part in path {
        at = &at[*part];
    }
    let found = at
        .as_array()
        .unwrap_or_else(|| panic!("{path:?} is a list"));
    assert!(!found.is_empty(), "{path:?} is empty");
    found
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field} is text"))
}

/// The conversation key of NIP-44 from the shared x of this crate.
fn conversation_key(x: &[u8; 32]) -> [u8; 32] {
    let (prk, _) = Hkdf::<Sha256>::extract(Some(b"nip44-v2"), x);
    prk.into()
}

#[test]
fn the_shared_secret_of_this_crate_is_the_one_nip44_derives_its_key_from() {
    let v = vectors();
    for case in list(&v, &["valid", "get_conversation_key"]) {
        let sec1 = SecretKey::from_byte_array(&unhex_n(text(case, "sec1"))).expect("sec1");
        let pub2 = XOnlyPublicKey::from_byte_array(&unhex_n(text(case, "pub2"))).expect("pub2");
        let x = hybrid::ecdh_x(&sec1, &pub2);
        assert_eq!(
            hex::encode(conversation_key(&x)),
            text(case, "conversation_key")
        );
        // And the one the nostr crate derives.
        let theirs = ConversationKey::derive(
            &nostr::key::SecretKey::from_slice(&sec1.secret_bytes()).expect("sec1"),
            &nostr::key::PublicKey::from_slice(&pub2.serialize()).expect("pub2"),
        )
        .expect("a conversation key");
        assert_eq!(theirs.as_bytes(), conversation_key(&x));
    }
}

#[test]
fn the_shared_secret_is_the_same_from_either_side() {
    let v = vectors();
    for case in list(&v, &["valid", "encrypt_decrypt"]) {
        let sec1 = SecretKey::from_byte_array(&unhex_n(text(case, "sec1"))).expect("sec1");
        let sec2 = SecretKey::from_byte_array(&unhex_n(text(case, "sec2"))).expect("sec2");
        let x = hybrid::ecdh_x(&sec1, &super::public_of(&sec2));
        assert_eq!(x, hybrid::ecdh_x(&sec2, &super::public_of(&sec1)));
        assert_eq!(
            hex::encode(conversation_key(&x)),
            text(case, "conversation_key")
        );
    }
}

/// The keys NIP-44 refuses never reach the functions of this crate: its
/// types take no scalar outside the group and no x that is off the curve.
#[test]
fn a_key_nip44_refuses_is_no_key_here() {
    let v = vectors();
    for case in list(&v, &["invalid", "get_conversation_key"]) {
        let sec1 = SecretKey::from_byte_array(&unhex_n(text(case, "sec1")));
        let pub2 = XOnlyPublicKey::from_byte_array(&unhex_n(text(case, "pub2")));
        assert!(sec1.is_err() || pub2.is_err(), "{}", text(case, "note"));
    }
}

#[test]
fn the_message_keys_are_those_of_nip44() {
    let v = vectors();
    let section = &v["valid"]["get_message_keys"];
    let key: [u8; 32] = unhex_n(text(section, "conversation_key"));
    for case in list(section, &["keys"]) {
        let keys = MessageKeys::derive(&key, &unhex_n(text(case, "nonce"))).expect("keys");
        assert_eq!(hex::encode(keys.chacha_key()), text(case, "chacha_key"));
        assert_eq!(hex::encode(keys.chacha_nonce()), text(case, "chacha_nonce"));
        assert_eq!(hex::encode(keys.hmac_key()), text(case, "hmac_key"));
    }
}

#[test]
fn the_padding_is_that_of_nip44() {
    let v = vectors();
    for case in list(&v, &["valid", "calc_padded_len"]) {
        let len = case[0].as_u64().expect("a length") as usize;
        assert_eq!(
            body::padded_len(len) as u64,
            case[1].as_u64().expect("a length"),
            "{len}"
        );
    }
}

#[test]
fn the_body_gives_the_payloads_of_nip44_and_opens_them() {
    let v = vectors();
    for case in list(&v, &["valid", "encrypt_decrypt"]) {
        let key: [u8; 32] = unhex_n(text(case, "conversation_key"));
        let plaintext = text(case, "plaintext");
        let payload = body::encrypt(&key, &unhex_n(text(case, "nonce")), plaintext.as_bytes())
            .expect("a payload");
        assert_eq!(B64.encode(&payload), text(case, "payload"));
        assert_eq!(payload.len(), body::payload_len(plaintext.len()));
        let opened = body::decrypt(&key, &B64.decode(text(case, "payload")).expect("base64"))
            .expect("it opens");
        assert_eq!(&opened[..], plaintext.as_bytes());
    }
}

#[test]
fn the_body_gives_the_long_payloads_of_nip44() {
    let v = vectors();
    for case in list(&v, &["valid", "encrypt_decrypt_long_msg"]) {
        let key: [u8; 32] = unhex_n(text(case, "conversation_key"));
        let plaintext =
            text(case, "pattern").repeat(case["repeat"].as_u64().expect("a count") as usize);
        assert_eq!(
            sha256_hex(plaintext.as_bytes()),
            text(case, "plaintext_sha256")
        );
        let payload = body::encrypt(&key, &unhex_n(text(case, "nonce")), plaintext.as_bytes())
            .expect("a payload");
        assert_eq!(
            sha256_hex(B64.encode(&payload).as_bytes()),
            text(case, "payload_sha256")
        );
        assert_eq!(
            &body::decrypt(&key, &payload).expect("it opens")[..],
            plaintext.as_bytes()
        );
    }
}

/// The lengths the vectors of the NIP list as refused are those of
/// NIP-44 v2 as first written: no plaintext, and one over 65535 bytes. No
/// plaintext is refused here too. Over 65535 the body writes the extended
/// length, as `nostr` does, up to its own bound, and refuses past it.
#[test]
fn the_body_refuses_no_plaintext_and_one_past_its_bound() {
    let v = vectors();
    let key = [7u8; 32];
    let mut seen = Vec::new();
    for case in list(&v, &["invalid", "encrypt_msg_lengths"]) {
        let len = case.as_u64().expect("a length") as usize;
        let sealed = body::encrypt(&key, &[1u8; 32], &vec![b'a'; len]);
        assert_eq!(
            sealed.is_ok(),
            (1..=body::MAX_PLAINTEXT).contains(&len),
            "{len}"
        );
        seen.push(len);
    }
    // What the list holds: nothing, the first extended length (taken now),
    // and lengths past the bound.
    assert_eq!(seen, [0, 65_536, 100_000, 10_000_000]);
    assert_eq!(body::MAX_PLAINTEXT, 81_920);
    assert!(body::encrypt(&key, &[1u8; 32], &vec![b'a'; body::MAX_PLAINTEXT]).is_ok());
    assert!(body::encrypt(&key, &[1u8; 32], &vec![b'a'; body::MAX_PLAINTEXT + 1]).is_err());
    assert!(body::encrypt(&key, &[1u8; 32], &[]).is_err());
}

/// Every payload NIP-44 lists as one that must not open: a wrong version,
/// a broken base64, a changed mac, a wrong padding, a wrong length.
#[test]
fn the_body_refuses_the_payloads_nip44_refuses() {
    let v = vectors();
    for case in list(&v, &["invalid", "decrypt"]) {
        let key: [u8; 32] = unhex_n(text(case, "conversation_key"));
        // What is no base64 is refused before the body, by whoever decodes.
        let Ok(payload) = B64.decode(text(case, "payload")) else {
            continue;
        };
        assert!(
            body::decrypt(&key, &payload).is_err(),
            "{}",
            text(case, "note")
        );
    }
}

/// The lengths around every step of the padding, around the first length
/// written the long way (65536) and up to the bound: above 65536 the
/// padding has one step within it, 81920.
const LENGTHS: [usize; 23] = [
    1,
    2,
    31,
    32,
    33,
    63,
    64,
    65,
    255,
    256,
    257,
    1000,
    4096,
    32768,
    65534,
    65535,
    65536,
    65537,
    70000,
    81919,
    body::MAX_PLAINTEXT - 16384,
    body::MAX_PLAINTEXT - 16383,
    body::MAX_PLAINTEXT,
];

#[test]
fn nostr_opens_the_body_of_this_crate() {
    let mut stream = Stream::new("body to nostr");
    for len in LENGTHS {
        let key = stream.block();
        let plaintext = stream.bytes(len);
        let payload = body::encrypt(&key, &stream.block(), &plaintext).expect("a payload");
        assert_eq!(payload.len(), body::payload_len(len), "{len}");
        let opened =
            decrypt_to_bytes(&ConversationKey::new(key), &payload).expect("nostr opens it");
        assert_eq!(opened, plaintext, "{len}");
    }
}

#[test]
fn this_crate_opens_the_body_of_nostr() {
    let mut stream = Stream::new("nostr to body");
    for len in LENGTHS {
        let key = stream.block();
        let plaintext = stream.bytes(len);
        let nonce = stream.block();
        let payload = encrypt_to_bytes_with_nonce(&ConversationKey::new(key), &plaintext, nonce)
            .expect("a payload");
        assert_eq!(
            payload,
            body::encrypt(&key, &nonce, &plaintext).expect("a payload"),
            "{len}"
        );
        assert_eq!(
            &body::decrypt(&key, &payload).expect("it opens")[..],
            &plaintext[..],
            "{len}"
        );
    }
}

/// Up to 65535 bytes nothing changed with the extended length: every
/// length to 2048 and a walk through the rest give the payload `nostr`
/// gives, which is the payload of NIP-44 v2 as first written.
#[test]
fn a_plaintext_up_to_65535_bytes_gives_the_payload_it_always_gave() {
    let mut stream = Stream::new("short payloads");
    let key = stream.block();
    let nonce = stream.block();
    let plaintext = stream.bytes(65_535);
    for len in (1..=2048)
        .chain((2049..65_535).step_by(509))
        .chain([65_535])
    {
        let payload = body::encrypt(&key, &nonce, &plaintext[..len]).expect("a payload");
        assert_eq!(
            payload.len(),
            1 + 32 + 2 + body::padded_len(len) + 32,
            "{len}"
        );
        let theirs =
            encrypt_to_bytes_with_nonce(&ConversationKey::new(key), &plaintext[..len], nonce)
                .expect("a payload");
        assert!(payload == theirs, "{len}");
        assert!(
            body::decrypt(&key, &payload).is_ok_and(|p| p[..] == plaintext[..len]),
            "{len}"
        );
    }
}

/// The padded plaintext of a payload: its ciphertext under the keys of its
/// nonce, by ChaCha20 called here and not by the body.
fn padded_of(key: &[u8; 32], payload: &[u8]) -> Vec<u8> {
    let nonce: [u8; 32] = payload[1..33].try_into().expect("a nonce");
    let keys = MessageKeys::derive(key, &nonce).expect("keys");
    let mut padded = payload[33..payload.len() - 32].to_vec();
    ChaCha20::new_from_slices(keys.chacha_key(), keys.chacha_nonce())
        .expect("a cipher")
        .apply_keystream(&mut padded);
    padded
}

/// A payload with a right mac over whatever stands for the padded
/// plaintext: what a sender who holds the key and does not follow the
/// rules of the length would make.
fn payload_of(key: &[u8; 32], nonce: &[u8; 32], padded: &[u8]) -> Vec<u8> {
    let keys = MessageKeys::derive(key, nonce).expect("keys");
    let mut ciphertext = padded.to_vec();
    ChaCha20::new_from_slices(keys.chacha_key(), keys.chacha_nonce())
        .expect("a cipher")
        .apply_keystream(&mut ciphertext);
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(keys.hmac_key()).expect("a mac");
    mac.update(nonce);
    mac.update(&ciphertext);
    let mut payload = vec![0x02];
    payload.extend_from_slice(nonce);
    payload.extend_from_slice(&ciphertext);
    payload.extend_from_slice(&mac.finalize().into_bytes());
    payload
}

/// `prefix ‖ plaintext of len bytes ‖ zeros` up to `total` bytes.
fn padded(prefix: &[u8], len: usize, total: usize) -> Vec<u8> {
    let mut out = prefix.to_vec();
    out.extend(std::iter::repeat_n(b'a', len));
    assert!(out.len() <= total, "the plaintext fits");
    out.resize(total, 0);
    out
}

fn long_prefix(len: u32) -> Vec<u8> {
    [&[0u8, 0][..], &len.to_be_bytes()].concat()
}

/// The length under the cipher: two bytes up to 65535, two zero bytes and
/// four of length from 65536 on, then the plaintext, then zeros up to the
/// padded size.
#[test]
fn the_length_is_written_in_two_bytes_up_to_65535_and_in_six_from_65536() {
    let mut stream = Stream::new("the prefix");
    for (len, prefix, size) in [
        (1usize, vec![0x00, 0x01], 2 + 32),
        (65_535, vec![0xff, 0xff], 2 + 65_536),
        (65_536, vec![0, 0, 0x00, 0x01, 0x00, 0x00], 6 + 65_536),
        (65_537, vec![0, 0, 0x00, 0x01, 0x00, 0x01], 6 + 81_920),
        (81_920, vec![0, 0, 0x00, 0x01, 0x40, 0x00], 6 + 81_920),
    ] {
        let key = stream.block();
        let plaintext = stream.bytes(len);
        let payload = body::encrypt(&key, &stream.block(), &plaintext).expect("a payload");
        assert_eq!(payload.len(), 1 + 32 + size + 32, "{len}");
        let under = padded_of(&key, &payload);
        assert_eq!(under.len(), size, "{len}");
        assert_eq!(&under[..prefix.len()], &prefix[..], "{len}");
        assert_eq!(
            &under[prefix.len()..prefix.len() + len],
            &plaintext[..],
            "{len}"
        );
        assert!(under[prefix.len() + len..].iter().all(|b| *b == 0), "{len}");
        // Put together again by hand, it is the payload.
        let nonce: [u8; 32] = payload[1..33].try_into().expect("a nonce");
        assert_eq!(payload_of(&key, &nonce, &under), payload, "{len}");
    }
}

/// A length has one spelling and a padded size that is its own. Each
/// payload below has a right mac, so only the rule of the length refuses
/// it; `nostr` gives the same answer to every one that is within the bound
/// of this crate.
#[test]
fn a_length_spelled_another_way_or_a_wrong_padded_size_does_not_open() {
    let key = [3u8; 32];
    let nonce = [4u8; 32];
    let step = 16_384;
    // (what it is, the padded plaintext, does it open)
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        // The right ones, by the same hand: the helper is no reason of a refusal.
        (
            "65535 in two bytes",
            padded(&[0xff, 0xff], 65_535, 2 + 65_536),
            true,
        ),
        (
            "65536 in six bytes",
            padded(&long_prefix(65_536), 65_536, 6 + 65_536),
            true,
        ),
        (
            "65537 in six bytes",
            padded(&long_prefix(65_537), 65_537, 6 + 81_920),
            true,
        ),
        (
            "the bound in six bytes",
            padded(&long_prefix(81_920), 81_920, 6 + 81_920),
            true,
        ),
        // Two zero bytes announce a length of 65536 and more, nothing less.
        (
            "no plaintext, the long way",
            padded(&long_prefix(0), 0, 6 + 32),
            false,
        ),
        ("no plaintext, two bytes", padded(&[0, 0], 0, 2 + 32), false),
        (
            "one byte, the long way",
            padded(&long_prefix(1), 1, 6 + 32),
            false,
        ),
        (
            "1000 bytes, the long way",
            padded(&long_prefix(1000), 1000, 6 + 1024),
            false,
        ),
        (
            "65535 bytes, the long way",
            padded(&long_prefix(65_535), 65_535, 6 + 65_536),
            false,
        ),
        // The padded size is the one of the length: no byte more, none less.
        (
            "65536: a byte more",
            padded(&long_prefix(65_536), 65_536, 6 + 65_536 + 1),
            false,
        ),
        (
            "65536: a byte less",
            padded(&long_prefix(65_536), 65_535, 6 + 65_536 - 1),
            false,
        ),
        (
            "65536: a step more",
            padded(&long_prefix(65_536), 65_536, 6 + 65_536 + step),
            false,
        ),
        (
            "65536: the size of the short form",
            padded(&long_prefix(65_536), 65_532, 2 + 65_536),
            false,
        ),
        (
            "65537: the padded size of 65536",
            padded(&long_prefix(65_537), 65_536, 6 + 65_536),
            false,
        ),
        (
            "65537: unpadded",
            padded(&long_prefix(65_537), 65_537, 6 + 65_537),
            false,
        ),
        (
            "70000: a step short",
            padded(&long_prefix(70_000), 65_536, 6 + 65_536),
            false,
        ),
        (
            "65535: the size of the long form",
            padded(&[0xff, 0xff], 65_535, 6 + 65_536),
            false,
        ),
        (
            "65535: a step more",
            padded(&[0xff, 0xff], 65_535, 2 + 81_920),
            false,
        ),
        // A length that is not there: more than the bytes present.
        (
            "4 GB declared, 38 bytes present",
            padded(&long_prefix(u32::MAX), 0, 6 + 32),
            false,
        ),
        (
            "4 GB declared, 64 KB present",
            padded(&long_prefix(u32::MAX), 65_536, 6 + 65_536),
            false,
        ),
        (
            "16 MB declared, 80 KB present",
            padded(&long_prefix(1 << 24), 81_920, 6 + 81_920),
            false,
        ),
        (
            "the bound and one declared, the bound present",
            padded(&long_prefix(81_921), 81_920, 6 + 81_920),
            false,
        ),
        (
            "65535 declared in two bytes, 32 present",
            padded(&[0xff, 0xff], 32, 2 + 32),
            false,
        ),
    ];
    for (what, under, opens) in cases {
        let payload = payload_of(&key, &nonce, &under);
        let here = body::decrypt(&key, &payload);
        assert_eq!(here.is_ok(), opens, "{what}");
        let theirs = decrypt_to_bytes(&ConversationKey::new(key), &payload);
        assert_eq!(theirs.is_ok(), opens, "nostr: {what}");
        if let (Ok(here), Ok(theirs)) = (here, theirs) {
            assert_eq!(&here[..], &theirs[..], "{what}");
        }
    }
}

/// Past the bound `nostr` goes on (to 2³² − 1 bytes) and this crate does
/// not: a payload of the bound and one byte, right in everything else, is
/// refused, and so is anything longer, by its size alone.
#[test]
fn a_plaintext_past_the_bound_does_not_open_though_nostr_made_it() {
    let mut stream = Stream::new("past the bound");
    for len in [body::MAX_PLAINTEXT + 1, 98_304, 98_305, 131_072, 300_000] {
        let key = stream.block();
        let plaintext = stream.bytes(len);
        let payload =
            encrypt_to_bytes_with_nonce(&ConversationKey::new(key), &plaintext, stream.block())
                .expect("nostr seals it");
        assert!(
            payload.len() > body::payload_len(body::MAX_PLAINTEXT),
            "{len}"
        );
        assert_eq!(body::decrypt(&key, &payload), Err(body::BodyError), "{len}");
        assert_eq!(
            decrypt_to_bytes(&ConversationKey::new(key), &payload).expect("nostr opens its own"),
            plaintext,
            "{len}"
        );
    }
    // The longest payload there is, and the same with one byte more.
    let key = stream.block();
    let longest = body::encrypt(&key, &stream.block(), &stream.bytes(body::MAX_PLAINTEXT))
        .expect("a payload");
    assert_eq!(longest.len(), 1 + 32 + 6 + 81_920 + 32);
    assert_eq!(longest.len(), body::payload_len(body::MAX_PLAINTEXT));
    assert!(body::decrypt(&key, &longest).is_ok());
    let mut longer = longest.clone();
    longer.push(0);
    assert!(body::decrypt(&key, &longer).is_err());
    assert!(body::decrypt(&key, &vec![0x02; 4 << 20]).is_err());
}

/// What follows the plaintext is not looked at, here as in the NIP and in
/// `nostr`: it is under the mac, so only the sender can write it, and a
/// sender has the nonce to say the same thing in many ways anyway.
#[test]
fn the_padding_is_under_the_mac_and_is_not_read() {
    let key = [5u8; 32];
    let nonce = [6u8; 32];
    for (prefix, len, total) in [
        (vec![0x00, 0x03], 3usize, 2 + 32usize),
        (long_prefix(65_537), 65_537, 6 + 81_920),
    ] {
        let mut under = padded(&prefix, len, total);
        *under.last_mut().expect("a byte") = 0xaa;
        let payload = payload_of(&key, &nonce, &under);
        let here = body::decrypt(&key, &payload).expect("it opens");
        let theirs =
            decrypt_to_bytes(&ConversationKey::new(key), &payload).expect("nostr opens it");
        assert_eq!(&here[..], &theirs[..]);
        assert_eq!(here.len(), len);
        // One bit of the padding changed after the mac was made does not.
        let mut changed = payload.clone();
        let at = changed.len() - 33;
        changed[at] ^= 1;
        assert!(body::decrypt(&key, &changed).is_err());
    }
}

#[test]
fn a_changed_bit_anywhere_in_a_body_does_not_open() {
    let mut stream = Stream::new("body bits");
    let key = stream.block();
    let payload = body::encrypt(&key, &stream.block(), b"a body").expect("a payload");
    assert!(body::decrypt(&key, &payload).is_ok());
    for at in 0..payload.len() {
        for bit in 0..8 {
            let mut changed = payload.clone();
            changed[at] ^= 1 << bit;
            assert!(
                body::decrypt(&key, &changed).is_err(),
                "byte {at} bit {bit}"
            );
        }
    }
    let mut other = key;
    other[0] ^= 1;
    assert!(body::decrypt(&other, &payload).is_err());
}

/// The same for a body with the extended length, on the bytes that frame
/// it and on a walk through the rest (every bit of 82 KB would be 650 000
/// macs of 82 KB each).
#[test]
fn a_changed_bit_in_a_long_body_does_not_open() {
    let mut stream = Stream::new("long body bits");
    let key = stream.block();
    let plaintext = stream.bytes(70_000);
    let payload = body::encrypt(&key, &stream.block(), &plaintext).expect("a payload");
    assert_eq!(
        &body::decrypt(&key, &payload).expect("it opens")[..],
        &plaintext[..]
    );
    let len = payload.len();
    // The version, the nonce, the six bytes of the length and what follows
    // them; the end of the padding and the mac; every 997th byte between.
    let places = (0..48)
        .chain(len - 40..len)
        .chain((48..len - 40).step_by(997));
    for at in places {
        for bit in 0..8 {
            let mut changed = payload.clone();
            changed[at] ^= 1 << bit;
            assert!(
                body::decrypt(&key, &changed).is_err(),
                "byte {at} bit {bit}"
            );
        }
    }
    // Cut or lengthened by a step, it is no payload of this key.
    assert!(body::decrypt(&key, &payload[..len - 16_384]).is_err());
    assert!(body::decrypt(&key, &[&payload[..], &[0u8; 16_384][..]].concat()).is_err());
}
