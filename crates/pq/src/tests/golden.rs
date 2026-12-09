// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The golden set of `golden/pq-v1.json`: one account with a fixed secret,
//! fixed one-time keys and fixed randomness, and the exact bytes of every
//! format of the crate. The file changes only with a format version;
//! another implementation is right when it gives the same bytes.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};

use super::{public_of, sha256_hex};
use crate::kem::{KemPublicKey, CT_LEN};
use crate::record::KeyRecord;
use crate::secret::{AccountSecret, Label};
use crate::{envelope, hybrid, wrap};

const GOLDEN: &str = include_str!("../../golden/pq-v1.json");

const ABOUT_LONG: &str = "wrap::seal by the same one-time key to the same receiver of a plaintext of 65536 bytes or more, whose length under the cipher is written the long way: 0x0000 and four bytes of length, big-endian (padded_head_hex), where a shorter one has two bytes. The plaintext is plaintext_unit repeated plaintext_repeat times, plaintext_len bytes in all, padded with zeros to padded_len. The content is base64(0x50 ‖ ct ‖ 0x02 ‖ nonce ‖ ciphertext ‖ mac), content_len characters: it is given by ct, the mac and its SHA-256, and whoever makes ss_m, ss_x and k from them makes the rest.";

const ABOUT: &str = "Golden vectors of veydan-pq, format version 1 (internal/messenger-wire.md §2a). Every value is made up for the test and guards nothing. account: the secret pqs and what HKDF-SHA256 (salt veydan-pq) derives from it; the ML-KEM-768 key is ML-KEM.KeyGen_internal(d, z) with d ‖ z = kem_seed. record: the content of the key record of that account. receiver: the nsec and the npub of the same account. wrap: wrap::seal of plaintext by the one-time key wrapper to the receiver, with m the randomness of ML-KEM.Encaps_internal and nonce the nonce of the NIP-44 v2 payload; ss_m, ss_x and k are the two shared secrets and the hybrid key. envelope: envelope::seal of payload to the receiver under context, with the one-time key onetime.";

const PQS: [u8; 32] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
];
const NSEC: [u8; 32] = [0x42; 32];
const GENERATION: u32 = 3;
const WRAPPER: [u8; 32] = [0x57; 32];
const WRAP_M: [u8; 32] = [0x6d; 32];
const WRAP_NONCE: [u8; 32] = [0x6e; 32];
const PLAINTEXT: &str = "{\"kind\":13,\"content\":\"the seal of a message — печать сообщения\"}";
const LONG_M: [u8; 32] = [0x4c; 32];
const LONG_NONCE: [u8; 32] = [0x4e; 32];
const LONG_UNIT: &str = "the seal of a long message — печать длинного сообщения; ";
const LONG_REPEAT: usize = 875;
const ONETIME: [u8; 32] = [0x45; 32];
const ENVELOPE_M: [u8; 32] = [0xa1; 32];
const ENVELOPE_NONCE: [u8; 32] = [0xa2; 32];
const CONTEXT: &[u8] = b"group 3f2a9c1e, key 7";
const PAYLOAD: [u8; 32] = [0x99; 32];

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Golden {
    about: String,
    account: Account,
    record: Record,
    receiver: Receiver,
    wrap: Wrap,
    envelope: Envelope,
    /// Added with the extended length of the body (the wraps of before it
    /// are byte for byte what they were: `wrap` above is untouched).
    wrap_long: WrapLong,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Account {
    pqs_hex: String,
    kem_seed_hex: String,
    vault_hex: String,
    presence_hex: String,
    relations_hex: String,
    kem_ek_sha256_hex: String,
    kem_dk_sha256_hex: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    gen: u32,
    content: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Receiver {
    nsec_hex: String,
    npub_hex: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Wrap {
    wrapper_sk_hex: String,
    wrapper_pk_hex: String,
    m_hex: String,
    nonce_hex: String,
    plaintext: String,
    ct_sha256_hex: String,
    ss_m_hex: String,
    ss_x_hex: String,
    k_hex: String,
    content: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct WrapLong {
    about: String,
    wrapper_sk_hex: String,
    wrapper_pk_hex: String,
    m_hex: String,
    nonce_hex: String,
    plaintext_unit: String,
    plaintext_repeat: usize,
    plaintext_len: usize,
    plaintext_sha256_hex: String,
    padded_head_hex: String,
    padded_len: usize,
    ct_hex: String,
    ss_m_hex: String,
    ss_x_hex: String,
    k_hex: String,
    mac_hex: String,
    content_len: usize,
    content_sha256_hex: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Envelope {
    onetime_sk_hex: String,
    onetime_pk_hex: String,
    m_hex: String,
    nonce_hex: String,
    context_hex: String,
    payload_hex: String,
    ct_sha256_hex: String,
    ss_m_hex: String,
    ss_x_hex: String,
    k_hex: String,
    envelope_hex: String,
}

fn key(bytes: &[u8; 32]) -> SecretKey {
    SecretKey::from_byte_array(bytes).expect("a secret key")
}

/// The seed of the ML-KEM key, derived as `AccountSecret::kem` derives it.
fn kem_seed(pqs: &[u8; 32]) -> [u8; 64] {
    let mut seed = [0u8; 64];
    hkdf::Hkdf::<sha2::Sha256>::new(Some(b"veydan-pq"), pqs)
        .expand(b"kem/1", &mut seed)
        .expect("64 bytes");
    seed
}

/// The hybrid key computed step by step, beside the functions that seal.
fn steps(
    label: &[u8],
    version: u8,
    sender: &SecretKey,
    m: &[u8; 32],
    context: &[u8],
) -> ([u8; CT_LEN], [u8; 32], [u8; 32], [u8; 32]) {
    let account = AccountSecret::from_bytes(PQS);
    let kem = account.kem();
    let receiver = public_of(&key(&NSEC));
    let (ct, ss_m) = kem.public_key().encapsulate(m);
    let ss_x = hybrid::ecdh_x(sender, &receiver);
    let k = hybrid::key(
        label,
        &ss_m,
        &ss_x,
        &hybrid::Transcript {
            version,
            ct: &ct,
            sender: &hybrid::xonly_of(sender),
            ek: kem.public_key().as_bytes(),
            receiver: &receiver.serialize(),
            context,
        },
    );
    (ct, *ss_m, *ss_x, *k)
}

fn computed() -> Golden {
    let account = AccountSecret::from_bytes(PQS);
    let kem = account.kem();
    let nsec = key(&NSEC);
    let npub = public_of(&nsec);

    let wrapper = key(&WRAPPER);
    let content = wrap::seal_with(
        &wrapper,
        &npub,
        kem.public_key(),
        PLAINTEXT,
        &WRAP_M,
        &WRAP_NONCE,
    )
    .expect("a wrap");
    let (wrap_ct, wrap_ss_m, wrap_ss_x, wrap_k) =
        steps(wrap::LABEL, wrap::VERSION, &wrapper, &WRAP_M, &[]);

    let onetime = key(&ONETIME);
    let sealed = envelope::seal_with(
        &npub,
        kem.public_key(),
        CONTEXT,
        &PAYLOAD,
        &onetime,
        &ENVELOPE_M,
        &ENVELOPE_NONCE,
    )
    .expect("an envelope");
    let (env_ct, env_ss_m, env_ss_x, env_k) = steps(
        envelope::LABEL,
        envelope::VERSION,
        &onetime,
        &ENVELOPE_M,
        CONTEXT,
    );

    let long_plaintext = LONG_UNIT.repeat(LONG_REPEAT);
    let long_content = wrap::seal_with(
        &wrapper,
        &npub,
        kem.public_key(),
        &long_plaintext,
        &LONG_M,
        &LONG_NONCE,
    )
    .expect("a long wrap");
    let (long_ct, long_ss_m, long_ss_x, long_k) =
        steps(wrap::LABEL, wrap::VERSION, &wrapper, &LONG_M, &[]);
    let long_raw = B64.decode(&long_content).expect("base64");

    Golden {
        about: ABOUT.to_owned(),
        account: Account {
            pqs_hex: hex::encode(&account.to_bytes()[..]),
            kem_seed_hex: hex::encode(kem_seed(&PQS)),
            vault_hex: hex::encode(&account.derive(Label::Vault)[..]),
            presence_hex: hex::encode(&account.derive(Label::Presence)[..]),
            relations_hex: hex::encode(&account.derive(Label::Relations)[..]),
            kem_ek_sha256_hex: sha256_hex(kem.public_key().as_bytes()),
            kem_dk_sha256_hex: sha256_hex(kem.expanded()),
        },
        record: Record {
            gen: GENERATION,
            content: KeyRecord {
                kem: kem.public_key().clone(),
                generation: GENERATION,
            }
            .to_content(),
        },
        receiver: Receiver {
            nsec_hex: hex::encode(NSEC),
            npub_hex: hex::encode(npub.serialize()),
        },
        wrap: Wrap {
            wrapper_sk_hex: hex::encode(WRAPPER),
            wrapper_pk_hex: hex::encode(hybrid::xonly_of(&wrapper)),
            m_hex: hex::encode(WRAP_M),
            nonce_hex: hex::encode(WRAP_NONCE),
            plaintext: PLAINTEXT.to_owned(),
            ct_sha256_hex: sha256_hex(&wrap_ct),
            ss_m_hex: hex::encode(wrap_ss_m),
            ss_x_hex: hex::encode(wrap_ss_x),
            k_hex: hex::encode(wrap_k),
            content,
        },
        envelope: Envelope {
            onetime_sk_hex: hex::encode(ONETIME),
            onetime_pk_hex: hex::encode(hybrid::xonly_of(&onetime)),
            m_hex: hex::encode(ENVELOPE_M),
            nonce_hex: hex::encode(ENVELOPE_NONCE),
            context_hex: hex::encode(CONTEXT),
            payload_hex: hex::encode(PAYLOAD),
            ct_sha256_hex: sha256_hex(&env_ct),
            ss_m_hex: hex::encode(env_ss_m),
            ss_x_hex: hex::encode(env_ss_x),
            k_hex: hex::encode(env_k),
            envelope_hex: hex::encode(sealed),
        },
        wrap_long: WrapLong {
            about: ABOUT_LONG.to_owned(),
            wrapper_sk_hex: hex::encode(WRAPPER),
            wrapper_pk_hex: hex::encode(hybrid::xonly_of(&wrapper)),
            m_hex: hex::encode(LONG_M),
            nonce_hex: hex::encode(LONG_NONCE),
            plaintext_unit: LONG_UNIT.to_owned(),
            plaintext_repeat: LONG_REPEAT,
            plaintext_len: long_plaintext.len(),
            plaintext_sha256_hex: sha256_hex(long_plaintext.as_bytes()),
            padded_head_hex: hex::encode(
                [&[0u8, 0][..], &(long_plaintext.len() as u32).to_be_bytes()].concat(),
            ),
            padded_len: crate::body::padded_len(long_plaintext.len()),
            ct_hex: hex::encode(long_ct),
            ss_m_hex: hex::encode(long_ss_m),
            ss_x_hex: hex::encode(long_ss_x),
            k_hex: hex::encode(long_k),
            mac_hex: hex::encode(&long_raw[long_raw.len() - 32..]),
            content_len: long_content.len(),
            content_sha256_hex: sha256_hex(long_content.as_bytes()),
        },
    }
}

/// The long wrap again, as [`computed`] makes it: the file gives it by
/// its hash.
fn long_wrap() -> (String, String) {
    let account = AccountSecret::from_bytes(PQS);
    let plaintext = LONG_UNIT.repeat(LONG_REPEAT);
    let content = wrap::seal_with(
        &key(&WRAPPER),
        &public_of(&key(&NSEC)),
        account.kem().public_key(),
        &plaintext,
        &LONG_M,
        &LONG_NONCE,
    )
    .expect("a long wrap");
    (plaintext, content)
}

fn golden() -> Golden {
    serde_json::from_str(GOLDEN).expect("the golden file")
}

#[test]
fn the_crate_gives_the_bytes_of_the_golden_file() {
    let computed = computed();
    let text = serde_json::to_string_pretty(&computed).expect("JSON") + "\n";
    assert!(
        text == GOLDEN,
        "golden/pq-v1.json is not what the crate gives; a format changed (then it is a new version and a new file), or the file was edited. The crate gives:\n{text}"
    );
    assert_eq!(computed, golden());
}

#[test]
fn the_golden_wrap_opens_and_is_built_as_the_wire_says() {
    let g = golden();
    let account = AccountSecret::from_bytes(PQS);
    let kem = account.kem();
    let opened = wrap::open(
        &key(&NSEC),
        &kem,
        &public_of(&key(&WRAPPER)),
        &g.wrap.content,
    )
    .expect("it opens");
    assert_eq!(opened, g.wrap.plaintext);
    assert!(wrap::is_hybrid(&g.wrap.content));

    // base64( 0x50 ‖ ct ‖ 0x02 ‖ nonce ‖ ciphertext ‖ mac )
    let raw = B64.decode(&g.wrap.content).expect("base64");
    assert_eq!(raw[0], 0x50);
    assert_eq!(sha256_hex(&raw[1..1 + CT_LEN]), g.wrap.ct_sha256_hex);
    assert_eq!(raw[1 + CT_LEN], 0x02);
    assert_eq!(
        hex::encode(&raw[2 + CT_LEN..2 + CT_LEN + 32]),
        g.wrap.nonce_hex
    );
    // The payload is NIP-44 v2 under k: the nostr crate opens it with that key.
    let k: [u8; 32] = super::unhex_n(&g.wrap.k_hex);
    let by_nostr = nostr::nips::nip44::v2::decrypt_to_bytes(
        &nostr::nips::nip44::v2::ConversationKey::new(k),
        &raw[1 + CT_LEN..],
    )
    .expect("nostr opens the payload");
    assert_eq!(by_nostr, g.wrap.plaintext.as_bytes());
}

/// The wrap of a plaintext over 65535 bytes: the length the long way,
/// the same construction around it.
#[test]
fn the_golden_long_wrap_opens_and_is_built_as_the_wire_says() {
    let g = golden().wrap_long;
    let (plaintext, content) = long_wrap();
    assert!(plaintext.len() > 65_535 && plaintext.len() < wrap::MAX_PLAINTEXT);
    assert_eq!(g.plaintext_len, plaintext.len());
    assert_eq!(g.plaintext_unit.repeat(g.plaintext_repeat), plaintext);
    assert_eq!(sha256_hex(plaintext.as_bytes()), g.plaintext_sha256_hex);
    assert_eq!(content.len(), g.content_len);
    assert_eq!(sha256_hex(content.as_bytes()), g.content_sha256_hex);
    assert!(wrap::is_hybrid(&content));
    let kem = AccountSecret::from_bytes(PQS).kem();
    let opened =
        wrap::open(&key(&NSEC), &kem, &public_of(&key(&WRAPPER)), &content).expect("it opens");
    assert_eq!(opened, plaintext);

    // base64( 0x50 ‖ ct ‖ 0x02 ‖ nonce ‖ ciphertext ‖ mac ), the ciphertext
    // of 0x0000 ‖ u32 length ‖ plaintext ‖ zeros.
    let raw = B64.decode(&content).expect("base64");
    assert_eq!(raw.len(), 1 + CT_LEN + 1 + 32 + 6 + g.padded_len + 32);
    assert_eq!(raw[0], 0x50);
    assert_eq!(hex::encode(&raw[1..1 + CT_LEN]), g.ct_hex);
    assert_eq!(raw[1 + CT_LEN], 0x02);
    assert_eq!(hex::encode(&raw[2 + CT_LEN..2 + CT_LEN + 32]), g.nonce_hex);
    assert_eq!(hex::encode(&raw[raw.len() - 32..]), g.mac_hex);
    assert_eq!(g.padded_len, 81_920);
    assert_eq!(g.padded_head_hex, format!("0000{:08x}", plaintext.len()));
    // The payload is NIP-44 v2 with the extended length under k: the
    // nostr crate opens it with that key, and makes the same bytes.
    let k: [u8; 32] = super::unhex_n(&g.k_hex);
    let conversation = nostr::nips::nip44::v2::ConversationKey::new(k);
    let by_nostr = nostr::nips::nip44::v2::decrypt_to_bytes(&conversation, &raw[1 + CT_LEN..])
        .expect("nostr opens the payload");
    assert_eq!(by_nostr, plaintext.as_bytes());
    let made = nostr::nips::nip44::v2::encrypt_to_bytes_with_nonce(
        &conversation,
        plaintext.as_bytes(),
        LONG_NONCE,
    )
    .expect("nostr makes the payload");
    assert_eq!(made, &raw[1 + CT_LEN..]);
}

#[test]
fn the_golden_envelope_opens_and_is_built_as_the_wire_says() {
    let g = golden();
    let account = AccountSecret::from_bytes(PQS);
    let kem = account.kem();
    let sealed = super::unhex(&g.envelope.envelope_hex);
    let opened = envelope::open(&key(&NSEC), &kem, CONTEXT, &sealed).expect("it opens");
    assert_eq!(hex::encode(&opened[..]), g.envelope.payload_hex);

    // 0x51 ‖ ct ‖ E ‖ 0x02 ‖ nonce ‖ ciphertext (34) ‖ mac
    assert_eq!(sealed.len(), 1220);
    assert_eq!(sealed[0], 0x51);
    assert_eq!(sha256_hex(&sealed[1..1 + CT_LEN]), g.envelope.ct_sha256_hex);
    assert_eq!(
        hex::encode(&sealed[1 + CT_LEN..33 + CT_LEN]),
        g.envelope.onetime_pk_hex
    );
    assert_eq!(sealed[33 + CT_LEN], 0x02);
    assert_eq!(
        hex::encode(&sealed[34 + CT_LEN..66 + CT_LEN]),
        g.envelope.nonce_hex
    );
}

#[test]
fn the_golden_record_reads_back_to_the_key_of_the_account() {
    let g = golden();
    let record = KeyRecord::parse(&g.record.content).expect("a record");
    assert_eq!(record.generation, g.record.gen);
    assert_eq!(
        sha256_hex(record.kem.as_bytes()),
        g.account.kem_ek_sha256_hex
    );
    assert_eq!(
        &record.kem,
        AccountSecret::from_bytes(PQS).kem().public_key()
    );
    assert_eq!(record.to_content(), g.record.content);
    // The key of the record is the base64 of the 1184 bytes.
    let json: serde_json::Value = serde_json::from_str(&g.record.content).expect("JSON");
    let key = KemPublicKey::from_base64(json["kem"]["key"].as_str().expect("text")).expect("a key");
    assert_eq!(key, record.kem);
    assert!(json["sig"].is_null());
}

/// The first half of the seed is `d`, the second `z`: the key of the
/// account is the key FIPS 203 makes from them.
#[test]
fn the_key_of_the_account_is_the_key_of_its_seed() {
    let g = golden();
    let seed: [u8; 64] = super::unhex_n(&g.account.kem_seed_hex);
    let key = crate::kem::KemSecret::from_seed(&seed);
    assert_eq!(
        sha256_hex(key.public_key().as_bytes()),
        g.account.kem_ek_sha256_hex
    );
    assert_eq!(sha256_hex(key.expanded()), g.account.kem_dk_sha256_hex);
    // AWS-LC opens with the expanded key what is encapsulated to the public one.
    let theirs = aws_lc_rs::kem::DecapsulationKey::new(&aws_lc_rs::kem::ML_KEM_768, key.expanded())
        .expect("a key");
    let (ct, ss) = key.public_key().encapsulate(&[9u8; 32]);
    let opened = theirs
        .decapsulate(aws_lc_rs::kem::Ciphertext::from(&ct[..]))
        .expect("decapsulation");
    assert_eq!(opened.as_ref(), &ss[..]);
}
