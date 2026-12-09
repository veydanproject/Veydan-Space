// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Version 2 of the escrow and of the device link: the golden set of
//! `golden/recovery-v2.json` (fixed inputs, exact bytes, and the bytes a
//! reader must refuse, each with the error it gets), what a reader of
//! version 1 does with version 2 and the other way round, the sizes, and
//! malformed input, which may fail but never panic.
//!
//! Inside the crate and not beside `tests/recovery.rs`: the vectors need
//! the nonce and the salt given, and the functions that take them
//! (`seal_v2_at`) are not of the crate's interface.

use serde_json::{json, Value};

use crate::cbor::Encoder;
use crate::devicelink::{
    self, AccountLink, ConfirmLink, DeviceLinkError, LinkCode, LinkPayload, LinkV2, KIND_ACCOUNT,
    KIND_CONFIRM, LINK_AAD, LINK_AAD_2, LINK_VERSION, LINK_VERSION_2,
};
use crate::escrow::{
    self, Escrow, EscrowError, EscrowV2, Header, LockKey, RecoveryParams, Storage, SyncKeys,
    ESCROW_AAD, ESCROW_AAD_2, ESCROW_MAX_BYTES, ESCROW_VERSION, ESCROW_VERSION_2,
};
use crate::kdf::{self, KdfParams};
use crate::pq::PqSecret;
use crate::rk::{self, RecoveryKey};

const GOLDEN: &str = include_str!("../golden/recovery-v2.json");
const GOLDEN_V1: &str = include_str!("../golden/recovery-v1.json");

// The inputs of version 1's golden set, and what version 2 adds to them.
const RK: [u8; 16] = [
    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
];
const NSEC: [u8; 32] = [0x42; 32];
const GENERATION: u32 = 3;
const K: u8 = 3;
const N: u8 = 5;
const CREATED_AT: u64 = 1_791_000_000;
const T_PUB: [u8; 32] = [0xab; 32];
const LINK_CODE: &str = "abandon ability able about above absent absorb abstract";
const SYNC_VAULT: &str = "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c";
const LOCK_VAULT: &str = "b1c2d3e4-f5a6-4b7c-8d9e-0f1a2b3c4d5e";
const PQ_GENERATION: u32 = 2;
const SALT: [u8; 16] = [0x11; 16];
const NONCE_LINK_ACCOUNT: [u8; 24] = [0x44; 24];
const NONCE_LINK_BARE: [u8; 24] = [0x45; 24];
const NONCE_LINK_CONFIRM: [u8; 24] = [0x46; 24];
const NONCE_ESCROW_PQ: [u8; 24] = [0x55; 24];
const NONCE_ESCROW_OWN: [u8; 24] = [0x56; 24];
const NONCE_ESCROW_NO_PQ: [u8; 24] = [0x57; 24];
const NONCE_ESCROW_NO_PQ_BY_ACCOUNT: [u8; 24] = [0x58; 24];
const NONCE_NEGATIVE: [u8; 24] = [0x66; 24];
/// The parameters of the negative vectors: the form is under test, not
/// the cost. The link does not write its parameters into the blob, so the
/// file names them.
const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};

/// 0x50, 0x51, … 0x6f.
fn pqs() -> [u8; 32] {
    std::array::from_fn(|i| 0x50 + i as u8)
}

fn pq() -> PqSecret {
    PqSecret::new(PQ_GENERATION, pqs()).unwrap()
}

fn rk() -> RecoveryKey {
    RecoveryKey::from_bytes(RK).unwrap()
}

fn npub() -> [u8; 32] {
    rk::npub_of(&NSEC).unwrap()
}

fn code() -> LinkCode {
    LinkCode::parse(LINK_CODE).unwrap()
}

fn s3() -> Storage {
    Storage::S3 {
        endpoint: "https://s3.example.com".into(),
        region: "eu-central-1".into(),
        bucket: "notes".into(),
        prefix: "veydan".into(),
        access_key: "AKIAEXAMPLE".into(),
        secret_key: "s3-secret-of-the-user".into(),
        path_style: true,
    }
}

fn base(sync: SyncKeys, lock: bool) -> Escrow {
    Escrow {
        npub: npub(),
        created_at: CREATED_AT,
        generation: GENERATION,
        nsec: NSEC,
        sync,
        lock: lock.then(|| LockKey {
            vault_id: LOCK_VAULT.to_owned(),
            vault_key: [0x99; 32],
        }),
        recovery: RecoveryParams {
            k: K,
            n: N,
            generation: GENERATION,
        },
    }
}

/// Version 1's golden escrow and the secret.
fn escrow_pq() -> EscrowV2 {
    EscrowV2 {
        base: base(SyncKeys::cloud(SYNC_VAULT, [0x77; 32]), true),
        pq: Some(pq()),
        pq_why: None,
    }
}

/// A storage of the user's own with its access, the lock and the secret.
fn escrow_own() -> EscrowV2 {
    EscrowV2 {
        base: base(
            SyncKeys {
                vault_id: SYNC_VAULT.to_owned(),
                vmk: [0x77; 32],
                storage: s3(),
            },
            true,
        ),
        pq: Some(pq()),
        pq_why: None,
    }
}

/// An account without the secret and without a lock.
fn escrow_no_pq() -> EscrowV2 {
    EscrowV2 {
        base: base(SyncKeys::cloud(SYNC_VAULT, [0x77; 32]), false),
        pq: None,
        pq_why: None,
    }
}

/// The same, its writer saying why the secret is kept out.
fn escrow_no_pq_by_account() -> EscrowV2 {
    saying(escrow_no_pq(), Some("account"))
}

/// `record` with `word` beside its `pq`.
fn saying(mut record: EscrowV2, word: Option<&str>) -> EscrowV2 {
    record.pq_why = word.map(str::to_owned);
    record
}

/// Version 1's golden payload and the secret.
fn link_account() -> AccountLink {
    AccountLink {
        npub: npub(),
        nsec: NSEC,
        created_at: CREATED_AT,
        sync: Some(SyncKeys::cloud(SYNC_VAULT, [0x77; 32])),
        pq: Some(pq()),
    }
}

/// An account bound to no vault and without the secret.
fn link_bare() -> AccountLink {
    AccountLink {
        npub: npub(),
        nsec: NSEC,
        created_at: CREATED_AT,
        sync: None,
        pq: None,
    }
}

/// An account as `link_account` with one field set otherwise.
fn account_but(change: impl FnOnce(&mut AccountLink)) -> AccountLink {
    let mut link = link_account();
    change(&mut link);
    link
}

fn link_confirm() -> ConfirmLink {
    ConfirmLink {
        npub: npub(),
        created_at: CREATED_AT,
        pq: pq(),
    }
}

fn golden() -> Value {
    serde_json::from_str(GOLDEN).unwrap()
}

fn unhex(v: &Value) -> Vec<u8> {
    hex::decode(v.as_str().unwrap()).unwrap()
}

fn cbor(f: impl FnOnce(&mut Encoder)) -> Vec<u8> {
    let mut e = Encoder::new();
    f(&mut e);
    e.finish()
}

/// A link blob made of parts that do not have to agree: the version byte,
/// the label of the AAD and the plaintext.
fn link_blob(version: u8, label: &[u8], plaintext: &[u8], nonce: [u8; 24]) -> Vec<u8> {
    let mut key = [0u8; 32];
    kdf::argon2id(
        LINK_CODE.as_bytes(),
        &devicelink::link_salt(&T_PUB),
        &FAST,
        &mut key,
    )
    .unwrap();
    let mut aad = label.to_vec();
    aad.extend_from_slice(&T_PUB);
    let mut out = vec![version];
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&kdf::seal(&key, &nonce, &aad, plaintext).unwrap());
    out
}

/// The same for an escrow: the version of the header, the label and the
/// plaintext.
fn escrow_sealed(version: u8, label: &[u8], plaintext: &[u8], nonce: [u8; 24]) -> Vec<u8> {
    let key_in = rk().escrow_enc();
    let mut key = [0u8; 32];
    kdf::argon2id(key_in.as_slice(), &SALT, &FAST, &mut key).unwrap();
    let mut aad = label.to_vec();
    aad.extend_from_slice(&rk().escrow_auth().unwrap().public_x_only());
    let header = Header {
        version,
        kdf: FAST,
        salt: SALT,
        nonce,
    };
    let mut out = header.to_bytes().to_vec();
    out.extend_from_slice(&kdf::seal(&key, &nonce, &aad, plaintext).unwrap());
    out
}

// ── The bytes, written out ──────────────────────────────────────────────

#[test]
fn link_v2_payload_bytes() {
    // account, bound to no vault, no secret: seven pairs, both null.
    let bare = LinkV2::Account(link_bare()).to_cbor();
    let mut want = vec![0xa7];
    want.extend_from_slice(&[0x61, b'v', 0x02]);
    want.extend_from_slice(&[0x64, b'k', b'i', b'n', b'd', 0x67]);
    want.extend_from_slice(b"account");
    want.extend_from_slice(&[0x64, b'n', b'p', b'u', b'b', 0x58, 0x20]);
    want.extend_from_slice(&npub());
    want.extend_from_slice(&[0x64, b'n', b's', b'e', b'c', 0x58, 0x20]);
    want.extend_from_slice(&NSEC);
    want.push(0x6a);
    want.extend_from_slice(b"created_at");
    want.extend_from_slice(&[0x1a, 0x6a, 0xc0, 0x7d, 0xc0]);
    want.extend_from_slice(&[0x64, b's', b'y', b'n', b'c', 0xf6]);
    want.extend_from_slice(&[0x62, b'p', b'q', 0xf6]);
    assert_eq!(bare.as_slice(), want.as_slice());
    assert_eq!(bare.len(), 121);

    // confirm: five pairs, no nsec and no sync, the secret a map.
    let confirm = LinkV2::Confirm(link_confirm()).to_cbor();
    let mut want = vec![0xa5];
    want.extend_from_slice(&[0x61, b'v', 0x02]);
    want.extend_from_slice(&[0x64, b'k', b'i', b'n', b'd', 0x67]);
    want.extend_from_slice(b"confirm");
    want.extend_from_slice(&[0x64, b'n', b'p', b'u', b'b', 0x58, 0x20]);
    want.extend_from_slice(&npub());
    want.push(0x6a);
    want.extend_from_slice(b"created_at");
    want.extend_from_slice(&[0x1a, 0x6a, 0xc0, 0x7d, 0xc0]);
    want.extend_from_slice(&[0x62, b'p', b'q', 0xa2]);
    want.extend_from_slice(&[0x63, b'g', b'e', b'n', 0x02]);
    want.extend_from_slice(&[0x63, b'p', b'q', b's', 0x58, 0x20]);
    want.extend_from_slice(&pqs());
    assert_eq!(confirm.as_slice(), want.as_slice());
    assert_eq!(confirm.len(), 119);
    // Nothing of the nsec is in it.
    assert!(!confirm.windows(4).any(|w| w == b"nsec"));
    assert!(!confirm.windows(32).any(|w| w == NSEC));

    // account with a vault and the secret: version 1's payload, `kind`
    // after `v`, `pq` at the end.
    let v1 = link_account().to_v1().to_cbor();
    let full = LinkV2::Account(link_account()).to_cbor();
    assert_eq!(full[0], 0xa7);
    assert_eq!(v1[0], 0xa5);
    assert_eq!(&full[1..4], &[0x61, b'v', 0x02]);
    assert_eq!(&v1[1..4], &[0x61, b'v', 0x01]);
    assert_eq!(&full[4..17], b"\x64kind\x67account");
    // What follows `kind` is what follows `v` in version 1, byte for byte.
    assert_eq!(&full[17..17 + v1.len() - 4], &v1[4..]);
    let mut tail = vec![
        0x62, b'p', b'q', 0xa2, 0x63, b'g', b'e', b'n', 0x02, 0x63, b'p', b'q', b's', 0x58, 0x20,
    ];
    tail.extend_from_slice(&pqs());
    assert_eq!(&full[17 + v1.len() - 4..], tail.as_slice());
}

#[test]
fn escrow_v2_plaintext_bytes() {
    // Version 1's plaintext with `v` = 2 and one pair more at the end.
    for (record, tail_len) in [(escrow_pq(), 47), (escrow_own(), 47), (escrow_no_pq(), 4)] {
        let v1 = record.base.to_cbor();
        let v2 = record.to_cbor();
        assert_eq!(v1[..4], [0xa8, 0x61, b'v', 0x01]);
        assert_eq!(v2[..4], [0xa9, 0x61, b'v', 0x02]);
        assert_eq!(v2[4..v1.len()], v1[4..]);
        assert_eq!(v2.len(), v1.len() + tail_len);
    }
    let v2 = escrow_no_pq().to_cbor();
    assert_eq!(v2[v2.len() - 4..], [0x62, b'p', b'q', 0xf6]);
    // The word beside a secret kept out: ten pairs, the nine as they are
    // and `pq_why` after them. Beside a secret, and when it is no word a
    // reader takes, it is not written.
    let said = escrow_no_pq_by_account().to_cbor();
    assert_eq!(said[..4], [0xaa, 0x61, b'v', 0x02]);
    assert_eq!(said[4..v2.len()], v2[4..]);
    assert_eq!(&said[v2.len()..], b"\x66pq_why\x67account".as_slice());
    assert_eq!(EscrowV2::from_cbor(&said).unwrap(), escrow_no_pq_by_account());
    assert_eq!(EscrowV2::from_cbor(&v2).unwrap().pq_why, None);
    for unsaid in [
        saying(escrow_pq(), Some("account")),
        saying(escrow_no_pq(), Some("")),
        saying(escrow_no_pq(), Some("Account")),
        saying(escrow_no_pq(), Some(&"a".repeat(escrow::PQ_WHY_MAX + 1))),
    ] {
        let plain = saying(unsaid.clone(), None);
        assert_eq!(unsaid.to_cbor(), plain.to_cbor(), "{unsaid:?}");
    }
    let longest = saying(escrow_no_pq(), Some(&"a_".repeat(escrow::PQ_WHY_MAX / 2)));
    assert_eq!(EscrowV2::from_cbor(&longest.to_cbor()).unwrap(), longest);
    let v2 = escrow_pq().to_cbor();
    let mut tail = vec![
        0x62, b'p', b'q', 0xa2, 0x63, b'g', b'e', b'n', 0x02, 0x63, b'p', b'q', b's', 0x58, 0x20,
    ];
    tail.extend_from_slice(&pqs());
    assert_eq!(&v2[v2.len() - 47..], tail.as_slice());
    // Version 1 itself is written as it always was.
    assert_eq!(
        hex::encode(escrow_pq().base.to_cbor().as_slice()),
        serde_json::from_str::<Value>(GOLDEN_V1).unwrap()["escrow"]["plaintext_cbor_hex"]
    );
}

#[test]
fn cbor_roundtrip_and_debug() {
    for link in [
        LinkV2::Account(link_account()),
        LinkV2::Account(link_bare()),
        LinkV2::Account(account_but(|a| {
            a.sync = Some(SyncKeys {
                vault_id: SYNC_VAULT.to_owned(),
                vmk: [0x77; 32],
                storage: s3(),
            })
        })),
        LinkV2::Confirm(link_confirm()),
    ] {
        let bytes = link.to_cbor();
        assert_eq!(LinkV2::from_cbor(&bytes).unwrap(), link);
        let printed = format!("{link:?}");
        assert!(!printed.contains("4242"), "{printed}");
        assert!(!printed.contains("5051"), "{printed}");
        assert!(!printed.contains("secret-of-the-user"), "{printed}");
        assert!(
            printed.contains("generation: 2") || link == LinkV2::Account(link_bare()),
            "{printed}"
        );
    }
    assert_eq!(LinkV2::Account(link_bare()).kind(), KIND_ACCOUNT);
    assert_eq!(LinkV2::Confirm(link_confirm()).kind(), KIND_CONFIRM);
    for record in [escrow_pq(), escrow_own(), escrow_no_pq()] {
        let bytes = record.to_cbor();
        assert_eq!(EscrowV2::from_cbor(&bytes).unwrap(), record);
        let printed = format!("{record:?}");
        assert!(!printed.contains("4242"), "{printed}");
        assert!(!printed.contains("5051"), "{printed}");
        assert!(!printed.contains("secret-of-the-user"), "{printed}");
    }
    assert!(format!("{:?}", escrow_no_pq()).contains("pq: None"));
    assert!(format!("{:?}", escrow_pq()).contains("pq: Some(PqSecret { generation: 2, .. })"));
}

// ── The golden set ──────────────────────────────────────────────────────

#[test]
fn golden_inputs() {
    let g = golden();
    assert_eq!(g["version"], 2);
    let i = &g["inputs"];
    assert_eq!(unhex(&i["rk_hex"]), RK);
    assert_eq!(unhex(&i["nsec_hex"]), NSEC);
    assert_eq!(unhex(&i["npub_hex"]), npub());
    assert_eq!(
        unhex(&i["auth_pubkey_hex"]),
        rk().escrow_auth().unwrap().public_x_only()
    );
    assert_eq!(unhex(&i["escrow_enc_hex"]), rk().escrow_enc().as_slice());
    assert_eq!(unhex(&i["t_pub_hex"]), T_PUB);
    assert_eq!(i["link_code"], LINK_CODE);
    assert_eq!(unhex(&i["pqs_hex"]), pqs());
    assert_eq!(i["pq_generation"], PQ_GENERATION);
    assert_eq!(i["created_at"], CREATED_AT);
    // The same account as version 1's golden set.
    let v1: Value = serde_json::from_str(GOLDEN_V1).unwrap();
    for same in ["rk_hex", "nsec_hex", "npub_hex"] {
        assert_eq!(i[same], v1[same], "{same}");
    }
    assert_eq!(i["auth_pubkey_hex"], v1["auth_pub_hex"]);
    assert_eq!(i["t_pub_hex"], v1["device_link"]["t_pub_hex"]);
    assert_eq!(i["link_code"], v1["device_link"]["code"]);
}

/// The bytes that stand for a one-time ML-KEM-768 public key in the
/// golden proof of a code event: its length, a pattern anybody writes.
fn offer_kem() -> Vec<u8> {
    (0..1184usize).map(|i| ((7 * i + 3) % 251) as u8).collect()
}

/// The proof of a code event (`link_offer`): the bytes of the file, by
/// the function both devices call with the production parameters.
#[test]
fn golden_link_offer() {
    let g = golden();
    let v = &g["link_offer"];
    assert_eq!(v["info"], std::str::from_utf8(devicelink::OFFER_MAC_INFO).unwrap());
    assert_eq!(unhex(&v["kem_key_hex"]), offer_kem());
    for purpose in [devicelink::KIND_ACCOUNT, devicelink::KIND_CONFIRM] {
        let mac = devicelink::offer_mac(&code(), &T_PUB, &offer_kem(), purpose).unwrap();
        assert_eq!(hex::encode(mac), v[purpose], "{purpose}");
        assert!(devicelink::offer_mac_matches(&mac, &unhex(&v[purpose])), "{purpose}");
    }
    assert_ne!(v["account"], v["confirm"]);
}

#[test]
fn golden_device_link_v2() {
    let g = golden();
    for (name, link, nonce) in [
        (
            "account",
            LinkV2::Account(link_account()),
            NONCE_LINK_ACCOUNT,
        ),
        (
            "account_bare",
            LinkV2::Account(link_bare()),
            NONCE_LINK_BARE,
        ),
        (
            "confirm",
            LinkV2::Confirm(link_confirm()),
            NONCE_LINK_CONFIRM,
        ),
    ] {
        let v = &g["device_link"][name];
        assert_eq!(unhex(&v["nonce_hex"]), nonce, "{name}");
        assert_eq!(
            hex::encode(link.to_cbor().as_slice()),
            v["payload_cbor_hex"],
            "{name}"
        );
        let blob = unhex(&v["blob_hex"]);
        assert_eq!(blob[0], 2, "{name}");
        assert_eq!(blob.len(), 1 + 24 + link.to_cbor().len() + 16, "{name}");
        assert_eq!(blob.len(), v["blob_len"], "{name}");
        // The reader of both versions, production parameters.
        assert_eq!(
            devicelink::open_any(&code(), &T_PUB, &blob).unwrap(),
            devicelink::Opened::V2(link.clone()),
            "{name}"
        );
        // The writer gives these bytes.
        assert_eq!(
            devicelink::seal_v2_at(&code(), &T_PUB, &link, &KdfParams::production(), nonce)
                .unwrap(),
            blob,
            "{name}"
        );
        // The reader of version 1, which is what an app from before
        // version 2 has: the version, and nothing else.
        assert_eq!(
            devicelink::open(&code(), &T_PUB, &blob),
            Err(DeviceLinkError::Version(2)),
            "{name}"
        );
    }
}

#[test]
fn golden_escrow_v2() {
    let g = golden();
    assert_eq!(unhex(&g["escrow"]["salt_hex"]), SALT);
    for (name, record, nonce) in [
        ("with_pq", escrow_pq(), NONCE_ESCROW_PQ),
        ("own_storage", escrow_own(), NONCE_ESCROW_OWN),
        ("without_pq", escrow_no_pq(), NONCE_ESCROW_NO_PQ),
        ("without_pq_by_account", escrow_no_pq_by_account(), NONCE_ESCROW_NO_PQ_BY_ACCOUNT),
    ] {
        let v = &g["escrow"][name];
        assert_eq!(unhex(&v["nonce_hex"]), nonce, "{name}");
        assert_eq!(
            hex::encode(record.to_cbor().as_slice()),
            v["plaintext_cbor_hex"],
            "{name}"
        );
        let sealed = unhex(&v["sealed_hex"]);
        assert_eq!(sealed.len(), v["sealed_len"], "{name}");
        let (header, body) = Header::parse_any(&sealed).unwrap();
        assert_eq!(header.version, 2, "{name}");
        assert_eq!(header.kdf, KdfParams::production(), "{name}");
        assert_eq!(body.len(), record.to_cbor().len() + 16, "{name}");
        let opened = escrow::open_any(&rk(), &sealed).unwrap();
        assert_eq!(opened, escrow::Opened::V2(record.clone()), "{name}");
        assert_eq!(opened.version(), 2);
        assert_eq!(opened.base(), &record.base);
        assert_eq!(opened.pq(), record.pq.as_ref());
        assert_eq!(opened.pq_why(), record.pq_why.as_deref());
        assert_eq!(
            escrow::seal_v2_at(&rk(), &record, &KdfParams::production(), SALT, nonce).unwrap(),
            sealed,
            "{name}"
        );
        // The reader of version 1.
        assert_eq!(
            escrow::open(&rk(), &sealed),
            Err(EscrowError::Version(2)),
            "{name}"
        );
        assert_eq!(
            Header::parse(&sealed),
            Err(EscrowError::Version(2)),
            "{name}"
        );
    }
}

/// Every vector a reader must refuse, with the error it gets — and, for a
/// sealed one, the error of the reader of version 1 beside it.
#[test]
fn golden_negative_vectors() {
    let g = golden();
    let list = g["negative"].as_array().unwrap();
    // The file holds what the code below makes, no more and no fewer.
    let made = negative_vectors();
    assert_eq!(list.len(), made.len());
    for (v, m) in list.iter().zip(&made) {
        assert_eq!(v["name"], m.name);
        assert_eq!(v["hex"], hex::encode(&m.bytes), "{}", m.name);
    }
    for v in list {
        let name = v["name"].as_str().unwrap();
        let bytes = unhex(&v["hex"]);
        let want = v["error"].as_str().unwrap();
        let got = match v["target"].as_str().unwrap() {
            "link_payload" => format!("{:?}", LinkV2::from_cbor(&bytes).unwrap_err()),
            "link_blob" => {
                let v1 = devicelink::open_with(&code(), &T_PUB, &bytes, &FAST).unwrap_err();
                assert_eq!(
                    format!("{v1:?}"),
                    v["v1_reader_error"].as_str().unwrap(),
                    "{name}"
                );
                format!(
                    "{:?}",
                    devicelink::open_any_with(&code(), &T_PUB, &bytes, &FAST).unwrap_err()
                )
            }
            "escrow_plaintext" => format!("{:?}", EscrowV2::from_cbor(&bytes).unwrap_err()),
            "escrow_sealed" => {
                let v1 = escrow::open(&rk(), &bytes).unwrap_err();
                assert_eq!(
                    format!("{v1:?}"),
                    v["v1_reader_error"].as_str().unwrap(),
                    "{name}"
                );
                format!("{:?}", escrow::open_any(&rk(), &bytes).unwrap_err())
            }
            other => panic!("{name}: target {other}"),
        };
        assert_eq!(got, want, "{name}");
    }
    // What the task of the format names is in the set.
    let names: Vec<&str> = list.iter().map(|v| v["name"].as_str().unwrap()).collect();
    for needed in [
        "link_payload_version_3",
        "link_account_six_pairs",
        "link_account_pq_before_sync",
        "link_pqs_31_bytes",
        "link_pqs_33_bytes",
        "link_gen_0",
        "link_payload_trailing_byte",
        "link_blob_v2_payload_under_v1_label",
        "link_blob_v1_payload_under_v2_label",
        "escrow_plaintext_version_3",
        "escrow_ten_pairs",
        "escrow_pq_why_beside_a_secret",
        "escrow_pair_after_null_pq_of_another_name",
        "escrow_pq_why_not_a_word",
        "escrow_eleven_pairs",
        "escrow_pq_before_recovery",
        "escrow_pqs_31_bytes",
        "escrow_pqs_33_bytes",
        "escrow_gen_0",
        "escrow_plaintext_trailing_byte",
        "escrow_sealed_v2_plaintext_under_v1_label",
        "escrow_sealed_v1_plaintext_under_v2_label",
    ] {
        assert!(names.contains(&needed), "{needed}");
    }
}

struct Negative {
    name: &'static str,
    target: &'static str,
    what: &'static str,
    bytes: Vec<u8>,
    error: &'static str,
    /// For a sealed vector: what the reader of version 1 says.
    v1: Option<&'static str>,
}

/// The pairs of an `account` payload after `v` and `kind`, with the
/// secret as given.
fn account_tail(e: &mut Encoder, gen: u64, pqs: &[u8]) {
    e.text("npub")
        .bytes(&npub())
        .text("nsec")
        .bytes(&NSEC)
        .text("created_at")
        .uint(CREATED_AT)
        .text("sync")
        .null()
        .text("pq")
        .map(2)
        .text("gen")
        .uint(gen)
        .text("pqs")
        .bytes(pqs);
}

fn account_with(gen: u64, pqs: &[u8]) -> Vec<u8> {
    cbor(|e| {
        e.map(7).text("v").uint(2).text("kind").text("account");
        account_tail(e, gen, pqs);
    })
}

/// A version 2 escrow plaintext over Veydan Cloud and without a lock, with
/// the number of pairs, the version and the secret as given.
fn escrow_with(pairs: usize, v: u64, gen: u64, pqs: &[u8]) -> Vec<u8> {
    cbor(|e| {
        escrow_head(e, pairs, v);
        e.text("recovery")
            .map(3)
            .text("k")
            .uint(3)
            .text("n")
            .uint(5)
            .text("generation")
            .uint(3)
            .text("pq")
            .map(2)
            .text("gen")
            .uint(gen)
            .text("pqs")
            .bytes(pqs);
    })
}

/// `v` to `lock` of an escrow plaintext.
fn escrow_head(e: &mut Encoder, pairs: usize, v: u64) {
    e.map(pairs)
        .text("v")
        .uint(v)
        .text("npub")
        .bytes(&npub())
        .text("created_at")
        .uint(CREATED_AT)
        .text("generation")
        .uint(3)
        .text("nsec")
        .bytes(&NSEC)
        .text("sync")
        .map(3)
        .text("vault_id")
        .text(SYNC_VAULT)
        .text("vmk")
        .bytes(&[0x77; 32])
        .text("storage")
        .text("cloud")
        .text("lock")
        .null();
}

fn negative_vectors() -> Vec<Negative> {
    let mut out = Vec::new();
    let mut add = |name, target, what, bytes: Vec<u8>, error, v1| {
        out.push(Negative {
            name,
            target,
            what,
            bytes,
            error,
            v1,
        })
    };
    let good_account = LinkV2::Account(link_account()).to_cbor().to_vec();
    let good_confirm = LinkV2::Confirm(link_confirm()).to_cbor().to_vec();
    let v1_payload = link_account().to_v1().to_cbor().to_vec();
    assert_eq!(
        account_with(2, &pqs()),
        LinkV2::Account(account_but(|a| a.sync = None))
            .to_cbor()
            .to_vec()
    );

    // ── The payload of a link ──
    add(
        "link_payload_version_3",
        "link_payload",
        "an account payload whose v is 3",
        cbor(|e| {
            e.map(7).text("v").uint(3).text("kind").text("account");
            account_tail(e, 2, &pqs());
        }),
        "Version(3)",
        None,
    );
    add(
        "link_payload_of_version_1",
        "link_payload",
        "the payload of version 1: five pairs, v 1",
        v1_payload.clone(),
        "Version(1)",
        None,
    );
    add(
        "link_account_six_pairs",
        "link_payload",
        "an account without its last pair, pq",
        cbor(|e| {
            e.map(6)
                .text("v")
                .uint(2)
                .text("kind")
                .text("account")
                .text("npub")
                .bytes(&npub())
                .text("nsec")
                .bytes(&NSEC)
                .text("created_at")
                .uint(CREATED_AT)
                .text("sync")
                .null();
        }),
        "Format",
        None,
    );
    add(
        "link_account_eight_pairs",
        "link_payload",
        "an account with a pair after pq",
        cbor(|e| {
            e.map(8).text("v").uint(2).text("kind").text("account");
            account_tail(e, 2, &pqs());
            e.text("x").uint(1);
        }),
        "Format",
        None,
    );
    add(
        "link_account_pq_before_sync",
        "link_payload",
        "an account whose last two keys changed places",
        cbor(|e| {
            e.map(7)
                .text("v")
                .uint(2)
                .text("kind")
                .text("account")
                .text("npub")
                .bytes(&npub())
                .text("nsec")
                .bytes(&NSEC)
                .text("created_at")
                .uint(CREATED_AT)
                .text("pq")
                .null()
                .text("sync")
                .null();
        }),
        "Format",
        None,
    );
    add(
        "link_kind_before_v",
        "link_payload",
        "an account whose first two keys changed places",
        cbor(|e| {
            e.map(7).text("kind").text("account").text("v").uint(2);
            account_tail(e, 2, &pqs());
        }),
        "Format",
        None,
    );
    add(
        "link_kind_unknown",
        "link_payload",
        "seven pairs of a kind this version does not know",
        cbor(|e| {
            e.map(7).text("v").uint(2).text("kind").text("everything");
            account_tail(e, 2, &pqs());
        }),
        "Format",
        None,
    );
    add(
        "link_kind_confirm_with_the_pairs_of_an_account",
        "link_payload",
        "kind confirm over the seven pairs of an account: a confirm that brings an nsec",
        cbor(|e| {
            e.map(7).text("v").uint(2).text("kind").text("confirm");
            account_tail(e, 2, &pqs());
        }),
        "Format",
        None,
    );
    add(
        "link_kind_account_with_the_pairs_of_a_confirm",
        "link_payload",
        "kind account over the five pairs of a confirm: an account without an nsec",
        cbor(|e| {
            e.map(5)
                .text("v")
                .uint(2)
                .text("kind")
                .text("account")
                .text("npub")
                .bytes(&npub())
                .text("created_at")
                .uint(CREATED_AT)
                .text("pq")
                .map(2)
                .text("gen")
                .uint(2)
                .text("pqs")
                .bytes(&pqs());
        }),
        "Format",
        None,
    );
    add(
        "link_confirm_pq_null",
        "link_payload",
        "a confirm that carries no secret",
        cbor(|e| {
            e.map(5)
                .text("v")
                .uint(2)
                .text("kind")
                .text("confirm")
                .text("npub")
                .bytes(&npub())
                .text("created_at")
                .uint(CREATED_AT)
                .text("pq")
                .null();
        }),
        "Format",
        None,
    );
    add(
        "link_confirm_four_pairs",
        "link_payload",
        "a confirm without its last pair",
        cbor(|e| {
            e.map(4)
                .text("v")
                .uint(2)
                .text("kind")
                .text("confirm")
                .text("npub")
                .bytes(&npub())
                .text("created_at")
                .uint(CREATED_AT);
        }),
        "Format",
        None,
    );
    add(
        "link_pqs_31_bytes",
        "link_payload",
        "a secret of 31 bytes",
        account_with(2, &pqs()[..31]),
        "Format",
        None,
    );
    add(
        "link_pqs_33_bytes",
        "link_payload",
        "a secret of 33 bytes",
        account_with(2, &[pqs().as_slice(), &[0x70]].concat()),
        "Format",
        None,
    );
    add(
        "link_gen_0",
        "link_payload",
        "generation 0",
        account_with(0, &pqs()),
        "Format",
        None,
    );
    add(
        "link_gen_over_32_bits",
        "link_payload",
        "generation 2^32",
        account_with(1 << 32, &pqs()),
        "Format",
        None,
    );
    add(
        "link_gen_not_shortest",
        "link_payload",
        "generation 2 written in two bytes (18 02)",
        {
            let good = account_with(2, &pqs());
            // … "gen" 02 "pqs" 58 20 <32>: the integer is 38 bytes from the end.
            let at = good.len() - 39;
            assert_eq!(good[at], 0x02);
            let mut bytes = good[..at].to_vec();
            bytes.extend_from_slice(&[0x18, 0x02]);
            bytes.extend_from_slice(&good[at + 1..]);
            bytes
        },
        "Format",
        None,
    );
    add(
        "link_npub_31_bytes",
        "link_payload",
        "a confirm whose npub is 31 bytes",
        cbor(|e| {
            e.map(5)
                .text("v")
                .uint(2)
                .text("kind")
                .text("confirm")
                .text("npub")
                .bytes(&npub()[..31])
                .text("created_at")
                .uint(CREATED_AT)
                .text("pq")
                .map(2)
                .text("gen")
                .uint(2)
                .text("pqs")
                .bytes(&pqs());
        }),
        "Format",
        None,
    );
    add(
        "link_payload_trailing_byte",
        "link_payload",
        "a good account and one byte more",
        [good_account.as_slice(), &[0x00]].concat(),
        "Format",
        None,
    );
    add(
        "link_payload_cut_short",
        "link_payload",
        "a good confirm without its last byte",
        good_confirm[..good_confirm.len() - 1].to_vec(),
        "Format",
        None,
    );
    add(
        "link_payload_indefinite_map",
        "link_payload",
        "a good confirm as a map of indefinite length",
        {
            let mut bytes = vec![0xbf];
            bytes.extend_from_slice(&good_confirm[1..]);
            bytes.push(0xff);
            bytes
        },
        "Format",
        None,
    );

    // ── A link blob: fast parameters, the code and T of the inputs ──
    let good_blob = link_blob(LINK_VERSION_2, LINK_AAD_2, &good_account, NONCE_NEGATIVE);
    let good_v1_blob = link_blob(LINK_VERSION, LINK_AAD, &v1_payload, NONCE_NEGATIVE);
    assert!(devicelink::open_any_with(&code(), &T_PUB, &good_blob, &FAST).is_ok());
    assert!(devicelink::open_any_with(&code(), &T_PUB, &good_v1_blob, &FAST).is_ok());
    let with_first = |blob: &[u8], first: u8| {
        let mut bytes = blob.to_vec();
        bytes[0] = first;
        bytes
    };
    add(
        "link_blob_version_3",
        "link_blob",
        "a good version 2 blob whose first byte is 3",
        with_first(&good_blob, 3),
        "Version(3)",
        Some("Version(3)"),
    );
    add(
        "link_blob_version_0",
        "link_blob",
        "a good version 2 blob whose first byte is 0",
        with_first(&good_blob, 0),
        "Version(0)",
        Some("Version(0)"),
    );
    add(
        "link_blob_v2_payload_under_v1_label",
        "link_blob",
        "first byte 2, a version 2 payload sealed under veydan-device-link/1",
        link_blob(LINK_VERSION_2, LINK_AAD, &good_account, NONCE_NEGATIVE),
        "Decrypt",
        Some("Version(2)"),
    );
    add(
        "link_blob_v1_payload_under_v2_label",
        "link_blob",
        "first byte 1, a version 1 payload sealed under veydan-device-link/2",
        link_blob(LINK_VERSION, LINK_AAD_2, &v1_payload, NONCE_NEGATIVE),
        "Decrypt",
        Some("Decrypt"),
    );
    add(
        "link_blob_v2_first_byte_1",
        "link_blob",
        "a good version 2 blob whose first byte is 1",
        with_first(&good_blob, 1),
        "Decrypt",
        Some("Decrypt"),
    );
    add(
        "link_blob_v1_first_byte_2",
        "link_blob",
        "a good version 1 blob whose first byte is 2",
        with_first(&good_v1_blob, 2),
        "Decrypt",
        Some("Version(2)"),
    );
    add(
        "link_blob_v1_payload_in_a_v2_blob",
        "link_blob",
        "first byte 2 and label 2 over the payload of version 1",
        link_blob(LINK_VERSION_2, LINK_AAD_2, &v1_payload, NONCE_NEGATIVE),
        "Version(1)",
        Some("Version(2)"),
    );
    add(
        "link_blob_v2_account_in_a_v1_blob",
        "link_blob",
        "first byte 1 and label 1 over an account of version 2",
        link_blob(LINK_VERSION, LINK_AAD, &good_account, NONCE_NEGATIVE),
        "Format",
        Some("Format"),
    );
    add(
        "link_blob_v2_confirm_in_a_v1_blob",
        "link_blob",
        "first byte 1 and label 1 over a confirm of version 2 (five pairs, as version 1 has)",
        link_blob(LINK_VERSION, LINK_AAD, &good_confirm, NONCE_NEGATIVE),
        "Version(2)",
        Some("Version(2)"),
    );
    add(
        "link_blob_npub_not_of_the_nsec",
        "link_blob",
        "a version 2 account whose npub is not its nsec's",
        link_blob(
            LINK_VERSION_2,
            LINK_AAD_2,
            &LinkV2::Account(account_but(|a| a.npub = [0x07; 32])).to_cbor(),
            NONCE_NEGATIVE,
        ),
        "Identity",
        Some("Version(2)"),
    );
    add(
        "link_blob_payload_trailing_byte",
        "link_blob",
        "a version 2 blob that opens to a good account and one byte more",
        link_blob(
            LINK_VERSION_2,
            LINK_AAD_2,
            &[good_account.as_slice(), &[0x00]].concat(),
            NONCE_NEGATIVE,
        ),
        "Format",
        Some("Version(2)"),
    );
    add(
        "link_blob_last_byte_changed",
        "link_blob",
        "a good version 2 blob with the last bit of its tag changed",
        {
            let mut bytes = good_blob.clone();
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
            bytes
        },
        "Decrypt",
        Some("Version(2)"),
    );
    add(
        "link_blob_cut_short",
        "link_blob",
        "the first 40 bytes of a good version 2 blob: shorter than a nonce and a tag",
        good_blob[..40].to_vec(),
        "Format",
        Some("Format"),
    );

    // ── The plaintext of an escrow ──
    let good_escrow = escrow_pq().to_cbor().to_vec();
    let v1_escrow = escrow_pq().base.to_cbor().to_vec();
    assert_eq!(
        escrow_with(9, 2, 2, &pqs()),
        EscrowV2 {
            base: base(SyncKeys::cloud(SYNC_VAULT, [0x77; 32]), false),
            pq: Some(pq()),
            pq_why: None,
        }
        .to_cbor()
        .to_vec()
    );
    add(
        "escrow_plaintext_version_3",
        "escrow_plaintext",
        "nine pairs whose v is 3",
        escrow_with(9, 3, 2, &pqs()),
        "Version(3)",
        None,
    );
    add(
        "escrow_plaintext_nine_pairs_version_1",
        "escrow_plaintext",
        "nine pairs whose v is 1",
        escrow_with(9, 1, 2, &pqs()),
        "Version(1)",
        None,
    );
    add(
        "escrow_plaintext_of_version_1",
        "escrow_plaintext",
        "the plaintext of version 1: eight pairs",
        v1_escrow.clone(),
        "Format",
        None,
    );
    add(
        "escrow_ten_pairs",
        "escrow_plaintext",
        "a pair after pq",
        {
            let mut bytes = escrow_with(10, 2, 2, &pqs());
            bytes.extend_from_slice(&cbor(|e| {
                e.text("x").uint(1);
            }));
            bytes
        },
        "Format",
        None,
    );
    // The tenth pair: `pq_why`, a word, beside `pq: null` alone.
    let null_then = |pairs: usize, tail: &dyn Fn(&mut Encoder)| {
        cbor(|e| {
            escrow_head(e, pairs, 2);
            e.text("recovery")
                .map(3)
                .text("k")
                .uint(3)
                .text("n")
                .uint(5)
                .text("generation")
                .uint(3)
                .text("pq")
                .null();
            tail(e);
        })
    };
    assert_eq!(
        null_then(10, &|e| {
            e.text("pq_why").text("account");
        }),
        EscrowV2 {
            base: base(SyncKeys::cloud(SYNC_VAULT, [0x77; 32]), false),
            pq: None,
            pq_why: Some("account".to_owned()),
        }
        .to_cbor()
        .to_vec()
    );
    add(
        "escrow_pq_why_beside_a_secret",
        "escrow_plaintext",
        "pq_why after a pq that is a secret",
        {
            let mut bytes = escrow_with(10, 2, 2, &pqs());
            bytes.extend_from_slice(&cbor(|e| {
                e.text("pq_why").text("account");
            }));
            bytes
        },
        "Format",
        None,
    );
    add(
        "escrow_pair_after_null_pq_of_another_name",
        "escrow_plaintext",
        "a tenth pair after pq: null whose key is not pq_why",
        null_then(10, &|e| {
            e.text("why").text("account");
        }),
        "Format",
        None,
    );
    add(
        "escrow_pq_why_empty",
        "escrow_plaintext",
        "pq_why of no bytes",
        null_then(10, &|e| {
            e.text("pq_why").text("");
        }),
        "Format",
        None,
    );
    add(
        "escrow_pq_why_33_bytes",
        "escrow_plaintext",
        "pq_why of 33 letters",
        null_then(10, &|e| {
            e.text("pq_why").text(&"a".repeat(33));
        }),
        "Format",
        None,
    );
    add(
        "escrow_pq_why_not_a_word",
        "escrow_plaintext",
        "pq_why with a letter that is not a to z or _",
        null_then(10, &|e| {
            e.text("pq_why").text("Account");
        }),
        "Format",
        None,
    );
    add(
        "escrow_pq_why_not_text",
        "escrow_plaintext",
        "pq_why that is a number",
        null_then(10, &|e| {
            e.text("pq_why").uint(1);
        }),
        "Format",
        None,
    );
    add(
        "escrow_eleven_pairs",
        "escrow_plaintext",
        "a pair after pq_why",
        null_then(11, &|e| {
            e.text("pq_why").text("account").text("x").uint(1);
        }),
        "Format",
        None,
    );
    add(
        "escrow_pq_before_recovery",
        "escrow_plaintext",
        "the last two keys changed places",
        cbor(|e| {
            escrow_head(e, 9, 2);
            e.text("pq")
                .null()
                .text("recovery")
                .map(3)
                .text("k")
                .uint(3)
                .text("n")
                .uint(5)
                .text("generation")
                .uint(3);
        }),
        "Format",
        None,
    );
    add(
        "escrow_pq_is_a_number",
        "escrow_plaintext",
        "pq neither null nor a map",
        cbor(|e| {
            escrow_head(e, 9, 2);
            e.text("recovery")
                .map(3)
                .text("k")
                .uint(3)
                .text("n")
                .uint(5)
                .text("generation")
                .uint(3)
                .text("pq")
                .uint(0);
        }),
        "Format",
        None,
    );
    add(
        "escrow_pqs_31_bytes",
        "escrow_plaintext",
        "a secret of 31 bytes",
        escrow_with(9, 2, 2, &pqs()[..31]),
        "Format",
        None,
    );
    add(
        "escrow_pqs_33_bytes",
        "escrow_plaintext",
        "a secret of 33 bytes",
        escrow_with(9, 2, 2, &[pqs().as_slice(), &[0x70]].concat()),
        "Format",
        None,
    );
    add(
        "escrow_gen_0",
        "escrow_plaintext",
        "generation 0",
        escrow_with(9, 2, 0, &pqs()),
        "Format",
        None,
    );
    add(
        "escrow_gen_over_32_bits",
        "escrow_plaintext",
        "generation 2^32",
        escrow_with(9, 2, 1 << 32, &pqs()),
        "Format",
        None,
    );
    add(
        "escrow_plaintext_trailing_byte",
        "escrow_plaintext",
        "a good plaintext and one byte more",
        [good_escrow.as_slice(), &[0x00]].concat(),
        "Format",
        None,
    );
    add(
        "escrow_plaintext_cut_short",
        "escrow_plaintext",
        "a good plaintext without its last byte",
        good_escrow[..good_escrow.len() - 1].to_vec(),
        "Format",
        None,
    );

    // ── A sealed escrow: fast parameters in its header ──
    let good_sealed = escrow_sealed(ESCROW_VERSION_2, ESCROW_AAD_2, &good_escrow, NONCE_NEGATIVE);
    let good_v1_sealed = escrow_sealed(ESCROW_VERSION, ESCROW_AAD, &v1_escrow, NONCE_NEGATIVE);
    assert!(escrow::open_any(&rk(), &good_sealed).is_ok());
    assert!(escrow::open_any(&rk(), &good_v1_sealed).is_ok());
    add(
        "escrow_sealed_version_3",
        "escrow_sealed",
        "a good version 2 escrow whose first byte is 3",
        with_first(&good_sealed, 3),
        "Version(3)",
        Some("Version(3)"),
    );
    add(
        "escrow_sealed_version_0",
        "escrow_sealed",
        "a good version 2 escrow whose first byte is 0",
        with_first(&good_sealed, 0),
        "Version(0)",
        Some("Version(0)"),
    );
    add(
        "escrow_sealed_v2_plaintext_under_v1_label",
        "escrow_sealed",
        "first byte 2, a version 2 plaintext sealed under veydan-escrow/1",
        escrow_sealed(ESCROW_VERSION_2, ESCROW_AAD, &good_escrow, NONCE_NEGATIVE),
        "Decrypt",
        Some("Version(2)"),
    );
    add(
        "escrow_sealed_v1_plaintext_under_v2_label",
        "escrow_sealed",
        "first byte 1, a version 1 plaintext sealed under veydan-escrow/2",
        escrow_sealed(ESCROW_VERSION, ESCROW_AAD_2, &v1_escrow, NONCE_NEGATIVE),
        "Decrypt",
        Some("Decrypt"),
    );
    add(
        "escrow_sealed_v2_first_byte_1",
        "escrow_sealed",
        "a good version 2 escrow whose first byte is 1",
        with_first(&good_sealed, 1),
        "Decrypt",
        Some("Decrypt"),
    );
    add(
        "escrow_sealed_v1_first_byte_2",
        "escrow_sealed",
        "a good version 1 escrow whose first byte is 2",
        with_first(&good_v1_sealed, 2),
        "Decrypt",
        Some("Version(2)"),
    );
    add(
        "escrow_sealed_v1_plaintext_in_a_v2_escrow",
        "escrow_sealed",
        "first byte 2 and label 2 over the plaintext of version 1",
        escrow_sealed(ESCROW_VERSION_2, ESCROW_AAD_2, &v1_escrow, NONCE_NEGATIVE),
        "Format",
        Some("Version(2)"),
    );
    add(
        "escrow_sealed_v2_plaintext_in_a_v1_escrow",
        "escrow_sealed",
        "first byte 1 and label 1 over the plaintext of version 2",
        escrow_sealed(ESCROW_VERSION, ESCROW_AAD, &good_escrow, NONCE_NEGATIVE),
        "Format",
        Some("Format"),
    );
    add(
        "escrow_sealed_npub_not_of_the_nsec",
        "escrow_sealed",
        "a version 2 escrow whose npub is not its nsec's",
        escrow_sealed(
            ESCROW_VERSION_2,
            ESCROW_AAD_2,
            &{
                let mut record = escrow_pq();
                record.base.npub = [0x07; 32];
                record
            }
            .to_cbor(),
            NONCE_NEGATIVE,
        ),
        "Identity",
        Some("Version(2)"),
    );
    add(
        "escrow_sealed_plaintext_trailing_byte",
        "escrow_sealed",
        "a version 2 escrow that opens to a good plaintext and one byte more",
        escrow_sealed(
            ESCROW_VERSION_2,
            ESCROW_AAD_2,
            &[good_escrow.as_slice(), &[0x00]].concat(),
            NONCE_NEGATIVE,
        ),
        "Format",
        Some("Version(2)"),
    );
    add(
        "escrow_sealed_last_byte_changed",
        "escrow_sealed",
        "a good version 2 escrow with the last bit of its tag changed",
        {
            let mut bytes = good_sealed.clone();
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
            bytes
        },
        "Decrypt",
        Some("Version(2)"),
    );
    add(
        "escrow_sealed_cut_short",
        "escrow_sealed",
        "the first 60 bytes of a good version 2 escrow: a header and less than a tag",
        good_sealed[..60].to_vec(),
        "Format",
        Some("Format"),
    );
    out
}

// ── One version against the other ───────────────────────────────────────

/// An app from before version 2 holds the reader of version 1 alone. On a
/// version 2 blob it stops at the first byte: before the key is derived
/// and before anything is decrypted, so the answer is "this version", and
/// never the "does not open" a wrong code gives.
#[test]
fn the_v1_reader_refuses_v2_by_its_version_before_any_key() {
    let wrong_code = LinkCode::parse("zoo zoo zoo zoo zoo zoo zoo zoo").unwrap();
    let blob = link_blob(
        LINK_VERSION_2,
        LINK_AAD_2,
        &LinkV2::Confirm(link_confirm()).to_cbor(),
        NONCE_NEGATIVE,
    );
    // A wrong code and another T would be `Decrypt` if the key were tried.
    for (c, t) in [(code(), T_PUB), (wrong_code, [0xac; 32])] {
        assert_eq!(
            devicelink::open_with(&c, &t, &blob, &FAST),
            Err(DeviceLinkError::Version(2))
        );
        assert_eq!(
            devicelink::open(&c, &t, &blob),
            Err(DeviceLinkError::Version(2))
        );
    }
    // Parameters no reader would run are `Kdf` once the key is derived:
    // the version is said first.
    let never = KdfParams {
        memory_kib: 0,
        iterations: 0,
        parallelism: 0,
    };
    assert_eq!(
        devicelink::open_with(&code(), &T_PUB, &blob, &never),
        Err(DeviceLinkError::Version(2))
    );
    let v1_blob = link_blob(
        LINK_VERSION,
        LINK_AAD,
        &link_account().to_v1().to_cbor(),
        NONCE_NEGATIVE,
    );
    assert_eq!(
        devicelink::open_with(&code(), &T_PUB, &v1_blob, &never),
        Err(DeviceLinkError::Kdf)
    );
    // Bytes that are no ciphertext at all, under the version byte.
    let mut junk = vec![LINK_VERSION_2];
    junk.extend_from_slice(&[0xee; 80]);
    assert_eq!(
        devicelink::open_with(&code(), &T_PUB, &junk, &FAST),
        Err(DeviceLinkError::Version(2))
    );

    // The escrow: the header of version 1's reader says the version before
    // it looks at the parameters, and `open` goes no further.
    let sealed = escrow_sealed(
        ESCROW_VERSION_2,
        ESCROW_AAD_2,
        &escrow_pq().to_cbor(),
        NONCE_NEGATIVE,
    );
    let other = RecoveryKey::from_bytes([5u8; 16]).unwrap();
    assert_eq!(escrow::open(&rk(), &sealed), Err(EscrowError::Version(2)));
    assert_eq!(escrow::open(&other, &sealed), Err(EscrowError::Version(2)));
    assert_eq!(Header::parse(&sealed), Err(EscrowError::Version(2)));
    // Parameters above the ceilings are `KdfParams` for a version the
    // reader takes, and still `Version` for one it does not.
    let mut heavy = sealed.clone();
    heavy[1..5].copy_from_slice(&(2u32 * 1024 * 1024).to_be_bytes());
    assert_eq!(escrow::open(&rk(), &heavy), Err(EscrowError::Version(2)));
    assert_eq!(escrow::open_any(&rk(), &heavy), Err(EscrowError::KdfParams));
    let mut junk = vec![ESCROW_VERSION_2];
    junk.extend_from_slice(&[0xee; 120]);
    assert_eq!(escrow::open(&rk(), &junk), Err(EscrowError::Version(2)));
    // The plaintext reader of version 1, were it ever handed a version 2
    // plaintext: nine pairs are not eight.
    assert_eq!(
        Escrow::from_cbor(&escrow_pq().to_cbor()),
        Err(EscrowError::Format)
    );
    assert_eq!(
        LinkPayload::from_cbor(&LinkV2::Account(link_account()).to_cbor()),
        Err(DeviceLinkError::Format)
    );
    assert_eq!(
        LinkPayload::from_cbor(&LinkV2::Confirm(link_confirm()).to_cbor()),
        Err(DeviceLinkError::Version(2))
    );
}

/// The reader of both versions gives version 1's golden bytes as the
/// reader of version 1 does.
#[test]
fn the_reader_of_both_versions_reads_the_golden_set_of_v1() {
    let v1: Value = serde_json::from_str(GOLDEN_V1).unwrap();
    let blob = unhex(&v1["device_link"]["blob_hex"]);
    let payload = devicelink::open(&code(), &T_PUB, &blob).unwrap();
    let opened = devicelink::open_any(&code(), &T_PUB, &blob).unwrap();
    assert_eq!(opened, devicelink::Opened::V1(payload.clone()));
    assert_eq!(opened.version(), 1);
    assert_eq!(opened.npub(), &npub());
    assert_eq!(payload, link_account().to_v1());

    let sealed = unhex(&v1["escrow"]["sealed_hex"]);
    let record = escrow::open(&rk(), &sealed).unwrap();
    let opened = escrow::open_any(&rk(), &sealed).unwrap();
    assert_eq!(opened, escrow::Opened::V1(record.clone()));
    assert_eq!(opened.version(), 1);
    assert_eq!(opened.base(), &record);
    assert_eq!(opened.pq(), None);
    assert_eq!(record, escrow_pq().base);
    assert_eq!(
        Header::parse_any(&sealed).unwrap(),
        Header::parse(&sealed).unwrap()
    );
}

/// The sender that does not know the new device to read version 2 writes
/// version 1: the account without the secret.
#[test]
fn an_account_goes_as_v1_without_the_secret() {
    let account = link_account();
    let v1 = account.to_v1();
    assert_eq!(
        (v1.npub, v1.nsec, v1.created_at),
        (account.npub, account.nsec, account.created_at)
    );
    assert_eq!(v1.sync, account.sync);
    let blob = devicelink::seal_with(&code(), &T_PUB, &v1, &FAST, NONCE_NEGATIVE).unwrap();
    assert_eq!(blob[0], 1);
    assert_eq!(
        devicelink::open_with(&code(), &T_PUB, &blob, &FAST).unwrap(),
        v1
    );
    // Nothing of the secret is in what is sealed.
    assert!(!v1.to_cbor().windows(32).any(|w| w == pqs()));
    assert!(!v1.to_cbor().windows(2).any(|w| w == b"pq"));
}

#[test]
fn seal_open_v2_fresh_nonce() {
    for link in [
        LinkV2::Account(link_account()),
        LinkV2::Confirm(link_confirm()),
    ] {
        let blob = devicelink::seal_v2_with(&code(), &T_PUB, &link, &FAST).unwrap();
        assert_eq!(blob[0], 2);
        assert_eq!(
            devicelink::open_any_with(&code(), &T_PUB, &blob, &FAST).unwrap(),
            devicelink::Opened::V2(link.clone())
        );
        let again = devicelink::seal_v2_with(&code(), &T_PUB, &link, &FAST).unwrap();
        assert_ne!(again[1..25], blob[1..25]);
        // Another code and another T.
        let other = LinkCode::parse("zoo ability able about above absent absorb abstract").unwrap();
        assert_eq!(
            devicelink::open_any_with(&other, &T_PUB, &blob, &FAST),
            Err(DeviceLinkError::Decrypt)
        );
        assert_eq!(
            devicelink::open_any_with(&code(), &[0xac; 32], &blob, &FAST),
            Err(DeviceLinkError::Decrypt)
        );
        // Every byte but the first is under the tag; the first chooses
        // the label.
        for at in [1, 24, 25, blob.len() / 2, blob.len() - 1] {
            let mut t = blob.clone();
            t[at] ^= 0x80;
            assert_eq!(
                devicelink::open_any_with(&code(), &T_PUB, &t, &FAST),
                Err(DeviceLinkError::Decrypt),
                "{at}"
            );
        }
    }
    // The production entry of the escrow: production parameters, fresh
    // salt and nonce.
    let record = escrow_pq();
    let sealed = escrow::seal_v2(&rk(), &record).unwrap();
    let (header, _) = Header::parse_any(&sealed).unwrap();
    assert_eq!((header.version, header.kdf), (2, KdfParams::production()));
    assert_eq!(
        escrow::open_any(&rk(), &sealed).unwrap(),
        escrow::Opened::V2(record.clone())
    );
    let again = escrow::seal_v2(&rk(), &record).unwrap();
    assert_ne!(again[13..53], sealed[13..53]);
    let other = RecoveryKey::from_bytes([5u8; 16]).unwrap();
    assert_eq!(escrow::open_any(&other, &sealed), Err(EscrowError::Decrypt));
}

/// A confirm names an account and brings no nsec to check the name
/// against: the reader hands the npub over as written, and the caller
/// compares it with its own.
#[test]
fn a_confirm_is_of_the_npub_it_names() {
    let link = LinkV2::Confirm(ConfirmLink {
        npub: [0x07; 32],
        created_at: CREATED_AT,
        pq: pq(),
    });
    let blob = devicelink::seal_v2_with(&code(), &T_PUB, &link, &FAST).unwrap();
    let opened = devicelink::open_any_with(&code(), &T_PUB, &blob, &FAST).unwrap();
    assert_eq!(opened.npub(), &[0x07; 32]);
    assert_ne!(opened.npub(), &npub());
    // An account is checked against its nsec.
    let link = LinkV2::Account(account_but(|a| a.npub = [0x07; 32]));
    let blob = devicelink::seal_v2_with(&code(), &T_PUB, &link, &FAST).unwrap();
    assert_eq!(
        devicelink::open_any_with(&code(), &T_PUB, &blob, &FAST),
        Err(DeviceLinkError::Identity)
    );
}

// ── Sizes ───────────────────────────────────────────────────────────────

/// The largest escrow a person can reasonably make: a storage of their own
/// with every field of its access as long as the services allow, the lock,
/// the trusted people and the secret with the largest generation. The cap
/// of 4 KiB (vstore holds the same) does not move.
#[test]
fn the_largest_realistic_escrow_v2_is_under_the_cap() {
    let mut record = base(
        SyncKeys {
            vault_id: SYNC_VAULT.to_owned(),
            vmk: [0x77; 32],
            storage: Storage::S3 {
                // A long endpoint; the longest region, bucket (63 by the
                // rules of S3) and key names in use, with room.
                endpoint: format!("https://{}.example.com", "s".repeat(108)),
                region: "r".repeat(32),
                bucket: "b".repeat(63),
                prefix: "p".repeat(128),
                access_key: "A".repeat(128),
                secret_key: "S".repeat(128),
                path_style: true,
            },
        },
        true,
    );
    record.created_at = u64::MAX;
    record.generation = u32::MAX;
    record.recovery = RecoveryParams {
        k: 255,
        n: 255,
        generation: u32::MAX,
    };
    let largest = EscrowV2 {
        base: record,
        pq: Some(PqSecret::new(u32::MAX, pqs()).unwrap()),
        pq_why: None,
    };
    let plaintext = largest.to_cbor().len();
    let sealed = escrow::seal_v2_at(&rk(), &largest, &FAST, SALT, NONCE_NEGATIVE).unwrap();
    assert_eq!(sealed.len(), 53 + plaintext + 16);
    assert_eq!((plaintext, sealed.len()), (1093, 1162));
    assert!(sealed.len() < ESCROW_MAX_BYTES / 3);
    // The secret costs 51 bytes at most over version 1 (47 with a
    // generation under 24), and 4 when there is none.
    assert_eq!(plaintext - largest.base.to_cbor().len(), 51);
    // The golden records.
    for (record, want) in [
        (escrow_pq(), 456),
        (escrow_own(), 608),
        (escrow_no_pq(), 322),
        (escrow_no_pq_by_account(), 337),
    ] {
        let sealed = escrow::seal_v2_at(&rk(), &record, &FAST, SALT, NONCE_NEGATIVE).unwrap();
        assert_eq!(sealed.len(), want);
    }
    // A plaintext that does not fit is not written.
    let mut over = escrow_pq();
    over.base.sync.vault_id = "x".repeat(ESCROW_MAX_BYTES);
    assert_eq!(
        escrow::seal_v2_at(&rk(), &over, &FAST, SALT, NONCE_NEGATIVE),
        Err(EscrowError::TooLarge)
    );
    assert_eq!(
        escrow::open_any(&rk(), &vec![2u8; ESCROW_MAX_BYTES + 1]),
        Err(EscrowError::TooLarge)
    );
}

#[test]
fn the_sizes_of_a_link_v2() {
    let len = |link: LinkV2| {
        devicelink::seal_v2_at(&code(), &T_PUB, &link, &FAST, NONCE_NEGATIVE)
            .unwrap()
            .len()
    };
    // 1 + 24 + payload + 16.
    assert_eq!(len(LinkV2::Confirm(link_confirm())), 160);
    assert_eq!(len(LinkV2::Account(link_bare())), 162);
    assert_eq!(len(LinkV2::Account(link_account())), 304);
    // With a storage of the user's own and its access.
    let own = account_but(|a| {
        a.sync = Some(SyncKeys {
            vault_id: SYNC_VAULT.to_owned(),
            vmk: [0x77; 32],
            storage: s3(),
        })
    });
    assert_eq!(len(LinkV2::Account(own)), 456);
    let v1 = devicelink::seal_with(
        &code(),
        &T_PUB,
        &link_account().to_v1(),
        &FAST,
        NONCE_NEGATIVE,
    )
    .unwrap();
    assert_eq!(v1.len(), 244);
}

// ── Malformed input ─────────────────────────────────────────────────────

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// The parsers of version 2 on random and mutated bytes: an error or a
/// value, never a panic — and a value only when it is written back as the
/// very bytes that were read, so that no two encodings give one payload.
/// The seed comes from the clock and is printed; `VEYDAN_RECOVERY_SEED`
/// replays one (as `malformed_input_never_panics` of `tests/recovery.rs`).
#[test]
fn malformed_v2_input_never_panics_and_reads_one_encoding() {
    let seed = std::env::var("VEYDAN_RECOVERY_SEED")
        .ok()
        .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
        .unwrap_or_else(|| {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            0x9e37_79b9_7f4a_7c15 ^ nanos
        })
        .max(1);
    eprintln!(
        "malformed_v2_input_never_panics_and_reads_one_encoding: VEYDAN_RECOVERY_SEED={seed:#x}"
    );
    let mut rng = XorShift(seed);
    let links = [
        LinkV2::Account(link_account()).to_cbor().to_vec(),
        LinkV2::Account(link_bare()).to_cbor().to_vec(),
        LinkV2::Confirm(link_confirm()).to_cbor().to_vec(),
    ];
    let escrows = [
        escrow_pq().to_cbor().to_vec(),
        escrow_own().to_cbor().to_vec(),
        escrow_no_pq().to_cbor().to_vec(),
    ];
    let blob = link_blob(LINK_VERSION_2, LINK_AAD_2, &links[0], NONCE_NEGATIVE);
    let sealed = escrow_sealed(ESCROW_VERSION_2, ESCROW_AAD_2, &escrows[0], NONCE_NEGATIVE);
    for round in 0..4000 {
        let mut junk = vec![0u8; rng.below(200)];
        for b in junk.iter_mut() {
            *b = rng.next() as u8;
        }
        let _ = LinkV2::from_cbor(&junk);
        let _ = EscrowV2::from_cbor(&junk);
        let _ = Header::parse_any(&junk);

        // A good plaintext with a byte changed, a byte put in, cut short.
        let mut l = links[round % 3].clone();
        match rng.below(3) {
            0 => {
                let at = rng.below(l.len());
                l[at] = rng.next() as u8;
            }
            1 => {
                let at = rng.below(l.len() + 1);
                l.insert(at, rng.next() as u8);
            }
            _ => l.truncate(rng.below(l.len())),
        }
        if let Ok(link) = LinkV2::from_cbor(&l) {
            assert_eq!(
                link.to_cbor().as_slice(),
                l.as_slice(),
                "seed {seed:#x} round {round}"
            );
        }
        let mut e = escrows[round % 3].clone();
        match rng.below(3) {
            0 => {
                let at = rng.below(e.len());
                e[at] = rng.next() as u8;
            }
            1 => {
                let at = rng.below(e.len() + 1);
                e.insert(at, rng.next() as u8);
            }
            _ => e.truncate(rng.below(e.len())),
        }
        if let Ok(record) = EscrowV2::from_cbor(&e) {
            assert_eq!(
                record.to_cbor().as_slice(),
                e.as_slice(),
                "seed {seed:#x} round {round}"
            );
        }

        // The sealed forms; the escrow past its parameter bytes, so that a
        // mutation never asks for more memory than the fast parameters.
        if round % 8 == 0 {
            let mut b = blob.clone();
            let at = rng.below(b.len());
            b[at] ^= 1 << rng.below(8);
            assert!(devicelink::open_any_with(&code(), &T_PUB, &b, &FAST).is_err());
            let mut s = sealed.clone();
            let at = 13 + rng.below(s.len() - 13);
            s[at] ^= 1 << rng.below(8);
            assert!(escrow::open_any(&rk(), &s).is_err());
        }
    }
}

// ── The golden file ─────────────────────────────────────────────────────

/// Prints the golden set of version 2: run by hand when the format
/// changes, and the output goes to `golden/recovery-v2.json`.
///
///   cargo test -p veydan-recovery --lib print_golden_v2 -- --ignored --nocapture
#[test]
#[ignore = "writes the golden set to stdout; run by hand on a format change"]
fn print_golden_v2() {
    let production = KdfParams::production();
    let link = |link: LinkV2, nonce: [u8; 24]| {
        let blob = devicelink::seal_v2_at(&code(), &T_PUB, &link, &production, nonce).unwrap();
        json!({
            "kind": link.kind(),
            "holds": match &link {
                LinkV2::Account(a) => json!({ "sync": a.sync.as_ref().map(|s| s.storage.name()), "pq": a.pq.is_some() }),
                LinkV2::Confirm(_) => json!({ "pq": true }),
            },
            "nonce_hex": hex::encode(nonce),
            "payload_cbor_hex": hex::encode(link.to_cbor().as_slice()),
            "blob_hex": hex::encode(&blob),
            "blob_len": blob.len(),
        })
    };
    let record = |record: EscrowV2, nonce: [u8; 24]| {
        let sealed = escrow::seal_v2_at(&rk(), &record, &production, SALT, nonce).unwrap();
        json!({
            "holds": { "sync": record.base.sync.storage.name(), "lock": record.base.lock.is_some(), "pq": record.pq.is_some(), "pq_why": record.pq_why },
            "nonce_hex": hex::encode(nonce),
            "plaintext_cbor_hex": hex::encode(record.to_cbor().as_slice()),
            "sealed_hex": hex::encode(&sealed),
            "sealed_len": sealed.len(),
        })
    };
    let negative: Vec<Value> = negative_vectors()
        .iter()
        .map(|n| {
            let mut v = json!({
                "name": n.name,
                "target": n.target,
                "what": n.what,
                "hex": hex::encode(&n.bytes),
                "error": n.error,
            });
            if let Some(v1) = n.v1 {
                v["v1_reader_error"] = json!(v1);
            }
            v
        })
        .collect();
    let out = json!({
        "version": 2,
        "note": "Golden set of crates/recovery, format v2: the device link and the escrow with the post-quantum secret of the account. Fixed inputs; changes only with a format version. The account, the recovery key, T and the code are those of recovery-v1.json. Regenerate: cargo test -p veydan-recovery --lib print_golden_v2 -- --ignored --nocapture. Recomputed by other code: python3 crates/recovery/golden/check-openssl.py",
        "inputs": {
            "rk_hex": hex::encode(RK),
            "nsec_hex": hex::encode(NSEC),
            "npub_hex": hex::encode(npub()),
            "auth_pubkey_hex": hex::encode(rk().escrow_auth().unwrap().public_x_only()),
            "escrow_enc_hex": hex::encode(rk().escrow_enc().as_slice()),
            "t_pub_hex": hex::encode(T_PUB),
            "link_code": LINK_CODE,
            "pqs_hex": hex::encode(pqs()),
            "pq_generation": PQ_GENERATION,
            "created_at": CREATED_AT,
            "rk_generation": GENERATION,
            "recovery": { "k": K, "n": N, "generation": GENERATION },
            "sync_vault_id": SYNC_VAULT,
            "vmk_hex": hex::encode([0x77u8; 32]),
            "lock_vault_id": LOCK_VAULT,
            "lock_vault_key_hex": hex::encode([0x99u8; 32]),
            "s3": {
                "endpoint": "https://s3.example.com",
                "region": "eu-central-1",
                "bucket": "notes",
                "prefix": "veydan",
                "access_key": "AKIAEXAMPLE",
                "secret_key": "s3-secret-of-the-user",
                "path_style": 1,
            },
        },
        "device_link": {
            "kdf": "argon2id 65536 KiB, t 3, p 1; password = the code, salt = sha256(t_pub)[..16]",
            "aad": "\"veydan-device-link/2\" || t_pub",
            "blob": "02 || nonce(24) || XChaCha20-Poly1305(key, nonce, aad, payload)",
            "account": link(LinkV2::Account(link_account()), NONCE_LINK_ACCOUNT),
            "account_bare": link(LinkV2::Account(link_bare()), NONCE_LINK_BARE),
            "confirm": link(LinkV2::Confirm(link_confirm()), NONCE_LINK_CONFIRM),
        },
        "link_offer": {
            "what": "The proof in the content of a code event (kind 30078) that names a one-time post-quantum key: mac = HMAC-SHA256(k_offer, t_pub || len(for) as one byte || for || kem_key), k_offer = HKDF-SHA256(ikm = the key of the device link (argon2id as above), salt absent, info = \"veydan-device-link/offer-mac/1\"). kem_key: the 1184 bytes of an ML-KEM-768 public key; here byte i = (7 i + 3) mod 251.",
            "info": "veydan-device-link/offer-mac/1",
            "kem_key_hex": hex::encode(offer_kem()),
            "account": hex::encode(devicelink::offer_mac(&code(), &T_PUB, &offer_kem(), devicelink::KIND_ACCOUNT).unwrap()),
            "confirm": hex::encode(devicelink::offer_mac(&code(), &T_PUB, &offer_kem(), devicelink::KIND_CONFIRM).unwrap()),
        },
        "escrow": {
            "kdf": "argon2id 65536 KiB, t 3, p 1; password = escrow_enc, salt as given",
            "aad": "\"veydan-escrow/2\" || auth_pub",
            "sealed": "02 || 00010000 00000003 00000001 || salt(16) || nonce(24) || XChaCha20-Poly1305(key, nonce, aad, plaintext)",
            "salt_hex": hex::encode(SALT),
            "with_pq": record(escrow_pq(), NONCE_ESCROW_PQ),
            "own_storage": record(escrow_own(), NONCE_ESCROW_OWN),
            "without_pq": record(escrow_no_pq(), NONCE_ESCROW_NO_PQ),
            "without_pq_by_account": record(escrow_no_pq_by_account(), NONCE_ESCROW_NO_PQ_BY_ACCOUNT),
        },
        "negative_note": "What a reader refuses, and how. target: link_payload = LinkV2::from_cbor, escrow_plaintext = EscrowV2::from_cbor, link_blob = devicelink::open_any_with, escrow_sealed = escrow::open_any; error is the reader's of both versions, v1_reader_error the one of the reader of version 1 (devicelink::open_with, escrow::open) on the same bytes. The sealed ones use argon2id 64 KiB, t 1, p 1 (the escrow writes it in its header, the link reader is given it), the code, T, the recovery key and the salt of the inputs, and the nonce 66…66.",
        "negative": negative,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
