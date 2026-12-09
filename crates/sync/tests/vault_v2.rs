// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The additions of task 5а (internal/cloud-recovery.md, section 14) over a
//! LocalDir vault: a manifest made under a chosen id, the wrap changed by a
//! holder of the key, the origin of a vault, a vault in a folder. None of
//! them changes a byte of the frozen format (platform-spec 9.5): the first
//! tests read what the new code writes with a reader written from the
//! frozen description, not with the crate's own.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use std::collections::BTreeMap;
use std::sync::Arc;
use veydan_sync::origin::{self, Origin, ORIGIN_KEY};
use veydan_sync::rooted::{catalogue_of, Rooted};
use veydan_sync::{Engine, Hlc, LocalDir, LocalState, Manifest, Op, Storage, SyncError, Vmk};
use zeroize::Zeroizing;

const V1: &str = "B2fw67HdFNJT2vAlkJ9Q19jFqc2F2V3iUZF4uCgnEnI=";
const V2: &str = "pass of the second kind, derived from the id of the vault";
const ID: &str = "000102030405060708090a0b0c0d0e0f";

fn storage(dir: &std::path::Path) -> Box<dyn Storage> {
    Box::new(LocalDir::new(dir))
}

fn op(id: &str, wall_ms: u64, device: &str, value: &str) -> Op {
    Op {
        entity_type: "note".into(),
        entity_id: id.into(),
        hlc: Hlc { wall_ms, counter: 0, device_id: device.into() },
        deleted: false,
        payload: serde_json::json!({ "v": value }),
    }
}

/// Every object of a storage with its bytes.
async fn everything(storage: &dyn Storage) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for key in storage.list("").await.unwrap() {
        let bytes = storage.get(&key).await.unwrap().unwrap();
        out.insert(key, bytes);
    }
    out
}

/// The manifest of version 1 as the frozen format describes it, read
/// without the crate: the exact set of fields, Argon2id with the stored
/// parameters, XChaCha20-Poly1305 with the AAD of the manifest. The master
/// key it wraps.
fn frozen_reader(json: &[u8], passphrase: &str) -> Option<[u8; 32]> {
    let v: serde_json::Value = serde_json::from_slice(json).unwrap();
    let keys = |v: &serde_json::Value| {
        let mut names = v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        names.sort();
        names
    };
    assert_eq!(keys(&v), ["kdf", "vault_id", "version", "wrapped_vmk"]);
    assert_eq!(keys(&v["kdf"]), ["algo", "m_cost_kib", "p_cost", "salt", "t_cost"]);
    assert_eq!(keys(&v["wrapped_vmk"]), ["ct", "nonce"]);
    assert_eq!(v["version"], 1);
    assert_eq!(v["kdf"]["algo"], "argon2id");
    let vault_id = v["vault_id"].as_str().unwrap();
    assert_eq!(vault_id.len(), 32);
    let salt = B64.decode(v["kdf"]["salt"].as_str().unwrap()).unwrap();
    assert_eq!(salt.len(), 16);
    let nonce = B64.decode(v["wrapped_vmk"]["nonce"].as_str().unwrap()).unwrap();
    assert_eq!(nonce.len(), 24);
    let ct = B64.decode(v["wrapped_vmk"]["ct"].as_str().unwrap()).unwrap();
    assert_eq!(ct.len(), 32 + 16);
    let params = Params::new(
        v["kdf"]["m_cost_kib"].as_u64().unwrap() as u32,
        v["kdf"]["t_cost"].as_u64().unwrap() as u32,
        v["kdf"]["p_cost"].as_u64().unwrap() as u32,
        Some(32),
    )
    .unwrap();
    let mut kek = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), &salt, &mut kek)
        .unwrap();
    let aad = format!("veydan-sync/manifest/v1|{vault_id}");
    XChaCha20Poly1305::new((&kek).into())
        .decrypt(XNonce::from_slice(&nonce), Payload { msg: &ct, aad: aad.as_bytes() })
        .ok()
        .map(|pt| pt.try_into().unwrap())
}

#[test]
fn a_manifest_made_under_a_chosen_id_is_the_frozen_manifest() {
    let (old, old_vmk) = Manifest::create(V1).unwrap();
    let (new, new_vmk) = Manifest::create_with_id(ID, V2).unwrap();
    assert_eq!(new.vault_id, ID);
    assert_eq!(new.version, old.version);

    // The frozen reader opens both, and each only with its passphrase.
    let (old_json, new_json) = (old.to_json().unwrap(), new.to_json().unwrap());
    assert_eq!(frozen_reader(&old_json, V1), Some(old_vmk.0));
    assert_eq!(frozen_reader(&new_json, V2), Some(new_vmk.0));
    assert_eq!(frozen_reader(&new_json, V1), None);

    // The same text but for the values: line for line the same names.
    let names = |json: &[u8]| {
        String::from_utf8(json.to_vec())
            .unwrap()
            .lines()
            .map(|l| l.split(':').next().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&old_json), names(&new_json));
    assert_eq!(old_json.len(), new_json.len());

    // The crate's own reader, unchanged, reads it as any manifest.
    let read = Manifest::from_json(&new_json).unwrap();
    assert_eq!(read.unlock(V2).unwrap().0, new_vmk.0);
    assert!(matches!(read.unlock(V1), Err(SyncError::WrongPassphrase)));
}

#[test]
fn an_id_of_another_form_is_refused() {
    for bad in ["", "0001", "000102030405060708090A0B0C0D0E0F", "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c", "zz0102030405060708090a0b0c0d0e0f"] {
        assert!(matches!(Manifest::create_with_id(bad, V2), Err(SyncError::Format(_))), "{bad:?}");
    }
    // The id `create` chooses is of the form `create_with_id` takes.
    let id = Manifest::new_vault_id();
    assert_eq!(Manifest::create_with_id(&id, V2).unwrap().0.vault_id, id);
}

#[tokio::test]
async fn a_vault_made_with_a_manifest_of_the_caller_is_a_vault_as_any() {
    let dir = tempfile::tempdir().unwrap();
    let (a, vmk) = Engine::create_with(storage(dir.path()), "dev-a", || Manifest::create_with_id(ID, V2)).await.unwrap();
    assert_eq!(a.vault_id(), ID);
    let mut state = LocalState::default();
    a.push(&mut state, vec![op("n1", 1, "dev-a", "one")]).await.unwrap();

    // Another device joins with the passphrase, by the engine as it was.
    let (b, joined) = Engine::open(storage(dir.path()), V2, "dev-b").await.unwrap();
    assert_eq!(joined.0, vmk.0);
    let mut b_state = LocalState::default();
    let pulled = b.pull(&mut b_state, |_, _, _| {}).await.unwrap();
    assert_eq!(pulled.ops.len(), 1);
    assert!(matches!(Engine::open(storage(dir.path()), V1, "dev-c").await, Err(SyncError::WrongPassphrase)));

    // Not over a vault, and not over a storage that holds something else.
    let again = Engine::create_with(storage(dir.path()), "dev-c", || Manifest::create_with_id(ID, V2)).await;
    assert!(matches!(again, Err(SyncError::VaultExists)));
    let other = tempfile::tempdir().unwrap();
    storage(other.path()).put("notes.txt", b"mine").await.unwrap();
    let foreign = Engine::create_with(storage(other.path()), "dev-c", || Manifest::create_with_id(ID, V2)).await;
    assert!(matches!(foreign, Err(SyncError::ForeignStorage)));
}

#[tokio::test]
async fn unlock_any_takes_the_first_passphrase_that_opens() {
    let (manifest, vmk) = Manifest::create(V1).unwrap();
    let pass = |s: &str| Zeroizing::new(s.to_string());
    let (at, got) = Engine::unlock_any(&manifest, vec![pass("no"), pass(V1), pass("never tried")]).await.unwrap();
    assert_eq!((at, got.0), (1, vmk.0));
    assert!(matches!(Engine::unlock_any(&manifest, vec![pass("no"), pass("nor this")]).await, Err(SyncError::WrongPassphrase)));
    assert!(matches!(Engine::unlock_any(&manifest, Vec::new()).await, Err(SyncError::WrongPassphrase)));
}

#[tokio::test]
async fn a_rewrap_changes_the_manifest_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let (a, vmk) = Engine::create(storage(dir.path()), V1, "dev-a").await.unwrap();
    let mut state = LocalState::default();
    a.push(&mut state, vec![op("n1", 1, "dev-a", "one")]).await.unwrap();
    let blob = a.put_blob(b"an attachment").await.unwrap();
    let before = everything(storage(dir.path()).as_ref()).await;

    a.rewrap_manifest(&vmk, V2).await.unwrap();

    let after = everything(storage(dir.path()).as_ref()).await;
    assert_eq!(before.keys().collect::<Vec<_>>(), after.keys().collect::<Vec<_>>());
    for (key, bytes) in &before {
        match key.as_str() {
            "manifest.json" => assert_ne!(bytes, &after[key]),
            _ => assert_eq!(bytes, &after[key], "{key}"),
        }
    }
    // The same vault, the same key, another passphrase; the frozen reader agrees.
    assert_eq!(frozen_reader(&after["manifest.json"], V2), Some(vmk.0));
    assert_eq!(frozen_reader(&after["manifest.json"], V1), None);
    let (manifest, bytes) = a.manifest().await.unwrap();
    assert_eq!(bytes, after["manifest.json"]);
    assert_eq!(manifest.vault_id, a.vault_id());
    assert!(matches!(Engine::open(storage(dir.path()), V1, "dev-b").await, Err(SyncError::WrongPassphrase)));
    let (b, joined) = Engine::open(storage(dir.path()), V2, "dev-b").await.unwrap();
    assert_eq!(joined.0, vmk.0);
    assert_eq!(b.get_blob(&blob).await.unwrap().unwrap(), b"an attachment");
    // The device that held the key goes on as if nothing happened.
    a.verify_manifest().await.unwrap();
    a.push(&mut state, vec![op("n2", 2, "dev-a", "two")]).await.unwrap();

    // Not the manifest of another vault.
    let other = tempfile::tempdir().unwrap();
    Engine::create(storage(other.path()), V1, "dev-x").await.unwrap();
    let stray = Engine::with_key(storage(other.path()), &vmk, a.vault_id(), "dev-a");
    assert!(matches!(stray.rewrap_manifest(&vmk, V2).await, Err(SyncError::VaultMismatch)));
    assert!(matches!(stray.manifest().await, Err(SyncError::VaultMismatch)));
}

#[tokio::test]
async fn the_origin_is_read_by_the_holders_of_the_key_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (a, vmk) = Engine::create(storage(dir.path()), V1, "dev-a").await.unwrap();
    // A vault no build that knows of origins touched has none, and reading
    // that writes nothing.
    let before = everything(storage(dir.path()).as_ref()).await;
    assert_eq!(a.read_origin().await.unwrap(), None);
    assert_eq!(before, everything(storage(dir.path()).as_ref()).await);

    let mut written = Origin::new(origin::kind::REWRAPPED, 1_796_400_000, 2);
    assert!(written.expose("escrow_shares", 1_796_400_100));
    assert!(!written.expose("escrow_shares", 1_796_400_200));
    a.write_origin(&written).await.unwrap();
    let b = Engine::with_key(storage(dir.path()), &vmk, a.vault_id(), "dev-b");
    let read = b.read_origin().await.unwrap().unwrap();
    assert_eq!(read, written);
    assert!(!read.is_newer());
    assert_eq!(read.exposed.len(), 1);
    assert_eq!(read.exposed[0].at, 1_796_400_100);

    // Only the origin was added, and the engine of before does not mind it.
    let after = everything(storage(dir.path()).as_ref()).await;
    assert_eq!(after.len(), before.len() + 1);
    assert!(after.contains_key(ORIGIN_KEY));
    a.verify_manifest().await.unwrap();
    let mut state = LocalState::default();
    a.push(&mut state, vec![op("n1", 1, "dev-a", "one")]).await.unwrap();
    let mut b_state = LocalState::default();
    assert_eq!(b.pull(&mut b_state, |_, _, _| {}).await.unwrap().ops.len(), 1);

    // Another key does not read it, and that is an error, not «none».
    let stranger = Engine::with_key(storage(dir.path()), &Vmk([9u8; 32]), a.vault_id(), "dev-c");
    assert!(stranger.read_origin().await.is_err());
    // Nor the same key under the id of another vault.
    let moved = Engine::with_key(storage(dir.path()), &vmk, "ffffffffffffffffffffffffffffffff", "dev-c");
    assert!(moved.read_origin().await.is_err());
}

#[tokio::test]
async fn an_origin_of_a_later_build_says_so_and_keeps_what_it_does_not_know() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _) = Engine::create(storage(dir.path()), V1, "dev-a").await.unwrap();
    let mut later = Origin::new(origin::kind::MOVED, 5, 3);
    later.v = 2;
    later.from = Some(origin::From { vault_id: "aa".repeat(16), ancestors: vec!["aa".repeat(16)], carried: [("dev-a".to_string(), 412)].into() });
    a.write_origin(&later).await.unwrap();
    let read = a.read_origin().await.unwrap().unwrap();
    assert!(read.is_newer());
    assert_eq!(read.from.unwrap().carried["dev-a"], 412);
    // The JSON of version 1 without the fields that have defaults.
    let bare: Origin = serde_json::from_str(r#"{"v":1,"kind":"born","at":7}"#).unwrap();
    assert_eq!(bare, Origin::new(origin::kind::BORN, 7, 0));
}

#[tokio::test]
async fn a_vault_in_a_catalogue_is_the_same_vault_under_longer_keys() {
    let dir = tempfile::tempdir().unwrap();
    let root: Arc<dyn Storage> = Arc::new(LocalDir::new(dir.path()));
    let catalogue = catalogue_of("0f0e0d0c0b0a09080706050403020100");
    let inside = || -> Box<dyn Storage> { Box::new(Rooted::new(root.clone(), &catalogue).unwrap()) };

    let (a, vmk) = Engine::create_with(inside(), "dev-a", || Manifest::create_with_id(ID, V2)).await.unwrap();
    let mut state = LocalState::default();
    a.push(&mut state, vec![op("n1", 1, "dev-a", "one")]).await.unwrap();
    let blob = a.put_blob(b"an attachment").await.unwrap();
    a.write_origin(&Origin::new(origin::kind::BORN, 1, 1)).await.unwrap();

    // Everything lies under the catalogue, by the names of the layout.
    let keys = root.list("").await.unwrap();
    assert!(!keys.is_empty());
    assert!(keys.iter().all(|k| k.starts_with(&format!("{catalogue}/"))), "{keys:?}");
    assert!(keys.contains(&format!("{catalogue}/manifest.json")));
    assert!(keys.contains(&format!("{catalogue}/origin.bin")));
    let listed = inside().list("").await.unwrap();
    assert!(listed.contains(&"manifest.json".to_string()));
    assert!(listed.iter().any(|k| k.starts_with("devices/dev-a/log/")));
    assert_eq!(inside().list("devices/").await.unwrap().len(), listed.iter().filter(|k| k.starts_with("devices/")).count());

    // The bytes of the manifest are those of a manifest at a root.
    let manifest = root.get(&format!("{catalogue}/manifest.json")).await.unwrap().unwrap();
    assert_eq!(frozen_reader(&manifest, V2), Some(vmk.0));

    // A second device joins there by the passphrase.
    let (b, _) = Engine::open(inside(), V2, "dev-b").await.unwrap();
    let mut b_state = LocalState::default();
    assert_eq!(b.pull(&mut b_state, |_, _, _| {}).await.unwrap().ops.len(), 1);
    assert_eq!(b.get_blob(&blob).await.unwrap().unwrap(), b"an attachment");
    assert_eq!(b.read_origin().await.unwrap().unwrap().kind, origin::kind::BORN);

    for bad in ["", "/v2", "v2/", "a//b", "..", "a/../b", "v2 x", "v2%2F"] {
        assert!(Rooted::new(root.clone(), bad).is_err(), "{bad:?}");
    }
}

/// A build that knows nothing of catalogues, given the id and the key of a
/// vault that lives in one (a device link, an escrow): at the root it finds
/// a manifest that is not its vault's and writes nothing.
#[tokio::test]
async fn an_old_build_writes_nothing_at_a_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let root: Arc<dyn Storage> = Arc::new(LocalDir::new(dir.path()));
    let p = "0f0e0d0c0b0a09080706050403020100";
    let inside: Box<dyn Storage> = Box::new(Rooted::new(root.clone(), &catalogue_of(p)).unwrap());
    let (engine, vmk) = Engine::create_with(inside, "dev-a", || Manifest::create_with_id(ID, V2)).await.unwrap();
    let mut state = LocalState::default();
    engine.push(&mut state, vec![op("n1", 1, "dev-a", "one")]).await.unwrap();
    // The pointer: a manifest of version 1 whose id names the catalogue
    // and whose wrap is under a passphrase nobody keeps.
    let (pointer, _) = Manifest::create_with_id(p, &hex::encode([7u8; 32])).unwrap();
    root.put("manifest.json", &pointer.to_json().unwrap()).await.unwrap();
    let before = everything(root.as_ref()).await;

    // With the id and the key: the cycle of the old build starts here.
    let old = Engine::with_key(storage(dir.path()), &vmk, ID, "dev-old");
    assert!(matches!(old.verify_manifest().await, Err(SyncError::VaultMismatch)));
    // By the identity: neither passphrase opens the pointer.
    for pass in [V1, V2] {
        assert!(matches!(Engine::open(storage(dir.path()), pass, "dev-old").await, Err(SyncError::WrongPassphrase)));
    }
    // And no vault is made over it.
    assert!(matches!(Engine::create(storage(dir.path()), V1, "dev-old").await, Err(SyncError::VaultExists)));
    assert_eq!(before, everything(root.as_ref()).await);

    // Nor over a catalogue whose pointer is gone.
    root.delete("manifest.json").await.unwrap();
    assert!(matches!(Engine::create(storage(dir.path()), V1, "dev-old").await, Err(SyncError::ForeignStorage)));
}

/// The fourth review of pq/recreate-fixes, m4: an origin opens to no more
/// than a fixed size, and was checked only when read — one grown past it
/// was written and never opened again. It is not written: the origin
/// there stays, and reads.
#[tokio::test]
async fn an_origin_that_would_not_open_again_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let storage = || -> Box<dyn Storage> { Box::new(LocalDir::new(dir.path())) };
    let (a, _vmk) = Engine::create_with(storage(), "dev-a", || Manifest::create_with_id(ID, V2)).await.unwrap();
    let mut origin = Origin::new(origin::kind::BORN, 1, 1);
    origin.escrow_over_seen(&"ab".repeat(32));
    a.write_origin(&origin).await.unwrap();

    let mut grown = origin.clone();
    for i in 0..1000 {
        grown.lift_escrow_over(&format!("{i:064}"), 1);
    }
    let refused = a.write_origin(&grown).await;
    assert!(matches!(refused, Err(SyncError::Format(_))), "{refused:?}");
    assert_eq!(a.read_origin().await.unwrap(), Some(origin), "the origin there stays");
}
