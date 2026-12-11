// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The carry of a vault into another vault under another master key
//! (internal/cloud-recovery.md 14.3): every object of the vault `from` is
//! opened with its keys and sealed with the keys of the vault `to`. The
//! formats are those of the engine, byte for byte; nothing here is a
//! format of its own.
//!
//! - The log goes file by file under the same numbers. `prev_hash` is the
//!   hash of the sealed file before it, so it is counted anew from the
//!   bytes of `to`. A snapshot names the hash of a file a compaction has
//!   deleted: no reader compares it with a file, only with `prev_hash` of
//!   the file after the snapshot, so the snapshot keeps it and the first
//!   file after it is chained to it. A compaction made in `from` between
//!   two rounds is repeated in `to`.
//! - The names of blobs and the ids of the chunks, manifests and files of
//!   large files are keyed by the vault: they are made anew under the keys
//!   of `to`, and every string of an op that is the name of an object
//!   carried is replaced by its new name ([`Book`]).
//! - The time and the author of an op (its HLC) do not change.
//! - The name, the card and the notes of the escrows of a device go as
//!   they are (the card with its own `at`), and so does when the device
//!   last wrote: a storage dates
//!   every object the carry writes by the carry, so the carry leaves a
//!   mark of it beside them ([`Written`], [`last_writes`]).
//!
//! A round ([`round`]) carries what `from` holds that `to` does not, and may
//! be run again at any moment: an object is written before the book says
//! so, and a write that finds its object there is the same write. Chunks,
//! manifests and blobs go several at once, the files of a log are read so
//! (`flight.rs`) and written one after another, each chained to the one
//! before it. A log of `from` that stops at a broken file stops the round
//! before anything is written ([`Round::broken`]): a reader sees such a log
//! up to the break, and a carry up to the break would drop the rest in
//! silence.
//!
//! [`verify`] reads both vaults from scratch, as a device that joins reads
//! them, and says where they differ.

use crate::card::{card_ident, card_key, DeviceCard, CARD_MAX};
use crate::engine::{is_broken, Engine};
use crate::envelope::{self, Kind};
use crate::escrow_note::{escrow_note_key, escrow_note_of, note_ident, ESCROW_DIR, NOTE_MAX};
use crate::flight::{read_in_order, Flow};
use crate::large_files::crypto::{self, CHUNKS_PREFIX, MANIFESTS_PREFIX};
use crate::large_files::MAX_CHUNK_SIZE;
use crate::log::{
    blob_key, chunk_ident, chunk_key, device_from_key, seq_from_key, snapshot_ident, snapshot_key, Chunk, Op,
    Snapshot,
};
use crate::names::Names;
use crate::{sha256_hex, Result, SyncError};
use async_trait::async_trait;
use futures_util::future::{try_join, BoxFuture};
use futures_util::stream::{FuturesUnordered, StreamExt};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};

/// The kinds of the names of a [`Book`].
pub mod kind {
    /// A chunk of a large file.
    pub const CHUNK: &str = "c";
    /// The manifest of a large file.
    pub const MANIFEST: &str = "m";
    /// The id of a large file (no object has it for a name).
    pub const FILE: &str = "f";
    /// A blob.
    pub const BLOB: &str = "b";
}

/// The prefix of the id of the log [`carry_left`] makes up: no device
/// stands behind it, and the list of devices and the look of a start anew
/// tell it by the id (platform-spec 9.8).
pub const CARRIED_PREFIX: &str = "carried-";

/// The mark of the carry under `devices/<id>/` ([`Written`]).
pub const WRITTEN_FILE: &str = "written.bin";
/// The version of [`Written`] this build writes; a reader takes `at` of any.
pub const WRITTEN_VERSION: u32 = 1;
/// The most a mark opens to.
const WRITTEN_MAX: usize = 4 * 1024;

/// What the carry says of a device whose objects it wrote into a vault
/// (`devices/<id>/written.bin`, internal/platform-spec.md 9.8): when the
/// device last wrote in the vault it was carried from, by the clock of
/// that storage. The storage dates every object by its write, and the
/// carry writes them all anew: without the mark every device of a vault
/// made anew last wrote at the carry, a phone not seen for a month too
/// (QA 2026-12-10, R4-3). A round writes it after the other objects of its
/// device, so an object dated after the mark is one the device wrote
/// itself ([`last_writes`]). Only from a storage that dates its objects;
/// sealed as the card is, with an ident of its own. The engines read
/// nothing of it; a build that does not know of it neither reads nor
/// removes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    pub v: u32,
    /// Unix seconds of the storage of the vault carried from.
    pub at: u64,
}

/// The key of the mark of `device`.
pub fn written_key(device: &str) -> String {
    format!("devices/{device}/{WRITTEN_FILE}")
}

/// The device whose mark `key` (relative to a vault) is.
pub fn written_of(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("devices/")?;
    let (device, file) = rest.split_once('/')?;
    (!device.is_empty() && file == WRITTEN_FILE).then_some(device)
}

fn written_ident(device: &str) -> String {
    format!("device-written/{device}")
}

impl Engine {
    /// The mark of the carry of `device` ([`Written`]); none when it has
    /// none. One that does not open or does not read is an error.
    pub async fn read_written(&self, device: &str) -> Result<Option<Written>> {
        let Some(bytes) = self.storage.get(&written_key(device)).await? else {
            return Ok(None);
        };
        let plain =
            envelope::open_limited(&self.keys.blob, &self.vault_id, Kind::Blob, &written_ident(device), &bytes, WRITTEN_MAX)?;
        Ok(Some(serde_json::from_slice(&plain)?))
    }

    async fn put_written(&self, device: &str, written: &Written) -> Result<()> {
        let sealed = envelope::seal(
            &self.keys.blob,
            &self.vault_id,
            Kind::Blob,
            &written_ident(device),
            &serde_json::to_vec(written)?,
        )?;
        self.storage.put(&written_key(device), &sealed).await
    }
}

/// When each device of a vault last wrote, by the clock of its storage:
/// `dated` is what `list_dated` gives of `devices/`, `marks` what the
/// marks of the carry say ([`Written::at`]) by device. A device without a
/// mark last wrote its newest object. A device with one last wrote at the
/// mark's `at`, or after it: an object of it dated after the mark itself
/// was written by the device, not by the carry, which writes the mark
/// last. A mark listed whose word is not known (it did not open) is no
/// mark: every object of its device counts, as before marks were.
pub fn last_writes(dated: &BTreeMap<String, u64>, marks: &BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    let marked: BTreeMap<&str, u64> = dated
        .iter()
        .filter_map(|(key, at)| written_of(key).filter(|device| marks.contains_key(*device)).map(|device| (device, *at)))
        .collect();
    let mut out: BTreeMap<String, u64> = BTreeMap::new();
    let mut newest = |device: &str, at: u64| {
        let entry = out.entry(device.to_string()).or_insert(0);
        *entry = (*entry).max(at);
    };
    for (key, at) in dated {
        let Some(device) = device_from_key(key) else {
            continue;
        };
        match marked.get(device) {
            // The mark, and what the carry wrote before it.
            Some(mark) if *at <= *mark => {}
            _ => newest(device, *at),
        }
    }
    for (device, mark) in &marked {
        newest(device, marks[*device].min(*mark));
    }
    out
}

/// [`last_writes`] of `engine`, the marks read from it; none from a
/// storage that dates nothing. A mark that does not open is no mark.
pub async fn written_in(engine: &Engine) -> Result<Option<BTreeMap<String, u64>>> {
    let Some(dated) = engine.storage.list_dated("devices/").await? else {
        return Ok(None);
    };
    let dated: BTreeMap<String, u64> = dated.into_iter().collect();
    let mut marks = BTreeMap::new();
    for device in dated.keys().filter_map(|key| written_of(key)) {
        match engine.read_written(device).await {
            Ok(Some(written)) => {
                marks.insert(device.to_string(), written.at);
            }
            Ok(None) => {}
            Err(e) if is_broken(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Some(last_writes(&dated, &marks)))
}

/// The new name of an object carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Name {
    /// A word of [`kind`].
    pub kind: String,
    pub new: String,
}

/// What a carry knows between its rounds. The caller keeps it
/// ([`Ledger`]); lost, the carry is started again into another vault.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Book {
    /// The name under `from` → the name under `to`.
    pub names: BTreeMap<String, Name>,
    /// The file each device's log was carried up to.
    pub carried: BTreeMap<String, u64>,
    /// The devices that go on with their log in `to` themselves: their
    /// log is not carried any further.
    pub left: BTreeSet<String>,
}

impl Book {
    fn new_name(&self, old: &str) -> Option<&str> {
        self.names.get(old).map(|n| n.new.as_str())
    }

    /// The table a device that moves needs (`names.bin`): the names of the
    /// blobs and the ids of the manifests and files, with the table of the
    /// vault before (`earlier`, the `names.bin` of `from`) led through it:
    /// what an ancestor called `a` and `from` called `b` is here what `b`
    /// is here.
    pub fn table(&self, earlier: Option<&Names>) -> Names {
        let mut out = Names::default();
        let kept = |n: &&Name| n.kind != kind::CHUNK;
        if let Some(earlier) = earlier {
            for (ancient, old) in &earlier.names {
                if let Some(name) = self.names.get(old).filter(kept) {
                    out.names.insert(ancient.clone(), name.new.clone());
                }
            }
        }
        for (old, name) in self.names.iter().filter(|(_, n)| kept(n)) {
            out.names.insert(old.clone(), name.new.clone());
        }
        out
    }
}

/// Where the caller keeps the [`Book`]: each call follows a write into
/// `to` that succeeded. An error stops the round.
#[async_trait]
pub trait Ledger: Send {
    async fn name(&mut self, old: &str, name: &Name) -> Result<()>;
    async fn carried(&mut self, device: &str, seq: u64) -> Result<()>;
    async fn left(&mut self, device: &str) -> Result<()>;
}

/// A ledger that keeps nothing: the book in memory is all there is.
pub struct NoLedger;

#[async_trait]
impl Ledger for NoLedger {
    async fn name(&mut self, _old: &str, _name: &Name) -> Result<()> {
        Ok(())
    }
    async fn carried(&mut self, _device: &str, _seq: u64) -> Result<()> {
        Ok(())
    }
    async fn left(&mut self, _device: &str) -> Result<()> {
        Ok(())
    }
}

/// What one round did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Round {
    /// Objects and log files written into `to` by this round.
    pub written: u64,
    /// Objects and log files of `from` this round looked at.
    pub total: u64,
    /// The logs of `from` that stop at a broken file, and why. Not empty:
    /// nothing was written.
    pub broken: Vec<(String, String)>,
    /// Objects of `from` that do not open with its keys (a file cut short,
    /// a manifest whose chunks are gone): not carried; a reader of `from`
    /// cannot read them either.
    pub unreadable: Vec<String>,
}

/// What of one device's log a round found to carry.
struct LogPlan {
    device: String,
    /// The snapshot of `from`, when `to` has none as far.
    snapshot: Option<Snapshot>,
    /// The files past what the book says was carried.
    chunks: Vec<Chunk>,
}

fn is_name(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Replaces every string of `value` that is the name of an object carried
/// by its new name. A key of an object is never a name.
pub fn rewrite(value: &mut Value, book: &Book) {
    match value {
        Value::String(text) => {
            if is_name(text) {
                if let Some(new) = book.new_name(text) {
                    *text = new.to_string();
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| rewrite(v, book)),
        Value::Object(map) => map.values_mut().for_each(|v| rewrite(v, book)),
        _ => {}
    }
}

fn rewritten(mut ops: Vec<Op>, book: &Book) -> Vec<Op> {
    for op in &mut ops {
        rewrite(&mut op.payload, book);
    }
    ops
}

/// The strings of `value` that look like names, into `out`.
fn names_in(value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::String(text) if is_name(text) => {
            out.insert(text.clone());
        }
        Value::Array(items) => items.iter().for_each(|v| names_in(v, out)),
        Value::Object(map) => map.values().for_each(|v| names_in(v, out)),
        _ => {}
    }
}

fn blob_name(engine: &Engine, data: &[u8]) -> String {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(&engine.keys.id).expect("any key length is valid");
    mac.update(data);
    hex::encode(&mac.finalize().into_bytes()[..])
}

fn seqs_of(listing: &[String], device: &str) -> Vec<u64> {
    let prefix = format!("devices/{device}/log/");
    let mut seqs: Vec<u64> =
        listing.iter().filter(|k| k.starts_with(&prefix)).filter_map(|k| seq_from_key(k)).collect();
    seqs.sort_unstable();
    seqs.dedup();
    seqs
}

fn devices_of(listing: &[String]) -> BTreeSet<String> {
    listing.iter().filter_map(|k| device_from_key(k)).map(str::to_string).collect()
}

/// A listed object that does not read: a client of the storage may still
/// be delivering it. The round ends and is run again.
fn not_readable(key: &str) -> SyncError {
    SyncError::Storage(format!("{key} listed but not readable"))
}

fn name_key(device: &str) -> String {
    format!("devices/{device}/name.bin")
}

fn name_ident(device: &str) -> String {
    format!("device-name/{device}")
}

/// The files of `device`'s log in `from` past what was carried, read as a
/// reader reads them: in a chain from the snapshot. A file that is listed
/// and does not read, or is missing before a listed one, is an error of
/// the storage (a client may still be delivering it); a file that does not
/// open or does not continue the chain is `Err` of the content
/// ([`is_broken`]).
async fn plan_log(from: &Engine, to: &Engine, device: &str, listing: &[String], book: &Book) -> Result<LogPlan> {
    let carried = book.carried.get(device).copied().unwrap_or(0);
    let seqs = seqs_of(listing, device);
    let snapshot = from.read_snapshot(device).await?;
    let base = snapshot.as_ref().map(|s| s.up_to_seq).unwrap_or(0);
    let start = carried.max(base);
    // What the file after `start` must be chained to.
    let mut head = if start == base {
        snapshot.as_ref().map(|s| s.head_hash.clone()).unwrap_or_default()
    } else {
        let key = chunk_key(device, start);
        let bytes = from
            .storage
            .get(&key)
            .await?
            .ok_or_else(|| SyncError::Storage(format!("chunk {key} was carried and is not there")))?;
        sha256_hex(&bytes)
    };
    // The files read several at once, taken in their order: what is
    // checked of each, and where, is as one file at a time.
    let mut run = Vec::new();
    let mut gap = None;
    for (seq, next) in seqs.into_iter().filter(|s| *s > start).zip(start + 1..) {
        if seq != next {
            gap = Some(next);
            break;
        }
        run.push((chunk_key(device, seq), seq));
    }
    let mut chunks = Vec::new();
    read_in_order(&*from.storage, run, |key, seq, bytes| {
        let bytes = bytes.ok_or_else(|| SyncError::Storage(format!("chunk {key} listed but not readable")))?;
        let chunk = from.open_chunk(device, seq, &bytes)?;
        if chunk.seq != seq {
            return Err(SyncError::Integrity(format!("chunk {seq} carries seq {}", chunk.seq)));
        }
        if chunk.prev_hash != head {
            return Err(SyncError::Integrity(format!("chain break at {device}/{seq}")));
        }
        head = sha256_hex(&bytes);
        chunks.push(chunk);
        Ok(())
    })
    .await?;
    if let Some(next) = gap {
        return Err(SyncError::Storage(format!("chunk {next} of {device} is not there yet")));
    }
    let snapshot = match (snapshot, to.read_snapshot(device).await?) {
        (Some(theirs), Some(ours)) if ours.up_to_seq >= theirs.up_to_seq => None,
        (theirs, _) => theirs,
    };
    Ok(LogPlan { device: device.to_string(), snapshot, chunks })
}

/// What a pass makes of an object of `from` it read ([`fly`]).
enum Resealed {
    /// It goes into `to` under `key`; once it is there the book gets
    /// `names` (its name under `from` → the new one, and so on).
    Put { key: String, sealed: Vec<u8>, names: Vec<(String, Name)> },
    /// It does not open with the keys of `from` ([`Round::unreadable`]).
    Unreadable,
    /// Not in this pass: a blob that names a blob still to carry.
    Later,
}

/// An object of a pass in flight.
struct Entry {
    /// Its key in `from`.
    key: String,
    /// Its name there.
    old: String,
    /// What it is counted as in the [`Flow`].
    counted: u64,
    /// The names it gets once it is written.
    names: Vec<(String, Name)>,
}

/// What came back of an object in flight.
enum Back {
    /// It was read from `from`; `None`: it is not there.
    Read(Option<Vec<u8>>),
    /// It is in `to`.
    Written,
}

/// Carries the objects `todo` (each its key in `from` and its name there)
/// several at once ([`Flow`], internal/pq-plan.md §11, row 234), each taken
/// as it comes back: `reseal` makes of an object read what goes into `to`,
/// with the book as it is at that moment. A write that succeeded goes into
/// the ledger and the book, the round counts it and `tick` hears of it;
/// nothing else does. So the first error ends the pass with what is in
/// flight dropped, and the next round carries what the book lacks: a write
/// that finds its object there is the same write, the names are made of the
/// bytes. The names carried or found unreadable, in no order; the keys of
/// the unreadable ones go into the round in their order.
#[allow(clippy::too_many_arguments)]
async fn fly(
    from: &Engine,
    to: &Engine,
    todo: Vec<(String, String)>,
    book: &mut Book,
    ledger: &mut dyn Ledger,
    round: &mut Round,
    tick: &mut (dyn FnMut(&Round) + Send),
    mut reseal: impl FnMut(&Book, &str, Vec<u8>) -> Result<Resealed> + Send,
) -> Result<Vec<String>> {
    let mut todo = todo.into_iter();
    let mut flow = Flow::default();
    let mut flight: FuturesUnordered<BoxFuture<'_, (Entry, Result<Back>)>> = FuturesUnordered::new();
    let (mut done, mut unreadable) = (Vec::new(), Vec::new());
    loop {
        while flow.room(flight.len()) {
            let Some((key, old)) = todo.next() else {
                break;
            };
            let entry = Entry { key, old, counted: flow.start(), names: Vec::new() };
            flight.push(Box::pin(async move {
                let read = from.storage.get(&entry.key).await.map(Back::Read);
                (entry, read)
            }));
        }
        let Some((mut entry, back)) = flight.next().await else {
            break;
        };
        flow.end(entry.counted);
        match back? {
            Back::Read(bytes) => {
                let bytes = bytes.ok_or_else(|| not_readable(&entry.key))?;
                flow.read(bytes.len() as u64);
                match reseal(book, &entry.old, bytes)? {
                    Resealed::Put { key, sealed, names } => {
                        entry.counted = flow.hold(sealed.len() as u64);
                        entry.names = names;
                        flight.push(Box::pin(async move {
                            let written = to.storage.put_if_absent(&key, &sealed).await.map(|_| Back::Written);
                            (entry, written)
                        }));
                    }
                    Resealed::Unreadable => {
                        unreadable.push(entry.key);
                        done.push(entry.old);
                    }
                    Resealed::Later => {}
                }
            }
            Back::Written => {
                for (old, name) in entry.names {
                    ledger.name(&old, &name).await?;
                    book.names.insert(old, name);
                }
                round.written += 1;
                tick(round);
                done.push(entry.old);
            }
        }
    }
    unreadable.sort();
    round.unreadable.extend(unreadable);
    Ok(done)
}

/// The objects of `listing` under `prefix` named as the vault names them,
/// each counted in the round; those the book has not carried yet, with
/// their names.
fn to_carry(listing: Vec<String>, prefix: &str, book: &Book, round: &mut Round) -> Vec<(String, String)> {
    let mut todo = Vec::new();
    for key in listing {
        let Some(id) = key.strip_prefix(prefix).filter(|id| is_name(id)) else {
            continue;
        };
        round.total += 1;
        if !book.names.contains_key(id) {
            let id = id.to_string();
            todo.push((key, id));
        }
    }
    todo
}

async fn carry_chunks(
    from: &Engine,
    to: &Engine,
    book: &mut Book,
    ledger: &mut dyn Ledger,
    round: &mut Round,
    tick: &mut (dyn FnMut(&Round) + Send),
) -> Result<()> {
    let todo = to_carry(from.storage.list(CHUNKS_PREFIX).await?, CHUNKS_PREFIX, book, round);
    let max = usize::try_from(MAX_CHUNK_SIZE).unwrap_or(usize::MAX);
    let reseal = |_: &Book, id: &str, bytes: Vec<u8>| {
        let plain = match envelope::open_limited(&from.keys.lf_chunk, &from.vault_id, Kind::LfChunk, id, &bytes, max) {
            Ok(plain) if crypto::chunk_id(&from.keys, &plain) == id => plain,
            Ok(_) => return Ok(Resealed::Unreadable),
            Err(e) if is_broken(&e) => return Ok(Resealed::Unreadable),
            Err(e) => return Err(e),
        };
        drop(bytes);
        let new = crypto::chunk_id(&to.keys, &plain);
        let sealed = crypto::seal_chunk(&to.keys, &to.vault_id, &new, &plain)?;
        let key = crypto::chunk_key(&new);
        Ok(Resealed::Put { key, sealed, names: vec![(id.to_string(), Name { kind: kind::CHUNK.into(), new })] })
    };
    fly(from, to, todo, book, ledger, round, tick, reseal).await?;
    Ok(())
}

async fn carry_manifests(
    from: &Engine,
    to: &Engine,
    book: &mut Book,
    ledger: &mut dyn Ledger,
    round: &mut Round,
    tick: &mut (dyn FnMut(&Round) + Send),
) -> Result<()> {
    let todo = to_carry(from.storage.list(MANIFESTS_PREFIX).await?, MANIFESTS_PREFIX, book, round);
    let reseal = |book: &Book, id: &str, bytes: Vec<u8>| {
        let mut manifest = match crypto::open_manifest(&from.keys, &from.vault_id, id, &bytes) {
            Ok(manifest) => manifest,
            Err(e) if is_broken(&e) => return Ok(Resealed::Unreadable),
            Err(e) => return Err(e),
        };
        // A manifest whose chunk is not in `from` names a file nobody can
        // read there: it has no id under the keys of `to`. The chunks are
        // all carried before the first manifest is read.
        for chunk in &mut manifest.chunks {
            match book.names.get(&chunk.id).filter(|n| n.kind == kind::CHUNK) {
                Some(name) => chunk.id = name.new.clone(),
                None => return Ok(Resealed::Unreadable),
            }
        }
        let old_file = manifest.file_id.clone();
        let ids: Vec<String> = manifest.chunks.iter().map(|c| c.id.clone()).collect();
        manifest.file_id = crypto::file_id(&to.keys, &ids);
        let (new, sealed) = crypto::seal_manifest(&to.keys, &to.vault_id, &manifest)?;
        let key = crypto::manifest_key(&new);
        let file = Name { kind: kind::FILE.into(), new: manifest.file_id };
        let name = Name { kind: kind::MANIFEST.into(), new };
        Ok(Resealed::Put { key, sealed, names: vec![(old_file, file), (id.to_string(), name)] })
    };
    fly(from, to, todo, book, ledger, round, tick, reseal).await?;
    Ok(())
}

/// The plaintext of a blob with the names it holds replaced, when it is
/// JSON that names objects of `from`; `None` while one of them is a blob
/// still to carry (`waiting`). A name is the same length as its
/// replacement, so the bytes around it stay as they are.
fn blob_rewritten(plain: &[u8], book: &Book, waiting: Option<&BTreeSet<String>>) -> Option<Vec<u8>> {
    let starts_json = plain.iter().find(|b| !b.is_ascii_whitespace()).is_some_and(|b| *b == b'{' || *b == b'[');
    if !starts_json {
        return Some(plain.to_vec());
    }
    let Ok(value) = serde_json::from_slice::<Value>(plain) else {
        return Some(plain.to_vec());
    };
    let mut found = BTreeSet::new();
    names_in(&value, &mut found);
    if waiting.is_some_and(|w| found.iter().any(|name| w.contains(name) && !book.names.contains_key(name))) {
        return None;
    }
    let mut out = plain.to_vec();
    for old in found {
        let Some(new) = book.new_name(&old) else {
            continue;
        };
        let (needle, with) = (format!("\"{old}\""), format!("\"{new}\""));
        let mut at = 0;
        while let Some(pos) = out[at..].windows(needle.len()).position(|w| w == needle.as_bytes()) {
            out[at + pos..at + pos + needle.len()].copy_from_slice(with.as_bytes());
            at += pos + needle.len();
        }
    }
    Some(out)
}

async fn carry_blobs(
    from: &Engine,
    to: &Engine,
    book: &mut Book,
    ledger: &mut dyn Ledger,
    round: &mut Round,
    tick: &mut (dyn FnMut(&Round) + Send),
) -> Result<()> {
    let listing = from.list_blobs().await?;
    round.total += listing.len() as u64;
    let mut waiting: BTreeSet<String> =
        listing.iter().filter(|name| is_name(name) && !book.names.contains_key(*name)).cloned().collect();
    // A blob that names blobs goes after them: passes until one carries
    // nothing; what is left then names something that is not there, and
    // goes as it is. One read while a blob it names is still in flight
    // waits for the next pass.
    let mut last = false;
    while !waiting.is_empty() {
        let todo = waiting.iter().map(|old| (blob_key(old), old.clone())).collect();
        let still = &waiting;
        let reseal = |book: &Book, old: &str, bytes: Vec<u8>| {
            let plain = match envelope::open(&from.keys.blob, &from.vault_id, Kind::Blob, old, &bytes) {
                Ok(plain) => plain,
                Err(e) if is_broken(&e) => return Ok(Resealed::Unreadable),
                Err(e) => return Err(e),
            };
            drop(bytes);
            // A blob does not name itself: its name is made of its bytes.
            let Some(plain) = blob_rewritten(&plain, book, (!last).then_some(still)) else {
                return Ok(Resealed::Later);
            };
            let new = blob_name(to, &plain);
            let sealed = envelope::seal(&to.keys.blob, &to.vault_id, Kind::Blob, &new, &plain)?;
            let key = blob_key(&new);
            Ok(Resealed::Put { key, sealed, names: vec![(old.to_string(), Name { kind: kind::BLOB.into(), new })] })
        };
        let carried = fly(from, to, todo, book, ledger, round, tick, reseal).await?;
        last = carried.is_empty();
        for old in carried {
            waiting.remove(&old);
        }
    }
    Ok(())
}

/// The name of a device (`name.bin`), when `to` has none or another;
/// after the switch (`after`) only where `to` has none that opens: a
/// device that moved names itself there. Whether it was written.
async fn carry_name(from: &Engine, to: &Engine, device: &str, after: bool) -> Result<bool> {
    let Some(bytes) = from.storage.get(&name_key(device)).await? else {
        return Ok(false);
    };
    let Ok(name) = envelope::open(&from.keys.blob, &from.vault_id, Kind::Blob, &name_ident(device), &bytes) else {
        return Ok(false);
    };
    if let Some(theirs) = to.storage.get(&name_key(device)).await? {
        let there = envelope::open(&to.keys.blob, &to.vault_id, Kind::Blob, &name_ident(device), &theirs);
        if there.as_ref().is_ok_and(|have| *have == name) || (after && there.is_ok()) {
            return Ok(false);
        }
    }
    let sealed = envelope::seal(&to.keys.blob, &to.vault_id, Kind::Blob, &name_ident(device), &name)?;
    to.storage.put(&name_key(device), &sealed).await?;
    Ok(true)
}

/// The card of a device (`card.bin`, [`crate::card`]) as it is, with its
/// own `at`: its device tells what it holds of the secret by it, and a
/// card made anew by the carry would say nothing its device said (QA
/// 2026-12-10, R4-3: a device not seen since the move was «unknown» in
/// the vault made anew). The bytes it opens to go over unparsed, so a
/// card of a later build keeps what this one does not know. Written when
/// `to` has none that opens, or one of an earlier `at` (the clock of that
/// one device against itself); before the switch also over another of the
/// same `at`. A card that does not open in `from` stays there. Whether it
/// was written.
async fn carry_card(from: &Engine, to: &Engine, device: &str, after: bool) -> Result<bool> {
    let Some(bytes) = from.storage.get(&card_key(device)).await? else {
        return Ok(false);
    };
    let open = |engine: &Engine, bytes: &[u8]| {
        envelope::open_limited(&engine.keys.blob, &engine.vault_id, Kind::Blob, &card_ident(device), bytes, CARD_MAX)
    };
    let at_of = |plain: &[u8]| serde_json::from_slice::<DeviceCard>(plain).ok().map(|card| card.at);
    let Ok(card) = open(from, &bytes) else {
        return Ok(false);
    };
    let Some(at) = at_of(&card) else {
        return Ok(false);
    };
    if let Some(theirs) = to.storage.get(&card_key(device)).await? {
        if let Ok(have) = open(to, &theirs) {
            let there = at_of(&have).unwrap_or(0);
            if have == card || there > at || (after && there == at) {
                return Ok(false);
            }
        }
    }
    let sealed = envelope::seal(&to.keys.blob, &to.vault_id, Kind::Blob, &card_ident(device), &card)?;
    to.storage.put(&card_key(device), &sealed).await?;
    Ok(true)
}

/// The notes of the escrows a device left ([`crate::escrow_note`]), each
/// as it is: a device that moves before the others finds in `to` what
/// another device with the same words wrote before the switch, and reads
/// no escrow from the server for it (QA 2026-12-10, R4-1). Before the
/// switch `to` holds the notes `from` holds of the device, no more; after
/// it a note is only added where there is none. Whether one was written.
async fn carry_notes(from: &Engine, to: &Engine, device: &str, listing: &[String], after: bool) -> Result<bool> {
    let theirs: BTreeSet<String> = listing
        .iter()
        .filter_map(|key| escrow_note_of(key))
        .filter(|(of, _)| *of == device)
        .map(|(_, sha)| sha.to_string())
        .collect();
    let ours: BTreeSet<String> = to
        .storage
        .list(&format!("devices/{device}/{ESCROW_DIR}/"))
        .await?
        .iter()
        .filter_map(|key| escrow_note_of(key))
        .filter(|(of, _)| *of == device)
        .map(|(_, sha)| sha.to_string())
        .collect();
    let open = |engine: &Engine, sha: &str, bytes: &[u8]| {
        envelope::open_limited(&engine.keys.blob, &engine.vault_id, Kind::Blob, &note_ident(device, sha), bytes, NOTE_MAX)
    };
    let mut wrote = false;
    for sha in &theirs {
        let key = escrow_note_key(device, sha);
        let Some(bytes) = from.storage.get(&key).await? else {
            continue;
        };
        let Ok(note) = open(from, sha, &bytes) else {
            continue;
        };
        if ours.contains(sha) {
            if after {
                continue;
            }
            if let Some(have) = to.storage.get(&key).await? {
                if open(to, sha, &have).is_ok_and(|have| have == note) {
                    continue;
                }
            }
        }
        let sealed = envelope::seal(&to.keys.blob, &to.vault_id, Kind::Blob, &note_ident(device, sha), &note)?;
        to.storage.put(&key, &sealed).await?;
        wrote = true;
    }
    if !after {
        for sha in ours.difference(&theirs) {
            to.storage.delete(&escrow_note_key(device, sha)).await?;
        }
    }
    Ok(wrote)
}

/// The mark of the carry of `device` in `to` ([`Written`]): `at` is when
/// it last wrote in `from` ([`written_in`]). Before the switch written
/// when anything of the device was written this round (`wrote`), or the
/// mark there says another time or none; after it only with a write of
/// the round — a mark written again would hide what the device wrote in
/// `to` itself since it moved.
async fn mark_written(to: &Engine, device: &str, at: u64, wrote: bool, after: bool) -> Result<()> {
    let due = match (wrote, after) {
        (true, _) => true,
        (false, true) => false,
        (false, false) => !matches!(to.read_written(device).await, Ok(Some(w)) if w.at == at),
    };
    if !due {
        return Ok(());
    }
    to.put_written(device, &Written { v: WRITTEN_VERSION, at }).await
}

/// Writes what `plan` holds into the log of its device in `to`. After the
/// switch (`after`) devices write their own logs in `to`: nothing there is
/// written over or deleted, only files are added where there are none; a
/// device whose log went on there by itself, or was folded in `from` past
/// what was carried, is left for good — it publishes its rows itself when
/// it moves (internal/cloud-recovery.md 14.3, third review, D2).
async fn carry_log(
    to: &Engine,
    plan: LogPlan,
    book: &mut Book,
    ledger: &mut dyn Ledger,
    round: &mut Round,
    tick: &mut (dyn FnMut(&Round) + Send),
    after: bool,
) -> Result<()> {
    let device = plan.device.as_str();
    let mut carried = book.carried.get(device).copied().unwrap_or(0);
    if after {
        let folded_there = to.read_snapshot(device).await?.is_some_and(|s| s.up_to_seq > carried);
        if plan.snapshot.is_some() || folded_there {
            ledger.left(device).await?;
            book.left.insert(device.to_string());
            return Ok(());
        }
    }
    if let Some(snapshot) = plan.snapshot.filter(|_| !after) {
        // The file the snapshot ends at, when `to` has it, is what the
        // files after it there are chained to.
        let head_hash = match to.storage.get(&chunk_key(device, snapshot.up_to_seq)).await? {
            Some(bytes) if carried >= snapshot.up_to_seq => sha256_hex(&bytes),
            _ => snapshot.head_hash,
        };
        let ours = Snapshot { up_to_seq: snapshot.up_to_seq, head_hash, ops: rewritten(snapshot.ops, book) };
        let sealed = envelope::seal(
            &to.keys.log,
            &to.vault_id,
            Kind::Snapshot,
            &snapshot_ident(device),
            &serde_json::to_vec(&ours)?,
        )?;
        to.storage.put(&snapshot_key(device), &sealed).await?;
        round.written += 1;
    }
    // The files a snapshot of `to` covers go, as a compaction deletes
    // them: after the snapshot is there, and again by a round that finds
    // them left by one that broke off.
    let snapshot = to.read_snapshot(device).await?;
    let base = snapshot.as_ref().map(|s| s.up_to_seq).unwrap_or(0);
    // The snapshot stands for every file up to its own: also one a round
    // put there before its book heard of it.
    if base > carried {
        carried = base;
        ledger.carried(device, carried).await?;
        book.carried.insert(device.to_string(), carried);
    }
    if base > 0 && !after {
        for seq in seqs_of(&to.storage.list(&format!("devices/{device}/log/")).await?, device) {
            if seq <= base {
                to.storage.delete(&chunk_key(device, seq)).await?;
            }
        }
    }
    if plan.chunks.is_empty() {
        return Ok(());
    }
    // What the next file is chained to: the file before it in `to`, or
    // the snapshot that ends there.
    let mut head = if carried == base {
        snapshot.map(|s| s.head_hash).unwrap_or_default()
    } else {
        let key = chunk_key(device, carried);
        let bytes = to
            .storage
            .get(&key)
            .await?
            .ok_or_else(|| SyncError::Storage(format!("chunk {key} was carried and is not in the new vault")))?;
        sha256_hex(&bytes)
    };
    for chunk in plan.chunks {
        let seq = chunk.seq;
        if seq <= carried {
            continue;
        }
        let ours = Chunk { prev_hash: head.clone(), seq, ops: rewritten(chunk.ops, book) };
        let sealed = envelope::seal(
            &to.keys.log,
            &to.vault_id,
            Kind::Chunk,
            &chunk_ident(device, seq),
            &serde_json::to_vec(&ours)?,
        )?;
        let key = chunk_key(device, seq);
        head = if to.storage.put_if_absent(&key, &sealed).await? {
            round.written += 1;
            sha256_hex(&sealed)
        } else {
            // The slot is taken: by this carry, whose book did not hear of
            // it, or by the device itself, which has moved and goes on
            // with its log here. Its own files are not carried over it.
            let theirs = to.storage.get(&key).await?;
            let same = match theirs.as_deref().map(|bytes| to.open_chunk(device, seq, bytes)) {
                Some(Ok(there)) => {
                    there.prev_hash == ours.prev_hash
                        && serde_json::to_vec(&there.ops)? == serde_json::to_vec(&ours.ops)?
                }
                _ => false,
            };
            match theirs {
                Some(bytes) if same => sha256_hex(&bytes),
                _ => {
                    ledger.left(device).await?;
                    book.left.insert(device.to_string());
                    return Ok(());
                }
            }
        };
        carried = seq;
        ledger.carried(device, carried).await?;
        book.carried.insert(device.to_string(), carried);
        tick(round);
    }
    Ok(())
}

/// About what `book` counts once every object and log file `from` holds
/// now is carried — each object named in the book, and for each log the
/// file it was carried up to — from the listings of `from` alone, before
/// a round reads or writes anything: every chunk, manifest and blob named
/// there, and for each log the last file listed, or the one its snapshot
/// ends at when every file was folded into it. For the count of a progress
/// line while the first round runs, which alone carries nearly everything
/// and learns its own total only at its end. No promise: devices keep
/// writing into `from`, and an object that does not open is never carried.
pub async fn estimate(from: &Engine, book: &Book) -> Result<u64> {
    let mut count = 0u64;
    for prefix in [CHUNKS_PREFIX, MANIFESTS_PREFIX] {
        let listing = from.storage.list(prefix).await?;
        count += listing.iter().filter(|key| key.strip_prefix(prefix).is_some_and(is_name)).count() as u64;
    }
    count += from.list_blobs().await?.iter().filter(|name| is_name(name)).count() as u64;
    let listing = from.storage.list("devices/").await?;
    for device in devices_of(&listing) {
        let carried = book.carried.get(&device).copied().unwrap_or(0);
        if book.left.contains(&device) {
            count += carried;
            continue;
        }
        let last = match seqs_of(&listing, &device).last() {
            Some(seq) => *seq,
            None if listing.contains(&snapshot_key(&device)) => {
                from.read_snapshot(&device).await?.map(|s| s.up_to_seq).unwrap_or(0)
            }
            None => 0,
        };
        count += last.max(carried);
    }
    Ok(count)
}

/// One round of the carry of `from` into `to`, before the switch: nobody
/// but the carry writes into `to`. `tick` hears of every write, for a
/// progress line.
pub async fn round(
    from: &Engine,
    to: &Engine,
    book: &mut Book,
    ledger: &mut dyn Ledger,
    tick: &mut (dyn FnMut(&Round) + Send),
) -> Result<Round> {
    run(from, to, book, ledger, tick, false).await
}

/// A round after the switch (the tail): devices that moved write their own
/// logs into `to`, so the round only adds files where there are none and
/// leaves alone every device whose log went on there or was folded in
/// `from` since the carry ([`carry_log`]).
pub async fn tail(
    from: &Engine,
    to: &Engine,
    book: &mut Book,
    ledger: &mut dyn Ledger,
    tick: &mut (dyn FnMut(&Round) + Send),
) -> Result<Round> {
    run(from, to, book, ledger, tick, true).await
}

async fn run(
    from: &Engine,
    to: &Engine,
    book: &mut Book,
    ledger: &mut dyn Ledger,
    tick: &mut (dyn FnMut(&Round) + Send),
    after: bool,
) -> Result<Round> {
    let mut round = Round::default();
    // The new files of the logs first: an object a file names was put
    // before the file was, so the listings below hold it.
    let listing = from.storage.list("devices/").await?;
    let mut plans = Vec::new();
    for device in devices_of(&listing) {
        if book.left.contains(&device) {
            continue;
        }
        match plan_log(from, to, &device, &listing, book).await {
            Ok(plan) => {
                round.total += plan.chunks.len() as u64 + u64::from(plan.snapshot.is_some());
                plans.push(plan);
            }
            Err(e) if is_broken(&e) => round.broken.push((device, e.to_string())),
            Err(e) => return Err(e),
        }
    }
    if !round.broken.is_empty() {
        return Ok(round);
    }
    carry_chunks(from, to, book, ledger, &mut round, tick).await?;
    carry_manifests(from, to, book, ledger, &mut round, tick).await?;
    carry_blobs(from, to, book, ledger, &mut round, tick).await?;
    // When each device last wrote in `from`, before anything of it is
    // written into `to`: its mark goes after its objects.
    let last = written_in(from).await?;
    for plan in plans {
        let device = plan.device.clone();
        let mut wrote = carry_name(from, to, &device, after).await?;
        wrote |= carry_card(from, to, &device, after).await?;
        wrote |= carry_notes(from, to, &device, &listing, after).await?;
        let before = round.written;
        carry_log(to, plan, book, ledger, &mut round, tick, after).await?;
        wrote |= round.written != before;
        if book.left.contains(&device) {
            continue;
        }
        if let Some(at) = last.as_ref().and_then(|last| last.get(&device)) {
            mark_written(to, &device, *at, wrote, after).await?;
        }
    }
    Ok(round)
}

/// Before the deletion of `from`, when a round left a device (D2) that
/// did not come back: the rows of `from` that `to` does not hold as new —
/// what such a device wrote into `from` past what was carried — go into
/// `to` as one file of the log of a new device id, with their own clocks
/// and the names of the table (internal/cloud-recovery.md 14.3, fourth
/// review, finding 6). Readers take them by their clocks as any log; a
/// device that comes back later publishes what is newer over them. The id
/// of that log, or none when nothing was lacking.
pub async fn carry_left(from: &Engine, to: &Engine, book: &Book) -> Result<Option<String>> {
    if book.left.is_empty() {
        return Ok(None);
    }
    let (old, new) = try_join(from.read_every_log(), to.read_every_log()).await?;
    let key = |op: &Op| (op.entity_type.clone(), op.entity_id.clone());
    let there: BTreeMap<(String, String), crate::Hlc> = new.ops.iter().map(|op| (key(op), op.hlc.clone())).collect();
    let lacking: Vec<Op> = rewritten(old.ops, book)
        .into_iter()
        .filter(|op| there.get(&key(op)).is_none_or(|hlc| *hlc < op.hlc))
        .collect();
    if lacking.is_empty() {
        return Ok(None);
    }
    // A row that names an object of `from` the carry never took would name
    // in `to` what is not there, and [`verify`] does not look at names the
    // book does not know: refused, nothing written (fifth review, H). An
    // object that does not open in `from` no round could carry and no
    // reader of `from` reads: the row goes as `from` holds it (sixth
    // review, 5).
    let blobs = from.list_blobs().await?;
    let mut manifests = BTreeSet::new();
    for listed in from.storage.list(MANIFESTS_PREFIX).await? {
        if let Some(id) = listed.strip_prefix(MANIFESTS_PREFIX).filter(|id| is_name(id)) {
            manifests.insert(id.to_string());
        }
    }
    for op in &lacking {
        let mut named = BTreeSet::new();
        names_in(&op.payload, &mut named);
        for name in named.iter().filter(|name| !book.names.contains_key(*name)) {
            let opens = match (blobs.contains(name), manifests.contains(name)) {
                (true, _) => blob_opens(from, name).await?,
                (_, true) => manifest_opens(from, book, name).await?,
                _ => false,
            };
            if opens {
                return Err(SyncError::Format(format!(
                    "{}/{} names {name} of the old vault, which was not carried",
                    op.entity_type, op.entity_id
                )));
            }
        }
    }
    // What the carry took may be gone from `to` since: its collector took
    // an object no row there names after its day of grace, and the rows
    // that name it were only in `from`. Put again before the row that
    // names it (seventh review, F8).
    // The rows are under the new names already: back to the old ones.
    let mut named = BTreeSet::new();
    for op in &lacking {
        names_in(&op.payload, &mut named);
    }
    let old_of: BTreeMap<&str, &str> = book.names.iter().map(|(old, n)| (n.new.as_str(), old.as_str())).collect();
    let named = named.iter().filter_map(|new| old_of.get(new.as_str())).map(|old| old.to_string()).collect();
    bring_back(from, to, book, named).await?;
    let device = format!("{CARRIED_PREFIX}{}", crate::random_hex(8));
    let chunk = Chunk { prev_hash: String::new(), seq: 1, ops: lacking };
    let sealed = envelope::seal(
        &to.keys.log,
        &to.vault_id,
        Kind::Chunk,
        &chunk_ident(&device, 1),
        &serde_json::to_vec(&chunk)?,
    )?;
    to.storage.put_if_absent(&chunk_key(&device, 1), &sealed).await?;
    // Its name: the names of the devices left whose rows it carries, from
    // their cards in `from`, so the list of devices says whose rows these
    // are; none of them named, no card, as before (fifth review, I).
    let mut names = Vec::new();
    for left in &book.left {
        if let Ok(Some(name)) = from.read_device_name(left).await {
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    if !names.is_empty() {
        let card = envelope::seal(&to.keys.blob, &to.vault_id, Kind::Blob, &name_ident(&device), names.join(", ").as_bytes())?;
        to.storage.put(&name_key(&device), &card).await?;
    }
    Ok(Some(device))
}

/// The objects of `from` named by their old names in `named` that the book
/// says were carried and `to` no longer holds, put into `to` again as a
/// round put them: a blob with the blobs it names, a manifest with its
/// chunks. One that no longer comes out under the name the book has is
/// refused: a row would name what is not there.
async fn bring_back(from: &Engine, to: &Engine, book: &Book, mut named: BTreeSet<String>) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut blobs: Option<BTreeSet<String>> = None;
    while let Some(old) = named.pop_first() {
        if !seen.insert(old.clone()) {
            continue;
        }
        let Some(name) = book.names.get(&old) else {
            continue;
        };
        let changed = |what: &str| {
            SyncError::Format(format!("{what} {old} of the old vault no longer comes out as {} in the new", name.new))
        };
        match name.kind.as_str() {
            kind::BLOB => {
                if blobs.is_none() {
                    blobs = Some(to.list_blobs().await?.into_iter().collect());
                }
                if blobs.as_ref().is_some_and(|b| b.contains(&name.new)) {
                    continue;
                }
                let bytes = from.storage.get(&blob_key(&old)).await?.ok_or_else(|| not_readable(&blob_key(&old)))?;
                let plain = envelope::open(&from.keys.blob, &from.vault_id, Kind::Blob, &old, &bytes)?;
                if let Ok(value) = serde_json::from_slice::<Value>(&plain) {
                    names_in(&value, &mut named);
                }
                let plain = blob_rewritten(&plain, book, None).unwrap_or(plain);
                if blob_name(to, &plain) != name.new {
                    return Err(changed("blob"));
                }
                let sealed = envelope::seal(&to.keys.blob, &to.vault_id, Kind::Blob, &name.new, &plain)?;
                to.storage.put_if_absent(&blob_key(&name.new), &sealed).await?;
            }
            kind::MANIFEST => {
                let bytes = from.storage.get(&crypto::manifest_key(&old)).await?;
                let bytes = bytes.ok_or_else(|| not_readable(&crypto::manifest_key(&old)))?;
                let mut manifest = crypto::open_manifest(&from.keys, &from.vault_id, &old, &bytes)?;
                for chunk in &mut manifest.chunks {
                    let new = book.names.get(&chunk.id).filter(|n| n.kind == kind::CHUNK).ok_or_else(|| changed("manifest"))?;
                    if !to.storage.exists(&crypto::chunk_key(&new.new)).await? {
                        let key = crypto::chunk_key(&chunk.id);
                        let sealed = from.storage.get(&key).await?.ok_or_else(|| not_readable(&key))?;
                        let max = usize::try_from(MAX_CHUNK_SIZE).unwrap_or(usize::MAX);
                        let plain =
                            envelope::open_limited(&from.keys.lf_chunk, &from.vault_id, Kind::LfChunk, &chunk.id, &sealed, max)?;
                        if crypto::chunk_id(&to.keys, &plain) != new.new {
                            return Err(changed("chunk"));
                        }
                        let sealed = crypto::seal_chunk(&to.keys, &to.vault_id, &new.new, &plain)?;
                        to.storage.put_if_absent(&crypto::chunk_key(&new.new), &sealed).await?;
                    }
                    chunk.id = new.new.clone();
                }
                if to.storage.exists(&crypto::manifest_key(&name.new)).await? {
                    continue;
                }
                let ids: Vec<String> = manifest.chunks.iter().map(|c| c.id.clone()).collect();
                manifest.file_id = crypto::file_id(&to.keys, &ids);
                let (new, sealed) = crypto::seal_manifest(&to.keys, &to.vault_id, &manifest)?;
                if new != name.new {
                    return Err(changed("manifest"));
                }
                to.storage.put_if_absent(&crypto::manifest_key(&new), &sealed).await?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether the blob `name` of `from` opens with its keys, as a round
/// opens it.
async fn blob_opens(from: &Engine, name: &str) -> Result<bool> {
    let Some(bytes) = from.storage.get(&blob_key(name)).await? else {
        return Ok(false);
    };
    match envelope::open(&from.keys.blob, &from.vault_id, Kind::Blob, name, &bytes) {
        Ok(_) => Ok(true),
        Err(e) if is_broken(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether the manifest `id` of `from` opens with its keys and every chunk
/// it names was carried: what a round takes.
async fn manifest_opens(from: &Engine, book: &Book, id: &str) -> Result<bool> {
    let Some(bytes) = from.storage.get(&crypto::manifest_key(id)).await? else {
        return Ok(false);
    };
    match crypto::open_manifest(&from.keys, &from.vault_id, id, &bytes) {
        Ok(manifest) => {
            Ok(manifest.chunks.iter().all(|c| book.names.get(&c.id).is_some_and(|n| n.kind == kind::CHUNK)))
        }
        Err(e) if is_broken(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// How [`verify`] compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compare {
    /// Before the switch: nobody but the carry has written into `to`. The
    /// latest op of every row is the same, and each device's log has the
    /// same files.
    Same,
    /// After the switch: devices write into `to`. Every row of `from` is
    /// in `to` as it was or newer.
    NotOlder,
}

/// `from` and `to` read from scratch, as a device that joins reads them,
/// and where `to` is not `from` under the names of `book`: an empty list
/// is «nothing is lost». Every object the latest ops of `to` name, of
/// those the carry made, is checked to be there; the manifest of a large
/// file is opened and its chunks are looked for.
pub async fn verify(from: &Engine, to: &Engine, book: &Book, compare: Compare) -> Result<Vec<String>> {
    let mut wrong = Vec::new();
    let (old, new) = try_join(from.read_every_log(), to.read_every_log()).await?;
    for (device, why) in old.broken.iter().chain(&new.broken) {
        wrong.push(format!("the log of {device} is broken: {why}"));
    }
    let key = |op: &Op| (op.entity_type.clone(), op.entity_id.clone());
    let there: BTreeMap<(String, String), &Op> = new.ops.iter().map(|op| (key(op), op)).collect();
    for op in rewritten(old.ops.clone(), book) {
        let row = format!("{}/{}", op.entity_type, op.entity_id);
        match there.get(&key(&op)) {
            None => wrong.push(format!("{row} is not in the new vault")),
            Some(ours) if ours.hlc < op.hlc => wrong.push(format!("{row} is older in the new vault")),
            Some(ours) if ours.hlc == op.hlc && (ours.deleted != op.deleted || ours.payload != op.payload) => {
                wrong.push(format!("{row} differs in the new vault"))
            }
            Some(ours) if ours.hlc > op.hlc && compare == Compare::Same => {
                wrong.push(format!("{row} is newer in the new vault"))
            }
            Some(_) => {}
        }
    }
    if compare == Compare::Same {
        if new.ops.len() != old.ops.len() {
            wrong.push(format!("{} rows in the new vault, {} in the old", new.ops.len(), old.ops.len()));
        }
        let (theirs, ours) = (from.storage.list("devices/").await?, to.storage.list("devices/").await?);
        for device in devices_of(&theirs).union(&devices_of(&ours)) {
            let has_snapshot = |listing: &[String]| listing.contains(&snapshot_key(device));
            if seqs_of(&theirs, device) != seqs_of(&ours, device) || has_snapshot(&theirs) != has_snapshot(&ours) {
                wrong.push(format!("the log of {device} has other files in the new vault"));
            }
        }
    }
    // What the rows of the new vault name.
    let made: BTreeMap<&str, &str> = book.names.values().map(|n| (n.new.as_str(), n.kind.as_str())).collect();
    let blobs = to.list_blobs().await?;
    let list = |keys: Vec<String>, prefix: &str| -> BTreeSet<String> {
        keys.iter().filter_map(|k| k.strip_prefix(prefix)).map(str::to_string).collect()
    };
    let manifests = list(to.storage.list(MANIFESTS_PREFIX).await?, MANIFESTS_PREFIX);
    let chunks = list(to.storage.list(CHUNKS_PREFIX).await?, CHUNKS_PREFIX);
    let mut seen = BTreeSet::new();
    for op in new.ops.iter().filter(|op| !op.deleted) {
        let mut named = BTreeSet::new();
        names_in(&op.payload, &mut named);
        for name in named {
            if !seen.insert(name.clone()) {
                continue;
            }
            let row = format!("{}/{}", op.entity_type, op.entity_id);
            if book.names.contains_key(&name) {
                wrong.push(format!("{row} names {name} by its old name"));
            }
            match made.get(name.as_str()).copied() {
                Some(kind::BLOB) if !blobs.contains(&name) => wrong.push(format!("{row}: blob {name} is not there")),
                Some(kind::MANIFEST) if !manifests.contains(&name) => {
                    wrong.push(format!("{row}: manifest {name} is not there"))
                }
                Some(kind::MANIFEST) => {
                    let bytes = to.storage.get(&crypto::manifest_key(&name)).await?.unwrap_or_default();
                    match crypto::open_manifest(&to.keys, &to.vault_id, &name, &bytes) {
                        Ok(manifest) => {
                            if let Some(chunk) = manifest.chunks.iter().find(|c| !chunks.contains(&c.id)) {
                                wrong.push(format!("{row}: chunk {} of {name} is not there", chunk.id));
                            }
                        }
                        Err(e) => wrong.push(format!("{row}: manifest {name} does not open: {e}")),
                    }
                }
                _ => {}
            }
        }
    }
    Ok(wrong)
}
