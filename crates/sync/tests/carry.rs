// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The carry of a vault into another under another key
//! (internal/cloud-recovery.md 14.3, 14.10): no record is lost, the old
//! vault is not touched, and a round that broke off anywhere is finished
//! by the next one.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use veydan_sync::carry::{self, kind, Book, Compare, Ledger, Name, NoLedger};
use veydan_sync::keys::MANIFEST_KEY;
use veydan_sync::log::fold_latest;
use veydan_sync::{
    CancelFlag, Engine, Hlc, LargeFileConfig, LargeFileRef, LocalDir, LocalState, Manifest, Names, Op, PathSink,
    PathSource, PeerHead, Storage, SyncError, Vmk,
};

const PASS: &str = "the passphrase of the old vault";
/// A string that looks like a name and is none: the key of a person.
const SOMEBODY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// The name of a blob a collection took long ago.
const GONE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn storage(dir: &Path) -> Box<dyn Storage> {
    Box::new(LocalDir::new(dir))
}

fn hlc(wall_ms: u64, device: &str) -> Hlc {
    Hlc { wall_ms, counter: 0, device_id: device.into() }
}

fn put(entity: &str, id: &str, wall_ms: u64, device: &str, payload: Value) -> Op {
    Op { entity_type: entity.into(), entity_id: id.into(), hlc: hlc(wall_ms, device), deleted: false, payload }
}

fn tomb(entity: &str, id: &str, wall_ms: u64, device: &str, payload: Value) -> Op {
    Op { entity_type: entity.into(), entity_id: id.into(), hlc: hlc(wall_ms, device), deleted: true, payload }
}

async fn everything(storage: &dyn Storage) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for key in storage.list("").await.unwrap() {
        out.insert(key.clone(), storage.get(&key).await.unwrap().unwrap());
    }
    out
}

fn small_chunks() -> LargeFileConfig {
    LargeFileConfig { chunk_size: veydan_sync::large_files::MIN_CHUNK_SIZE, ..LargeFileConfig::default() }
}

async fn upload(engine: &Engine, dir: &Path, name: &str, data: &[u8]) -> LargeFileRef {
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    let source = PathSource::new(&path).unwrap();
    engine.large_files(small_chunks()).unwrap().upload(&source, &|_| {}, &CancelFlag::default()).await.unwrap()
}

/// A file of three chunks, no two of them alike.
fn big_file() -> Vec<u8> {
    let size = 2 * 1024 * 1024 + 4096;
    (0..size).map(|i| ((i / (1024 * 1024)) as u8).wrapping_mul(31).wrapping_add((i % 7) as u8)).collect()
}

/// The old vault: two devices, rows of types a registry knows and of one
/// it does not, tombstones, blobs (one of them names two others), a large
/// file, a snapshot with files after it, the cards of the devices.
struct Old {
    dir: tempfile::TempDir,
    files: tempfile::TempDir,
    vmk: Vmk,
    vault_id: String,
    a: LocalState,
    b: LocalState,
    big: Vec<u8>,
}

impl Old {
    fn engine(&self, device: &str) -> Engine {
        Engine::with_key(storage(self.dir.path()), &self.vmk, &self.vault_id, device)
    }

    async fn new() -> Old {
        let (dir, files) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (a, vmk) = Engine::create(storage(dir.path()), PASS, "a").await.unwrap();
        let vault_id = a.vault_id().to_string();
        let b = Engine::with_key(storage(dir.path()), &vmk, &vault_id, "b");
        let before = a.put_blob(b"# One\n\nas it was before\n").await.unwrap();
        let body = a.put_blob(b"# One\n\nas it is\n").await.unwrap();
        let other = b.put_blob(b"# Three\n").await.unwrap();
        // A blob that names blobs, written with spaces a carry must keep.
        let index_text = format!("{{\n  \"pages\": [\"{body}\", \"{before}\"],\n  \"by\": \"{SOMEBODY}\"\n}}\n");
        let index = a.put_blob(index_text.as_bytes()).await.unwrap();
        let big = big_file();
        let lf = upload(&a, files.path(), "big.bin", &big).await;
        let (mut sa, mut sb) = (LocalState::default(), LocalState::default());
        a.push(
            &mut sa,
            vec![
                put("note", "n1", 10, "a", json!({ "blob": before, "parents": [] })),
                put("mystery", "m1", 11, "a", json!({ "index": index, "who": SOMEBODY, "n": 7 })),
                put("pass_entry", "p1", 12, "a", json!({ "title": "bank", "secret": "x" })),
            ],
        )
        .await
        .unwrap();
        a.push(
            &mut sa,
            vec![
                put("note", "n1", 20, "a", json!({ "blob": body, "parents": [before] })),
                put(
                    "note_attachment_v2",
                    "n1/big.bin",
                    21,
                    "a",
                    json!({ "note_id": "n1", "name": "big.bin", "size": big.len(), "lf": lf, "lf_refs": [lf.manifest_id] }),
                ),
                put("note", "n2", 22, "a", json!({ "blob": before, "parents": [] })),
            ],
        )
        .await
        .unwrap();
        a.compact(&sa).await.unwrap();
        a.push(
            &mut sa,
            vec![
                tomb("note", "n2", 30, "a", json!({ "parents": [GONE] })),
                tomb("pass_entry", "p9", 31, "a", json!({})),
            ],
        )
        .await
        .unwrap();
        b.push(&mut sb, vec![put("note", "n3", 15, "b", json!({ "blob": other, "parents": [] }))]).await.unwrap();
        b.push(
            &mut sb,
            vec![
                put("messenger_secret", "group-key", 25, "b", json!({ "value": "k" })),
                put("pass_entry", "p1", 26, "b", json!({ "title": "bank", "secret": "y" })),
            ],
        )
        .await
        .unwrap();
        a.publish_device_name("Laptop").await.unwrap();
        b.publish_device_name("Phone").await.unwrap();
        Old { dir, files, vmk, vault_id, a: sa, b: sb, big }
    }
}

/// A new vault made once: its manifest and its key, to be put into as
/// many folders as a test needs without deriving a key each time.
struct New {
    manifest: Vec<u8>,
    vault_id: String,
    vmk: Vmk,
}

impl New {
    fn made() -> New {
        let (manifest, vmk) = Manifest::create("the passphrase of the new vault").unwrap();
        New { manifest: manifest.to_json().unwrap(), vault_id: manifest.vault_id, vmk }
    }

    async fn at(&self, dir: &Path) -> Engine {
        let storage = storage(dir);
        storage.put(MANIFEST_KEY, &self.manifest).await.unwrap();
        self.over(storage)
    }

    fn over(&self, storage: Box<dyn Storage>) -> Engine {
        Engine::with_key(storage, &self.vmk, &self.vault_id, "carry")
    }
}

fn latest_by_row(ops: &[Op]) -> BTreeMap<(String, String), (String, bool, Value)> {
    ops.iter()
        .map(|op| ((op.entity_type.clone(), op.entity_id.clone()), (op.hlc.encode(), op.deleted, op.payload.clone())))
        .collect()
}

async fn no_tick(from: &Engine, to: &Engine, book: &mut Book) -> carry::Round {
    carry::round(from, to, book, &mut NoLedger, &mut |_| {}).await.unwrap()
}

#[tokio::test]
async fn carry_keeps_every_record() {
    let old = Old::new().await;
    let from = old.engine("a");
    let before = everything(from.storage()).await;
    let (new, dir) = (New::made(), tempfile::tempdir().unwrap());
    let to = new.at(dir.path()).await;
    let mut book = Book::default();
    let round = no_tick(&from, &to, &mut book).await;
    assert!(round.broken.is_empty() && round.unreadable.is_empty(), "{round:?}");
    assert_eq!(book.carried, BTreeMap::from([("a".to_string(), old.a.own_seq), ("b".to_string(), old.b.own_seq)]));

    // The old vault is what it was, to the byte.
    assert_eq!(everything(from.storage()).await, before);
    // Read from scratch, the new one is the old one under the new names.
    assert_eq!(carry::verify(&from, &to, &book, Compare::Same).await.unwrap(), Vec::<String>::new());
    let (theirs, ours) = (from.read_every_log().await.unwrap(), to.read_every_log().await.unwrap());
    assert!(theirs.broken.is_empty() && ours.broken.is_empty());
    assert_eq!(theirs.ops.len(), 8, "n1, n2, n3, m1, p1, p9, the attachment, the group key");
    let mut renamed = theirs.ops.clone();
    for op in &mut renamed {
        carry::rewrite(&mut op.payload, &book);
    }
    assert_eq!(latest_by_row(&renamed), latest_by_row(&ours.ops), "the time and the author of every op are kept");
    let row = |ops: &[Op], entity: &str, id: &str| {
        ops.iter().find(|op| op.entity_type == entity && op.entity_id == id).unwrap().clone()
    };

    // No name of the old vault is a name in the new one, and no object of
    // the new one lies under an old name.
    let keys = to.storage().list("").await.unwrap();
    for (was, name) in &book.names {
        assert_ne!(was, &name.new);
        assert!(!keys.iter().any(|k| k.contains(was.as_str())), "{was} is a key of the new vault");
    }
    let count = |k: &str| book.names.values().filter(|n| n.kind == k).count();
    assert_eq!((count(kind::BLOB), count(kind::CHUNK), count(kind::MANIFEST), count(kind::FILE)), (4, 3, 1, 1));

    // The note: its blob and the blob before it open under the new names.
    let note = row(&ours.ops, "note", "n1");
    let was = row(&theirs.ops, "note", "n1");
    assert_ne!(note.payload["blob"], was.payload["blob"]);
    let body = to.get_blob(note.payload["blob"].as_str().unwrap()).await.unwrap().unwrap();
    assert_eq!(body, b"# One\n\nas it is\n");
    assert_eq!(to.blob_name(&body), note.payload["blob"], "the name is the one the new vault gives these bytes");
    let parent = note.payload["parents"][0].as_str().unwrap();
    assert_eq!(to.get_blob(parent).await.unwrap().unwrap(), b"# One\n\nas it was before\n");
    // A tombstone goes over with what it names; a name of nothing stays.
    let gone = row(&ours.ops, "note", "n2");
    assert!(gone.deleted);
    assert_eq!(gone.payload["parents"], json!([GONE]));
    assert!(row(&ours.ops, "pass_entry", "p9").deleted);
    // A type no registry knows: its blob names two blobs, and they follow.
    let mystery = row(&ours.ops, "mystery", "m1");
    assert_eq!(mystery.payload["who"], SOMEBODY, "a key of a person is no name of an object");
    assert_eq!(mystery.payload["n"], 7);
    let index = to.get_blob(mystery.payload["index"].as_str().unwrap()).await.unwrap().unwrap();
    let index_was = from.get_blob(row(&theirs.ops, "mystery", "m1").payload["index"].as_str().unwrap()).await.unwrap().unwrap();
    assert_eq!(index.len(), index_was.len(), "only the names changed, not a byte around them");
    let parsed: Value = serde_json::from_slice(&index).unwrap();
    assert_eq!(parsed["pages"], json!([note.payload["blob"], parent]));
    assert_eq!(parsed["by"], SOMEBODY);
    // The large file downloads from the new vault by its new reference.
    let attachment = row(&ours.ops, "note_attachment_v2", "n1/big.bin");
    let lf: LargeFileRef = serde_json::from_value(attachment.payload["lf"].clone()).unwrap();
    assert_eq!(attachment.payload["lf_refs"], json!([lf.manifest_id]));
    let lf_was: LargeFileRef =
        serde_json::from_value(row(&theirs.ops, "note_attachment_v2", "n1/big.bin").payload["lf"].clone()).unwrap();
    assert_ne!((&lf.manifest_id, &lf.file_id), (&lf_was.manifest_id, &lf_was.file_id));
    assert_eq!(lf.size, lf_was.size);
    let dest = old.files.path().join("back.bin");
    to.large_files(small_chunks())
        .unwrap()
        .download(&lf, &PathSink::new(&dest), &|_| {}, &CancelFlag::default())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), old.big);

    // A device that has read nothing pulls the new vault as any vault.
    let fresh = Engine::with_key(storage(dir.path()), &new.vmk, &new.vault_id, "fresh");
    let mut state = LocalState::default();
    let pulled = fresh.pull(&mut state, |_, _, _| {}).await.unwrap();
    assert_eq!(pulled.errors, Vec::<(String, String)>::new());
    assert_eq!(latest_by_row(&fold_latest(pulled.ops)), latest_by_row(&ours.ops));
    assert_eq!(state.peers["a"].seq, old.a.own_seq);
    // The cards of the devices.
    let cards = to.list_device_cards().await.unwrap();
    assert_eq!(cards, [("a".to_string(), "Laptop".to_string()), ("b".to_string(), "Phone".to_string())]);
    // The devices go on where their logs end in the new vault.
    for (device, state) in [("a", &old.a), ("b", &old.b)] {
        let own = Engine::with_key(storage(dir.path()), &new.vmk, &new.vault_id, device);
        assert_eq!(own.own_log_status(0, "").await.unwrap().seq, state.own_seq, "{device}");
    }

    // A second round has nothing to do, and the table for the devices
    // that move holds the blobs, the manifest and the file, no chunk.
    assert_eq!(no_tick(&from, &to, &mut book).await.written, 0);
    let table = book.table(None);
    assert_eq!(table.names.len(), 6);
    assert_eq!(table.get(&lf_was.file_id), Some(lf.file_id.as_str()));
    // Under a table of the vault before the old one, an ancient name leads here.
    let earlier = Names { v: 1, names: BTreeMap::from([("ancient".to_string(), lf_was.manifest_id.clone())]) };
    assert_eq!(book.table(Some(&earlier)).get("ancient"), Some(lf.manifest_id.as_str()));
    to.write_names(&table).await.unwrap();
    assert_eq!(to.read_names().await.unwrap(), Some(table));
    assert_eq!(from.read_names().await.unwrap(), None);
}

/// A storage that dies: every write counts a step, and the write after
/// the last step allowed fails, as every one after it.
/// What the book counts once a round carried everything, told before the
/// round from the listings alone, for the count of a re-encryption while
/// its first round runs (row 228 of §11 of internal/pq-plan.md): a log
/// with files after its snapshot, one folded whole into it, blobs, a large
/// file.
#[tokio::test]
async fn the_estimate_is_what_the_book_counts_once_all_is_carried() {
    let old = Old::new().await;
    // Device b folds its log whole: only its snapshot is left.
    old.engine("b").compact(&old.b).await.unwrap();
    let from = old.engine("a");
    assert!(from.storage().list("devices/b/log/").await.unwrap().is_empty());
    let (new, dir) = (New::made(), tempfile::tempdir().unwrap());
    let to = new.at(dir.path()).await;
    let mut book = Book::default();
    let told = carry::estimate(&from, &book).await.unwrap();
    let round = no_tick(&from, &to, &mut book).await;
    assert!(round.broken.is_empty() && round.unreadable.is_empty(), "{round:?}");
    let counted =
        book.names.values().filter(|n| n.kind != kind::FILE).count() as u64 + book.carried.values().sum::<u64>();
    assert!(counted > 0);
    assert_eq!(told, counted);
    // Once all is carried, nothing more is told than the book holds.
    assert_eq!(carry::estimate(&from, &book).await.unwrap(), counted);
}

struct Dying {
    inner: LocalDir,
    steps: Arc<AtomicI64>,
}

fn step(steps: &AtomicI64) -> veydan_sync::Result<()> {
    if steps.fetch_sub(1, Ordering::SeqCst) <= 0 {
        return Err(SyncError::Storage("the device died".into()));
    }
    Ok(())
}

#[async_trait]
impl Storage for Dying {
    async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
        self.inner.get(key).await
    }
    async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
        step(&self.steps)?;
        self.inner.put(key, data).await
    }
    async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
        step(&self.steps)?;
        self.inner.delete(key).await
    }
    async fn exists(&self, key: &str) -> veydan_sync::Result<bool> {
        self.inner.exists(key).await
    }
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> veydan_sync::Result<bool> {
        step(&self.steps)?;
        self.inner.put_if_absent(key, data).await
    }
}

/// The book as the device keeps it: what it heard of before it died.
struct Kept {
    disk: Arc<Mutex<Book>>,
    steps: Arc<AtomicI64>,
}

#[async_trait]
impl Ledger for Kept {
    async fn name(&mut self, old: &str, name: &Name) -> veydan_sync::Result<()> {
        step(&self.steps)?;
        self.disk.lock().unwrap().names.insert(old.to_string(), name.clone());
        Ok(())
    }
    async fn carried(&mut self, device: &str, seq: u64) -> veydan_sync::Result<()> {
        step(&self.steps)?;
        self.disk.lock().unwrap().carried.insert(device.to_string(), seq);
        Ok(())
    }
    async fn left(&mut self, device: &str) -> veydan_sync::Result<()> {
        step(&self.steps)?;
        self.disk.lock().unwrap().left.insert(device.to_string());
        Ok(())
    }
}

/// The carry breaks off after every write into the new vault and after
/// every line of the book, one run per place; the next round, with the
/// book as the device kept it, ends with the same vault, and the old one
/// is whole each time.
#[tokio::test]
async fn carry_resumes_after_each_object() {
    let old = Old::new().await;
    let from = old.engine("a");
    let before = everything(from.storage()).await;
    let new = New::made();
    let mut allowed = 0;
    let mut finished = false;
    while !finished {
        let dir = tempfile::tempdir().unwrap();
        new.at(dir.path()).await;
        let steps = Arc::new(AtomicI64::new(allowed));
        let disk = Arc::new(Mutex::new(Book::default()));
        let dying = new.over(Box::new(Dying { inner: LocalDir::new(dir.path()), steps: steps.clone() }));
        let mut book = Book::default();
        let mut kept = Kept { disk: disk.clone(), steps: steps.clone() };
        match carry::round(&from, &dying, &mut book, &mut kept, &mut |_| {}).await {
            Ok(_) => finished = true,
            Err(e) => assert!(e.to_string().contains("the device died"), "after {allowed} steps: {e}"),
        }
        // The device starts again: the book is what reached the disk.
        let to = new.over(storage(dir.path()));
        let mut book = disk.lock().unwrap().clone();
        let round = no_tick(&from, &to, &mut book).await;
        assert!(round.broken.is_empty() && round.unreadable.is_empty(), "after {allowed} steps: {round:?}");
        let wrong = carry::verify(&from, &to, &book, Compare::Same).await.unwrap();
        assert_eq!(wrong, Vec::<String>::new(), "after {allowed} steps");
        assert_eq!(no_tick(&from, &to, &mut book).await.written, 0, "after {allowed} steps");
        assert_eq!(everything(from.storage()).await, before, "after {allowed} steps");
        allowed += 1;
    }
    assert!(allowed > 20, "the carry of this vault is {allowed} steps");
}

#[tokio::test]
async fn carry_mirrors_a_compaction_between_rounds() {
    let (dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, _) = Engine::create(storage(dir.path()), PASS, "a").await.unwrap();
    let new = New::made();
    let to = new.at(new_dir.path()).await;
    let mut state = LocalState::default();
    let note = |n: u64| put("note", &format!("n{}", n % 3), 10 * n, "a", json!({ "v": n }));
    for n in 1..=3 {
        a.push(&mut state, vec![note(n)]).await.unwrap();
    }
    let mut book = Book::default();
    no_tick(&a, &to, &mut book).await;
    assert_eq!(book.carried["a"], 3);
    // A device that has read the new vault so far.
    let reader = Engine::with_key(storage(new_dir.path()), &new.vmk, &new.vault_id, "reader");
    let mut read = LocalState::default();
    assert_eq!(reader.pull(&mut read, |_, _, _| {}).await.unwrap().ops.len(), 3);
    assert_eq!(read.peers["a"].seq, 3);

    // The log is folded where the carry stands: the snapshot names the
    // hash of file 3 of the old vault, which the new one never held.
    a.compact(&state).await.unwrap();
    a.push(&mut state, vec![note(4)]).await.unwrap();
    no_tick(&a, &to, &mut book).await;
    assert_eq!(carry::verify(&a, &to, &book, Compare::Same).await.unwrap(), Vec::<String>::new());
    let pulled = reader.pull(&mut read, |_, _, _| {}).await.unwrap();
    assert_eq!((pulled.errors.len(), pulled.ops.len(), read.peers["a"].seq), (0, 1, 4));

    // Folded past where the carry stands, with files after the snapshot:
    // files 5 and 6 were never carried, the snapshot stands for them.
    a.push(&mut state, vec![note(5)]).await.unwrap();
    a.push(&mut state, vec![note(6)]).await.unwrap();
    a.compact(&state).await.unwrap();
    a.push(&mut state, vec![note(7)]).await.unwrap();
    a.push(&mut state, vec![tomb("note", "n0", 80, "a", json!({}))]).await.unwrap();
    no_tick(&a, &to, &mut book).await;
    assert_eq!(book.carried["a"], 8);
    assert_eq!(carry::verify(&a, &to, &book, Compare::Same).await.unwrap(), Vec::<String>::new());
    let logs = to.storage().list("devices/a/log/").await.unwrap();
    assert_eq!(logs.len(), 2, "the files a snapshot covers are gone from the new vault too: {logs:?}");
    // The device that was reading goes on without a break, and one that
    // starts from nothing reads the same.
    let pulled = reader.pull(&mut read, |_, _, _| {}).await.unwrap();
    assert_eq!(pulled.errors, Vec::<(String, String)>::new());
    assert_eq!(read.peers["a"].seq, 8);
    let scratch = Engine::with_key(storage(new_dir.path()), &new.vmk, &new.vault_id, "scratch");
    let mut none = LocalState::default();
    let all = scratch.pull(&mut none, |_, _, _| {}).await.unwrap();
    assert_eq!(all.errors, Vec::<(String, String)>::new());
    assert_eq!(latest_by_row(&fold_latest(all.ops)), latest_by_row(&a.read_every_log().await.unwrap().ops));
    assert_eq!(none.peers["a"], PeerHead { seq: 8, hash: read.peers["a"].hash.clone() });
    // The device itself finds its log whole there.
    let own = Engine::with_key(storage(new_dir.path()), &new.vmk, &new.vault_id, "a");
    assert_eq!(own.own_log_status(0, "").await.unwrap().seq, 8);
}

#[tokio::test]
async fn a_broken_log_stops_the_round_before_a_write() {
    let old = Old::new().await;
    let from = old.engine("a");
    // File 2 of b's log is cut short.
    let key = "devices/b/log/00000002.bin";
    let bytes = from.storage().get(key).await.unwrap().unwrap();
    from.storage().put(key, &bytes[..bytes.len() / 2]).await.unwrap();
    let (new, dir) = (New::made(), tempfile::tempdir().unwrap());
    let to = new.at(dir.path()).await;
    let mut book = Book::default();
    let round = no_tick(&from, &to, &mut book).await;
    assert_eq!(round.broken.len(), 1);
    assert_eq!(round.broken[0].0, "b");
    assert_eq!(round.written, 0);
    assert_eq!(book, Book::default());
    assert_eq!(to.storage().list("").await.unwrap(), [MANIFEST_KEY]);
}

/// After the switch a device goes on with its log in the new vault. A
/// file it wrote to the old vault meanwhile is not carried over its own:
/// the device publishes those rows again itself.
#[tokio::test]
async fn a_device_that_goes_on_itself_is_left_alone() {
    let (dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, vmk) = Engine::create(storage(dir.path()), PASS, "a").await.unwrap();
    let b = Engine::with_key(storage(dir.path()), &vmk, a.vault_id(), "b");
    let new = New::made();
    let to = new.at(new_dir.path()).await;
    let (mut sa, mut sb) = (LocalState::default(), LocalState::default());
    a.push(&mut sa, vec![put("note", "n1", 10, "a", json!({ "v": 1 }))]).await.unwrap();
    b.push(&mut sb, vec![put("note", "n2", 11, "b", json!({ "v": 1 }))]).await.unwrap();
    let mut book = Book::default();
    no_tick(&a, &to, &mut book).await;
    // Both write a file to the old vault after the last round (a tail).
    a.push(&mut sa, vec![put("note", "n1", 20, "a", json!({ "v": 2 }))]).await.unwrap();
    b.push(&mut sb, vec![put("note", "n2", 21, "b", json!({ "v": 2 }))]).await.unwrap();
    // `a` has moved: it goes on in the new vault from where its log ends there.
    let moved = Engine::with_key(storage(new_dir.path()), &new.vmk, &new.vault_id, "a");
    let status = moved.own_log_status(0, "").await.unwrap();
    let mut there = LocalState { own_seq: status.seq, own_head_hash: status.head_hash, ..LocalState::default() };
    moved.push(&mut there, vec![put("note", "n9", 30, "a", json!({ "v": 9 }))]).await.unwrap();
    let own = to.storage().get("devices/a/log/00000002.bin").await.unwrap();

    let round = no_tick(&a, &to, &mut book).await;
    assert!(round.broken.is_empty());
    assert!(book.left.contains("a") && !book.left.contains("b"));
    assert_eq!(to.storage().get("devices/a/log/00000002.bin").await.unwrap(), own, "the device's own file stays");
    assert_eq!(book.carried, BTreeMap::from([("a".to_string(), 1), ("b".to_string(), 2)]), "the tail of b went over");
    // Until `a` publishes the row again the new vault is older in it, and
    // the check before the old vault is deleted says so.
    let wrong = carry::verify(&a, &to, &book, Compare::NotOlder).await.unwrap();
    assert_eq!(wrong, ["note/n1 is older in the new vault"]);
    moved.push(&mut there, vec![put("note", "n1", 40, "a", json!({ "v": 2 }))]).await.unwrap();
    assert_eq!(carry::verify(&a, &to, &book, Compare::NotOlder).await.unwrap(), Vec::<String>::new());
    // A later round does not touch its log again.
    a.push(&mut sa, vec![put("note", "n1", 50, "a", json!({ "v": 3 }))]).await.unwrap();
    assert_eq!(no_tick(&a, &to, &mut book).await.written, 0);
}

/// After the switch a device compacts its log in the old vault, moves and
/// goes on in the new one; a round of the tail then leaves its log alone:
/// no snapshot of the old vault over its files, no file of it deleted, and
/// the new vault reads whole with every op it wrote there (third review,
/// D2).
#[tokio::test]
async fn a_tail_leaves_the_log_of_a_device_that_moved_whole() {
    let (dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (y, vmk) = Engine::create(storage(dir.path()), PASS, "y").await.unwrap();
    let x = Engine::with_key(storage(dir.path()), &vmk, y.vault_id(), "x");
    let new = New::made();
    let to = new.at(new_dir.path()).await;
    let (mut sy, mut sx) = (LocalState::default(), LocalState::default());
    for n in 1..=3 {
        y.push(&mut sy, vec![put("note", &format!("y{n}"), 10 * n, "y", json!({ "v": n }))]).await.unwrap();
    }
    x.push(&mut sx, vec![put("note", "x1", 5, "x", json!({ "v": 1 }))]).await.unwrap();
    let mut book = Book::default();
    no_tick(&y, &to, &mut book).await;
    assert_eq!(book.carried["y"], 3);

    // Around the switch: two more files in the old vault, then a compaction
    // there to snapshot 5.
    y.push(&mut sy, vec![put("note", "y4", 40, "y", json!({ "v": 4 }))]).await.unwrap();
    y.push(&mut sy, vec![put("note", "y5", 50, "y", json!({ "v": 5 }))]).await.unwrap();
    y.compact(&sy).await.unwrap();
    // It moves: its log goes on in the new vault where the carry left it,
    // with the rows the new vault lacks published again and a new one.
    let moved = Engine::with_key(storage(new_dir.path()), &new.vmk, &new.vault_id, "y");
    let status = moved.own_log_status(0, "").await.unwrap();
    assert_eq!(status.seq, 3);
    let mut there = LocalState { own_seq: status.seq, own_head_hash: status.head_hash, ..LocalState::default() };
    moved.push(&mut there, vec![put("note", "y4", 40, "y", json!({ "v": 4 }))]).await.unwrap();
    moved.push(&mut there, vec![put("note", "y5", 50, "y", json!({ "v": 5 }))]).await.unwrap();
    moved.push(&mut there, vec![put("note", "y6", 60, "y", json!({ "v": 6 }))]).await.unwrap();
    let before: BTreeMap<String, Vec<u8>> = everything(to.storage())
        .await
        .into_iter()
        .filter(|(k, _)| k.starts_with("devices/y/"))
        .collect();
    // The other device wrote to the old vault after the last round too.
    x.push(&mut sx, vec![put("note", "x1", 55, "x", json!({ "v": 2 }))]).await.unwrap();

    let round = carry::tail(&y, &to, &mut book, &mut NoLedger, &mut |_| {}).await.unwrap();
    assert!(round.broken.is_empty());
    assert!(book.left.contains("y"), "the device that moved is left to itself");
    let after: BTreeMap<String, Vec<u8>> =
        everything(to.storage()).await.into_iter().filter(|(k, _)| k.starts_with("devices/y/")).collect();
    assert_eq!(after, before, "nothing of its log in the new vault was written over or deleted");
    assert_eq!(book.carried["x"], 2, "the tail of the other device went over");
    let scratch = Engine::with_key(storage(new_dir.path()), &new.vmk, &new.vault_id, "scratch");
    let read = scratch.read_every_log().await.unwrap();
    assert!(read.broken.is_empty(), "{:?}", read.broken);
    let latest = latest_by_row(&read.ops);
    for n in 1..=6u64 {
        let row = ("note".to_string(), format!("y{n}"));
        assert_eq!(latest.get(&row).map(|(_, _, v)| v.clone()), Some(json!({ "v": n })), "y{n}");
    }
    assert_eq!(latest[&("note".to_string(), "x1".to_string())].2, json!({ "v": 2 }));
}

/// A device left by the tail (D2) that never moves: its rows past what was
/// carried live only in the old vault, and the check before the deletion
/// does not agree for good. Before a deletion they are carried into a log
/// of a new id, with their own clocks; nothing is lost and the check
/// agrees (fourth review, finding 6).
#[tokio::test]
async fn the_rows_of_a_device_left_that_never_moves_are_carried_before_a_deletion() {
    let (dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (y, vmk) = Engine::create(storage(dir.path()), PASS, "y").await.unwrap();
    let x = Engine::with_key(storage(dir.path()), &vmk, y.vault_id(), "x");
    let new = New::made();
    let to = new.at(new_dir.path()).await;
    let (mut sy, mut sx) = (LocalState::default(), LocalState::default());
    for n in 1..=3 {
        y.push(&mut sy, vec![put("note", &format!("y{n}"), 10 * n, "y", json!({ "v": n }))]).await.unwrap();
    }
    x.push(&mut sx, vec![put("note", "x1", 5, "x", json!({ "v": 1 }))]).await.unwrap();
    y.publish_device_name("Pixel of y").await.unwrap();
    let mut book = Book::default();
    no_tick(&y, &to, &mut book).await;
    // After the last round: two more files, a compaction, and the device
    // never moves.
    y.push(&mut sy, vec![put("note", "y2", 40, "y", json!({ "v": 22 }))]).await.unwrap();
    y.push(&mut sy, vec![put("note", "y4", 50, "y", json!({ "v": 4 }))]).await.unwrap();
    y.compact(&sy).await.unwrap();
    carry::tail(&y, &to, &mut book, &mut NoLedger, &mut |_| {}).await.unwrap();
    assert!(book.left.contains("y"));
    let wrong = carry::verify(&y, &to, &book, carry::Compare::NotOlder).await.unwrap();
    assert!(!wrong.is_empty(), "the check does not agree while the rows are only in the old vault");
    // A tail again changes nothing: the device stays left.
    carry::tail(&y, &to, &mut book, &mut NoLedger, &mut |_| {}).await.unwrap();
    assert!(!carry::verify(&y, &to, &book, carry::Compare::NotOlder).await.unwrap().is_empty());

    let carrier = carry::carry_left(&y, &to, &book).await.unwrap().expect("rows were lacking");
    assert!(carrier != "y" && carrier != "x");
    // The list of devices says whose rows these are, not a random id
    // (fifth review, I).
    assert_eq!(to.read_device_name(&carrier).await.unwrap().as_deref(), Some("Pixel of y"));
    // Its id says it is carried: no device stands behind it, and it has
    // no device card.
    assert!(carrier.starts_with(carry::CARRIED_PREFIX), "{carrier}");
    assert_eq!(to.read_device_card(&carrier).await.unwrap(), None);
    let wrong = carry::verify(&y, &to, &book, carry::Compare::NotOlder).await.unwrap();
    assert!(wrong.is_empty(), "{wrong:?}");
    let scratch = Engine::with_key(storage(new_dir.path()), &new.vmk, &new.vault_id, "scratch");
    let latest = latest_by_row(&scratch.read_every_log().await.unwrap().ops);
    assert_eq!(latest[&("note".to_string(), "y2".to_string())].2, json!({ "v": 22 }));
    assert_eq!(latest[&("note".to_string(), "y4".to_string())].2, json!({ "v": 4 }));
    // Nothing more is lacking: no second log.
    assert_eq!(carry::carry_left(&y, &to, &book).await.unwrap(), None);
}

/// A row a device left wrote after the last round may name an object of
/// the old vault that was never carried: the carry refuses it rather than
/// write a row of the new vault that names what is not there — the check
/// does not look at names the book does not know (fifth review, H).
#[tokio::test]
async fn the_rows_left_are_not_carried_when_they_name_what_was_not() {
    let (dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (y, _vmk) = Engine::create(storage(dir.path()), PASS, "y").await.unwrap();
    let new = New::made();
    let to = new.at(new_dir.path()).await;
    let mut sy = LocalState::default();
    y.push(&mut sy, vec![put("note", "y1", 10, "y", json!({ "v": 1 }))]).await.unwrap();
    let mut book = Book::default();
    no_tick(&y, &to, &mut book).await;
    y.push(&mut sy, vec![put("note", "y1", 20, "y", json!({ "v": 2 }))]).await.unwrap();
    y.compact(&sy).await.unwrap();
    carry::tail(&y, &to, &mut book, &mut NoLedger, &mut |_| {}).await.unwrap();
    assert!(book.left.contains("y"));
    // Left: a blob and the row that names it, after the tail.
    let late = y.put_blob(b"# written after the tail\n").await.unwrap();
    y.push(&mut sy, vec![put("note", "y2", 30, "y", json!({ "blob": late, "parents": [] }))]).await.unwrap();
    let before = to.storage().list("devices/").await.unwrap();
    assert!(carry::carry_left(&y, &to, &book).await.is_err(), "names a blob of the old vault not carried");
    assert_eq!(to.storage().list("devices/").await.unwrap(), before, "nothing written");
}

/// A blob the carry took may be gone from the new vault when a left row
/// names it: the collector of the new vault took it as named by nobody
/// after its day of grace, the rows that name it being only in the old
/// vault. The carry of the rows left puts it there again before the row
/// (seventh review, F8).
#[tokio::test]
async fn the_rows_left_bring_back_what_they_name_and_the_new_vault_lost() {
    let (dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (y, _vmk) = Engine::create(storage(dir.path()), PASS, "y").await.unwrap();
    let new = New::made();
    let to = new.at(new_dir.path()).await;
    let mut sy = LocalState::default();
    let early = y.put_blob(b"# carried by the rounds\n").await.unwrap();
    y.push(&mut sy, vec![put("note", "y1", 10, "y", json!({ "v": 1 }))]).await.unwrap();
    let mut book = Book::default();
    no_tick(&y, &to, &mut book).await;
    let carried = book.names.get(&early).expect("booked").new.clone();
    y.push(&mut sy, vec![put("note", "y1", 20, "y", json!({ "v": 2 }))]).await.unwrap();
    y.compact(&sy).await.unwrap();
    carry::tail(&y, &to, &mut book, &mut NoLedger, &mut |_| {}).await.unwrap();
    assert!(book.left.contains("y"));
    // The new vault lost the blob; a row left names it.
    to.delete_blob(&carried).await.unwrap();
    y.push(&mut sy, vec![put("note", "y2", 30, "y", json!({ "blob": early, "parents": [] }))]).await.unwrap();
    carry::carry_left(&y, &to, &book).await.expect("not refused").expect("rows were lacking");
    assert!(to.list_blobs().await.unwrap().contains(&carried), "the blob is there again");
    let wrong = carry::verify(&y, &to, &book, carry::Compare::NotOlder).await.unwrap();
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// A row left may name a blob of the old vault that does not open there
/// (cut short): no round could carry it and no reader of the old vault
/// reads it. Refusing that row kept the old vault for good; the row goes
/// as the old vault holds it, and a blob that opens and was not carried is
/// still refused (sixth review, 5).
#[tokio::test]
async fn the_rows_left_go_when_what_they_name_never_opened() {
    let (dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (y, _vmk) = Engine::create(storage(dir.path()), PASS, "y").await.unwrap();
    let new = New::made();
    let to = new.at(new_dir.path()).await;
    let mut sy = LocalState::default();
    y.push(&mut sy, vec![put("note", "y1", 10, "y", json!({ "v": 1 }))]).await.unwrap();
    // A blob cut short in the old vault: the rounds find it unreadable.
    let cut = y.put_blob(b"# cut short in the old vault\n").await.unwrap();
    let key = y.storage().list("").await.unwrap().into_iter().find(|k| k.ends_with(&cut)).expect("the blob");
    y.storage().put(&key, b"cut short").await.unwrap();
    let mut book = Book::default();
    no_tick(&y, &to, &mut book).await;
    assert!(!book.names.contains_key(&cut), "never carried");
    y.push(&mut sy, vec![put("note", "y1", 20, "y", json!({ "v": 2 }))]).await.unwrap();
    y.compact(&sy).await.unwrap();
    carry::tail(&y, &to, &mut book, &mut NoLedger, &mut |_| {}).await.unwrap();
    assert!(book.left.contains("y"));
    // Left: a row that names the blob that never opened.
    y.push(&mut sy, vec![put("note", "y2", 30, "y", json!({ "blob": cut, "parents": [] }))]).await.unwrap();
    let carrier = carry::carry_left(&y, &to, &book).await.expect("not refused").expect("rows were lacking");
    let scratch = Engine::with_key(storage(new_dir.path()), &new.vmk, &new.vault_id, "scratch");
    let latest = latest_by_row(&scratch.read_every_log().await.unwrap().ops);
    assert_eq!(latest[&("note".to_string(), "y2".to_string())].2, json!({ "blob": cut, "parents": [] }), "{carrier}");
}

/// The card of a device (`card.bin`, platform-spec 9.8) goes into the new
/// vault as it is, with its own `at` (QA 2026-12-10, R4-3: a device not
/// seen since the move was «unknown» there). A round again writes nothing;
/// after the switch a card the device wrote there itself stays, and a
/// later one of the old vault goes over an earlier one. The engines read
/// nothing of it: a device whose only object is a card is a device with
/// no log.
#[tokio::test]
async fn a_carry_copies_the_card_of_a_device_as_it_is_and_the_engines_skip_it() {
    let old = Old::new().await;
    let from = old.engine("a");
    let card = veydan_sync::DeviceCard::new(Some(2), 2, 100, "space 5.3.0", Vec::new());
    from.write_device_card(&card).await.unwrap();
    let lone = veydan_sync::DeviceCard::new(None, 2, 100, "", Vec::new());
    old.engine("c").write_device_card(&lone).await.unwrap();
    assert_eq!(from.read_device_card("a").await.unwrap(), Some(card.clone()));
    let read = from.read_every_log().await.unwrap();
    assert!(read.broken.is_empty(), "{:?}", read.broken);
    assert_eq!(read.ops.len(), 8, "a card is no op");
    let mut state = LocalState::default();
    let pulled = old.engine("fresh").pull(&mut state, |_, _, _| {}).await.unwrap();
    assert_eq!(pulled.errors, Vec::<(String, String)>::new());

    let (new, dir) = (New::made(), tempfile::tempdir().unwrap());
    let to = new.at(dir.path()).await;
    let mut book = Book::default();
    no_tick(&from, &to, &mut book).await;
    let cards = || async {
        let mut cards =
            to.storage().list("devices/").await.unwrap().into_iter().filter(|k| veydan_sync::card::is_card_key(k)).collect::<Vec<_>>();
        cards.sort();
        cards
    };
    assert_eq!(cards().await, ["devices/a/card.bin", "devices/c/card.bin"], "every card is carried");
    assert_eq!(to.read_device_card("a").await.unwrap(), Some(card.clone()), "as it was, its `at` too");
    assert_eq!(to.read_device_card("c").await.unwrap(), Some(lone.clone()));
    let sealed = to.storage().get("devices/a/card.bin").await.unwrap();
    no_tick(&from, &to, &mut book).await;
    assert_eq!(to.storage().get("devices/a/card.bin").await.unwrap(), sealed, "a round again writes nothing");
    assert_eq!(carry::verify(&from, &to, &book, Compare::Same).await.unwrap(), Vec::<String>::new());

    // After the switch: `a` moved and wrote its card there; `c` wrote a
    // later one into the old vault before it moved.
    let moved = Engine::with_key(storage(dir.path()), &new.vmk, &new.vault_id, "a");
    let own = veydan_sync::DeviceCard::new(Some(3), 3, 200, "space 5.3.1", Vec::new());
    moved.write_device_card(&own).await.unwrap();
    from.write_device_card(&veydan_sync::DeviceCard::new(Some(2), 2, 150, "space 5.3.0", Vec::new())).await.unwrap();
    let later = veydan_sync::DeviceCard::new(Some(2), 2, 300, "", Vec::new());
    old.engine("c").write_device_card(&later).await.unwrap();
    carry::tail(&from, &to, &mut book, &mut NoLedger, &mut |_| {}).await.unwrap();
    assert_eq!(to.read_device_card("a").await.unwrap(), Some(own), "the card of a device that moved stays");
    assert_eq!(to.read_device_card("c").await.unwrap(), Some(later), "a later card of the old vault goes over");
}

/// The notes of the escrows a device left (`devices/<id>/escrow/<sha>.bin`)
/// go into the new vault as they are, so that a device that moves before
/// the others knows there what another device with the same words wrote
/// before the switch (QA 2026-12-10, R4-1). Before the switch the new
/// vault holds the notes the old one holds, no more; after it a note is
/// only added, and one the device wrote there itself stays.
#[tokio::test]
async fn a_carry_copies_the_notes_of_the_escrows_as_they_are() {
    const ONE: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const TWO: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const THREE: &str = "3333333333333333333333333333333333333333333333333333333333333333";
    let old = Old::new().await;
    let from = old.engine("a");
    from.write_escrow_note(ONE, b"the first").await.unwrap();
    let (new, dir) = (New::made(), tempfile::tempdir().unwrap());
    let to = new.at(dir.path()).await;
    let mut book = Book::default();
    no_tick(&from, &to, &mut book).await;
    let reader = Engine::with_key(storage(dir.path()), &new.vmk, &new.vault_id, "b");
    assert_eq!(reader.read_escrow_note(ONE).await.unwrap().as_deref(), Some(&b"the first"[..]), "sealed for the new vault");
    let sealed = to.storage().get(&veydan_sync::escrow_note::escrow_note_key("a", ONE)).await.unwrap();
    no_tick(&from, &to, &mut book).await;
    assert_eq!(to.storage().get(&veydan_sync::escrow_note::escrow_note_key("a", ONE)).await.unwrap(), sealed, "a round again writes nothing");
    // The device writes again before the switch and keeps one note.
    from.write_escrow_note(TWO, b"the second").await.unwrap();
    from.clear_escrow_notes(Some(TWO)).await.unwrap();
    no_tick(&from, &to, &mut book).await;
    assert_eq!(reader.read_escrow_note(ONE).await.unwrap(), None);
    assert_eq!(reader.read_escrow_note(TWO).await.unwrap().as_deref(), Some(&b"the second"[..]));
    assert_eq!(carry::verify(&from, &to, &book, Compare::Same).await.unwrap(), Vec::<String>::new());

    // After the switch: the device moved and wrote its own note there; the
    // old vault still shows another of before.
    let moved = Engine::with_key(storage(dir.path()), &new.vmk, &new.vault_id, "a");
    moved.write_escrow_note(THREE, b"in the new vault").await.unwrap();
    from.write_escrow_note(ONE, b"the first again").await.unwrap();
    carry::tail(&from, &to, &mut book, &mut NoLedger, &mut |_| {}).await.unwrap();
    assert_eq!(reader.read_escrow_note(THREE).await.unwrap().as_deref(), Some(&b"in the new vault"[..]), "its own stays");
    assert_eq!(reader.read_escrow_note(ONE).await.unwrap().as_deref(), Some(&b"the first again"[..]), "added");
}

/// A storage whose server dates every write by its clock, as Veydan Cloud
/// does (`list_dated`); the clock is shared by the old vault and the new.
struct Dated {
    inner: LocalDir,
    times: Arc<Mutex<BTreeMap<String, u64>>>,
    clock: Arc<AtomicI64>,
}

impl Dated {
    fn at(&self, key: &str) -> u64 {
        self.times.lock().unwrap()[key]
    }
}

#[async_trait]
impl Storage for Dated {
    async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn list_dated(&self, prefix: &str) -> veydan_sync::Result<Option<Vec<(String, u64)>>> {
        let times = self.times.lock().unwrap().clone();
        let keys = self.inner.list(prefix).await?;
        Ok(Some(keys.into_iter().map(|k| { let at = times[&k]; (k, at) }).collect()))
    }
    async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
        self.inner.get(key).await
    }
    async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
        let at = self.clock.fetch_add(1, Ordering::SeqCst) as u64;
        self.times.lock().unwrap().insert(key.to_string(), at);
        self.inner.put(key, data).await
    }
    async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
        self.times.lock().unwrap().remove(key);
        self.inner.delete(key).await
    }
}

/// The carry writes every object of a device anew, and a storage dates
/// each by the carry: the new vault said every device last wrote at the
/// move (QA 2026-12-10, R4-3). The mark of the carry keeps when each
/// device last wrote in the old vault, a round again or a tail with
/// nothing of a device does not move it, a device that wrote in the old
/// vault since goes over with its new time, and a device that moved and
/// writes there itself has its own time.
#[tokio::test]
async fn a_carry_keeps_when_each_device_last_wrote_and_its_card() {
    let clock = Arc::new(AtomicI64::new(1_000));
    let dated = |dir: &Path, times: &Arc<Mutex<BTreeMap<String, u64>>>| -> Box<dyn Storage> {
        Box::new(Dated { inner: LocalDir::new(dir), times: times.clone(), clock: clock.clone() })
    };
    let (old_dir, new_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (old_times, new_times) = (Arc::new(Mutex::new(BTreeMap::new())), Arc::new(Mutex::new(BTreeMap::new())));
    let (a, vmk) = Engine::create(dated(old_dir.path(), &old_times), PASS, "a").await.unwrap();
    let old = |device: &str| Engine::with_key(dated(old_dir.path(), &old_times), &vmk, a.vault_id(), device);
    // An old phone: its log, its name, its card, and then nothing for long.
    let phone = old("phone");
    let mut sp = LocalState::default();
    phone.push(&mut sp, vec![put("note", "p1", 10, "phone", json!({ "v": 1 }))]).await.unwrap();
    phone.publish_device_name("Old phone").await.unwrap();
    let card = veydan_sync::DeviceCard::new(None, 2, 100, "space 5.2.0", Vec::new());
    phone.write_device_card(&card).await.unwrap();
    let phone_last = old_times.lock().unwrap().iter().filter(|(k, _)| k.starts_with("devices/phone/")).map(|(_, at)| *at).max().unwrap();
    // A laptop that writes on.
    clock.store(5_000, Ordering::SeqCst);
    let mut sa = LocalState::default();
    a.push(&mut sa, vec![put("note", "a1", 20, "a", json!({ "v": 1 }))]).await.unwrap();
    a.publish_device_name("Laptop").await.unwrap();
    let laptop_last = clock.load(Ordering::SeqCst) as u64 - 1;

    // The carry, much later.
    clock.store(100_000, Ordering::SeqCst);
    let new = New::made();
    let manifest = dated(new_dir.path(), &new_times);
    manifest.put(MANIFEST_KEY, &new.manifest).await.unwrap();
    let to = new.over(dated(new_dir.path(), &new_times));
    let mut book = Book::default();
    no_tick(&a, &to, &mut book).await;
    assert!(new_times.lock().unwrap()["devices/phone/log/00000001.bin"] >= 100_000, "the carry wrote it now");
    let expected = BTreeMap::from([("a".to_string(), laptop_last), ("phone".to_string(), phone_last)]);
    assert_eq!(carry::written_in(&to).await.unwrap(), Some(expected.clone()), "as in the old vault");
    assert_eq!(carry::written_in(&a).await.unwrap(), Some(expected.clone()));
    assert_eq!(to.read_device_card("phone").await.unwrap(), Some(card.clone()), "and its card");
    assert_eq!(to.read_device_name("phone").await.unwrap().as_deref(), Some("Old phone"));
    // A round again writes no mark.
    let mark = Dated { inner: LocalDir::new(new_dir.path()), times: new_times.clone(), clock: clock.clone() };
    let marked = mark.at("devices/phone/written.bin");
    no_tick(&a, &to, &mut book).await;
    assert_eq!(mark.at("devices/phone/written.bin"), marked);
    assert_eq!(carry::written_in(&to).await.unwrap(), Some(expected));

    // The switch. The laptop moves and writes there itself; the phone
    // wakes up in the old vault and writes once more before it moves.
    clock.store(200_000, Ordering::SeqCst);
    let moved = Engine::with_key(dated(new_dir.path(), &new_times), &new.vmk, &new.vault_id, "a");
    let status = moved.own_log_status(0, "").await.unwrap();
    let mut there = LocalState { own_seq: status.seq, own_head_hash: status.head_hash, ..LocalState::default() };
    moved.push(&mut there, vec![put("note", "a1", 30, "a", json!({ "v": 2 }))]).await.unwrap();
    let laptop_now = mark.at(&format!("devices/a/log/{:08}.bin", there.own_seq));
    clock.store(300_000, Ordering::SeqCst);
    phone.push(&mut sp, vec![put("note", "p1", 40, "phone", json!({ "v": 2 }))]).await.unwrap();
    let phone_now = old_times.lock().unwrap()["devices/phone/log/00000002.bin"];
    clock.store(400_000, Ordering::SeqCst);
    carry::tail(&a, &to, &mut book, &mut NoLedger, &mut |_| {}).await.unwrap();
    let last = carry::written_in(&to).await.unwrap().unwrap();
    assert_eq!(last["a"], laptop_now, "its own write in the new vault");
    assert_eq!(last["phone"], phone_now, "its last write in the old vault, carried by the tail");
    assert!(mark.at("devices/phone/written.bin") >= 400_000);
    // Without the marks every device of the new vault wrote at the carry.
    let plain = to.storage().list_dated("devices/").await.unwrap().unwrap();
    assert!(plain.iter().filter(|(k, _)| k.starts_with("devices/phone/")).all(|(_, at)| *at >= 100_000));
}

/// What the calls of the storages of a carry share ([`Slow`]): how many
/// are under way at once and the most there were, and which write fails.
#[derive(Default)]
struct Calls {
    now: AtomicUsize,
    peak: AtomicUsize,
    /// Held across each call: one at a time, as the carry went before.
    one_by_one: Option<futures_util::lock::Mutex<()>>,
    /// The write (`put_if_absent`) that fails, counted from 1; 0 is none.
    fail_at: usize,
    writes: AtomicUsize,
}

/// A call under way, until it ends or is dropped.
struct Going<'a>(&'a AtomicUsize);

impl Drop for Going<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Calls {
    async fn under_way<T>(&self, call: impl std::future::Future<Output = T>) -> T {
        let _turn = match &self.one_by_one {
            Some(gate) => Some(gate.lock().await),
            None => None,
        };
        let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        let _going = Going(&self.now);
        self.peak.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(3)).await;
        call.await
    }
}

/// A storage over a folder whose every read and write takes a while, as
/// a request of vstore does.
struct Slow {
    inner: LocalDir,
    calls: Arc<Calls>,
}

#[async_trait]
impl Storage for Slow {
    async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
        self.calls.under_way(self.inner.get(key)).await
    }
    async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
        self.calls.under_way(self.inner.put(key, data)).await
    }
    async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
        self.inner.delete(key).await
    }
    async fn exists(&self, key: &str) -> veydan_sync::Result<bool> {
        self.calls.under_way(self.inner.exists(key)).await
    }
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> veydan_sync::Result<bool> {
        self.calls
            .under_way(async {
                if self.calls.writes.fetch_add(1, Ordering::SeqCst) + 1 == self.calls.fail_at {
                    return Err(SyncError::Storage("the write failed".into()));
                }
                self.inner.put_if_absent(key, data).await
            })
            .await
    }
}

/// [`Old`] with more of what goes several at once: blobs, the six chunks of
/// a second large file, files of a log.
async fn busy() -> Old {
    let mut old = Old::new().await;
    let a = old.engine("a");
    let more: Vec<u8> = (0..5 * 1024 * 1024 + 99u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    let lf = upload(&a, old.files.path(), "more.bin", &more).await;
    let row = json!({ "note_id": "x", "name": "more.bin", "size": more.len(), "lf": lf, "lf_refs": [lf.manifest_id] });
    a.push(&mut old.a, vec![put("note_attachment_v2", "x/more.bin", 90, "a", row)]).await.unwrap();
    for n in 0..12u64 {
        let blob = a.put_blob(format!("# Page {n}\n").as_bytes()).await.unwrap();
        a.push(&mut old.a, vec![put("note", &format!("x{n}"), 100 + n, "a", json!({ "blob": blob, "parents": [] }))])
            .await
            .unwrap();
    }
    old
}

/// Both vaults behind [`Slow`] sharing `calls`; the new one in a folder of
/// its own.
fn slow_pair(old: &Old, new: &New, dir: &Path, calls: &Arc<Calls>) -> (Engine, Engine) {
    let slow = |path: &Path| -> Box<dyn Storage> { Box::new(Slow { inner: LocalDir::new(path), calls: calls.clone() }) };
    (Engine::with_key(slow(old.dir.path()), &old.vmk, &old.vault_id, "a"), new.over(slow(dir)))
}

async fn sorted_keys(engine: &Engine) -> Vec<String> {
    let mut keys = engine.storage().list("").await.unwrap();
    keys.sort();
    keys
}

/// Row 234 of internal/pq-plan.md §11: the objects of a vault go several
/// at once, never more than eight, and the new vault is what one object
/// at a time made of the old one.
#[tokio::test]
async fn a_carry_has_several_objects_in_flight_and_ends_as_one_at_a_time() {
    let old = busy().await;
    let from = old.engine("a");
    let new = New::made();
    let mut carried = Vec::new();
    for one_by_one in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        new.at(dir.path()).await;
        let calls = Arc::new(Calls { one_by_one: one_by_one.then(Default::default), ..Calls::default() });
        let (slow_from, slow_to) = slow_pair(&old, &new, dir.path(), &calls);
        let mut book = Book::default();
        let round = carry::round(&slow_from, &slow_to, &mut book, &mut NoLedger, &mut |_| {}).await.unwrap();
        carried.push((round, book, dir, calls.peak.load(Ordering::SeqCst)));
    }
    let [(round, book, dir, peak), (serial, serial_book, serial_dir, one)] = <[_; 2]>::try_from(carried).ok().unwrap();
    assert_eq!(one, 1);
    assert!((2..=8).contains(&peak), "{peak} calls under way at most");
    assert!(round.broken.is_empty() && round.unreadable.is_empty(), "{round:?}");
    assert_eq!(round, serial);
    assert_eq!(book, serial_book, "the same names and the same files of the logs");
    let chunks = book.names.values().filter(|n| n.kind == kind::CHUNK).count();
    assert_eq!((chunks, book.names.values().filter(|n| n.kind == kind::BLOB).count()), (9, 16));

    let (to, to_serial) = (new.over(storage(dir.path())), new.over(storage(serial_dir.path())));
    assert_eq!(sorted_keys(&to).await, sorted_keys(&to_serial).await);
    for name in book.names.values().filter(|n| n.kind == kind::BLOB) {
        assert_eq!(to.get_blob(&name.new).await.unwrap(), to_serial.get_blob(&name.new).await.unwrap());
    }
    let (ours, theirs) = (to.read_every_log().await.unwrap(), to_serial.read_every_log().await.unwrap());
    assert_eq!(latest_by_row(&ours.ops), latest_by_row(&theirs.ops));
    assert_eq!(carry::verify(&from, &to, &book, Compare::Same).await.unwrap(), Vec::<String>::new());
    assert_eq!(no_tick(&from, &to, &mut book.clone()).await.written, 0);
}

/// A write into the new vault fails while others are in flight: the round
/// ends with its error, the book (and the ledger) hold only what is there,
/// and the next round finishes the carry.
#[tokio::test]
async fn a_write_that_fails_among_others_in_flight_leaves_a_book_of_what_is_there() {
    let old = busy().await;
    let from = old.engine("a");
    let new = New::made();
    let dir = tempfile::tempdir().unwrap();
    new.at(dir.path()).await;
    let calls = Arc::new(Calls { fail_at: 4, ..Calls::default() });
    let (slow_from, slow_to) = slow_pair(&old, &new, dir.path(), &calls);
    let disk = Arc::new(Mutex::new(Book::default()));
    let mut kept = Kept { disk: disk.clone(), steps: Arc::new(AtomicI64::new(i64::MAX)) };
    let mut book = Book::default();
    let e = carry::round(&slow_from, &slow_to, &mut book, &mut kept, &mut |_| {}).await.unwrap_err();
    assert!(e.to_string().contains("the write failed"), "{e}");
    assert!(calls.peak.load(Ordering::SeqCst) > 1);
    assert_eq!(*disk.lock().unwrap(), book, "the ledger heard of what the book holds, no more");
    let chunks = |book: &Book| book.names.values().filter(|n| n.kind == kind::CHUNK).count();
    assert!(chunks(&book) < 4, "the pass ended at the fourth write");
    let to = new.over(storage(dir.path()));
    for (was, name) in &book.names {
        let key = match name.kind.as_str() {
            kind::CHUNK => format!("large-files/v2/chunks/{}", name.new),
            kind::MANIFEST => format!("large-files/v2/manifests/{}", name.new),
            kind::BLOB => format!("blobs/{}", name.new),
            _ => continue,
        };
        assert!(to.storage().exists(&key).await.unwrap(), "{was} is in the book, {key} is not there");
    }

    // The next round, with the book as it was kept, carries the rest.
    let mut book = disk.lock().unwrap().clone();
    let round = no_tick(&from, &to, &mut book).await;
    assert!(round.broken.is_empty() && round.unreadable.is_empty(), "{round:?}");
    assert_eq!(chunks(&book), 9);
    assert_eq!(carry::verify(&from, &to, &book, Compare::Same).await.unwrap(), Vec::<String>::new());
    assert_eq!(no_tick(&from, &to, &mut book).await.written, 0);
}
