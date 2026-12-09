// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Blob garbage collection. A blob is live when the latest op of any entity on
//! any device references it; which blobs an op references, the handler of its
//! entity type says (`Handler::blob_refs`). Everything else is a candidate; a
//! candidate is deleted only when it was already a candidate one grace period
//! earlier, so a blob uploaded just before its op is pushed is never lost.
//! Only a build that can tell for every entity type in the vault deletes
//! one: while an op of a type it neither registers nor finds in
//! [`NO_V1_BLOBS`] is there, the pass over blobs deletes nothing (spec 9.2,
//! rule 2) — a product without the browser would take the files of profile
//! snapshots for garbage. A type of that list keeps no blob of format v1 in
//! any build, so an op of it is judged without its handler; a handler of
//! this build that says otherwise stops the pass over them (`Outcome::breach`).
//!
//! Large files v2 are swept by the same pass: the roots are the `lf_refs` of
//! the latest op of every entity type, known or not, so a client that does not
//! understand a future entity still keeps its files. Any unreadable op or
//! manifest aborts the whole pass (fail-closed). Ledger rows for v2 objects
//! store the full storage key, which tells them apart from v1 blob names.
//!
//! The mark is taken twice (spec 9.3, "GC: двухфазная разметка"): the logs
//! are read again before the first delete and between batches of deletes
//! (`Pace`), and an object goes only when it is dead in every read — a
//! content-addressed blob another device took up again and referenced
//! after the first read stays. What this process uploaded or reused lately
//! (`veydan_sync::large_files::touch`) stays too, its grace started again.
//! A pass whose storage does not list the log of a device this one has read
//! (a folder a cloud client has not fully downloaded) deletes nothing. The
//! latest ops whose blobs are not all in the vault are kept in
//! `MISSING_KEY`, for the handler that can upload them again.
//!
//! Runs on every platform, phones too (the owner, 2026-12-04): a user who
//! has only phones frees the storage of what was deleted. Nothing here
//! depends on the platform; what does is the registry. A phone registers
//! fewer types than a desktop (`setting`, `pw_history`, the browser and ssh
//! of Space): all of them are in [`NO_V1_BLOBS`] but `profile_snapshot`,
//! so a phone collects the blobs of format v1 beside a desktop too, unless
//! the vault holds snapshots of profiles — those Space on a computer
//! collects — and large files v2 everywhere.
//! A pass that stops halfway (the app killed) leaves the ledger behind the
//! storage, never ahead: a row whose object is gone is forgotten by the next
//! pass, a candidate not yet written waits a whole grace again.

use crate::{state, Registry};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite};
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};
use veydan_core::{settings, AppError, CmdResult};
use veydan_sync::large_files::{self, GcRoots};
use veydan_sync::{refs_from_payload, Engine, Hlc, LargeFileStore, Op, SyncError};

pub(crate) const GRACE_MS: i64 = 24 * 60 * 60 * 1000;
const INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;

pub const LAST_RUN_KEY: &str = "sync_gc_last";
pub const BLOBS_TOTAL_KEY: &str = "sync_gc_blobs_total";
pub const REMOVED_KEY: &str = "sync_gc_removed";
pub const LF_TOTAL_KEY: &str = "sync_gc_lf_total";
pub const LF_REMOVED_KEY: &str = "sync_gc_lf_removed";
/// JSON list of `MissingRef`: what the last pass found referenced and gone.
pub const MISSING_KEY: &str = "sync_gc_missing";

/// The entity types whose ops keep no blob of format v1 — table rows, and
/// handlers whose `blob_refs` is always empty — in every build, released or
/// to come, whoever registers them (spec 9.2, rule 2). A build that does
/// not register one of them still knows what its ops keep: no blob of
/// format v1, while their `lf_refs` are roots as every type's are. So an
/// op of one does not stop the pass over the blobs of format v1, and a
/// phone beside a computer, or Notes beside Pass, collects them.
///
/// Every build carries the list as it was built, so a type here never
/// gains a reference to a blob of format v1 and never leaves the list; a
/// new kind of file goes as a large file v2, or under a new type outside
/// it. A type joins only if no build ever kept a blob of format v1 for it
/// (checked in the history of every handler of it, `git log -S blob_refs`).
/// A handler of this build that names one for a type here stops the pass
/// over them all ([`Outcome::breach`]).
pub const NO_V1_BLOBS: &[&str] = &[
    // The system entities.
    "label",
    "password_vault",
    "setting",
    // The notes: the catalog and the meta rows, and the attachments that
    // are large files v2 (their handler keeps the blob of `note_attachment`
    // alone).
    "note_attachment_v2",
    "note_folder",
    "note_meta",
    "note_smart_view",
    "note_tag",
    // Pass.
    "password",
    "pw_history",
    "totp",
    // The browser of Space: its rows, and the leases of the profile files
    // (their handler keeps the blobs of `profile_snapshot` alone).
    "profile",
    "profile_lease",
    "proxy",
    "workspace",
    "workspace_column",
    // The ssh of Space.
    "ssh_connection",
    "ssh_key",
    // The archive of the messenger: secrets in the op, segments as large
    // files v2.
    "messenger_secret",
    "messenger_segment",
];

/// The entity types whose ops keep blobs of format v1: the three of 4.0.7
/// (spec 9.5, «Ссылки на блобы»). Only a build that registers one judges
/// its ops; one that does not keeps every blob of format v1 while an op of
/// it is in the vault.
pub const V1_BLOBS: &[&str] = &["note", "note_attachment", "profile_snapshot"];

/// An op of `entity` keeps no blob of format v1, whoever wrote it.
fn keeps_no_v1_blobs(entity: &str) -> bool {
    NO_V1_BLOBS.contains(&entity) && !V1_BLOBS.contains(&entity)
}

/// Every type `registry` registers is in one of [`NO_V1_BLOBS`] and
/// [`V1_BLOBS`], and in one only (`Registry::check_v1_classes`).
pub(crate) fn check_v1_classes(registry: &Registry) -> Result<(), String> {
    let mut wrong = Vec::new();
    for entity in registry.entities() {
        match (NO_V1_BLOBS.contains(&entity), V1_BLOBS.contains(&entity)) {
            (true, false) | (false, true) => {}
            (false, false) => wrong.push(format!(
                "`{entity}` is in neither gc::NO_V1_BLOBS nor gc::V1_BLOBS"
            )),
            (true, true) => wrong.push(format!(
                "`{entity}` is in both gc::NO_V1_BLOBS and gc::V1_BLOBS"
            )),
        }
    }
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(wrong.join("; "))
    }
}

/// Every handler of `registry` asked what an op of each type it takes
/// keeps, with payloads that name a blob of format v1 in every field the
/// three types of [`V1_BLOBS`] use (`blob`, `parents`, `manifest_blob` and
/// the manifest it names, `files`, `lf`, `lf_refs`): a type of
/// [`NO_V1_BLOBS`] gets none back and does not fail, a type of
/// [`V1_BLOBS`] gets some back from one of them, or the probe has missed a
/// field (`Registry::check_no_v1_blob_refs`). The vault is a folder of its
/// own under the temporary directory, removed after.
pub(crate) async fn check_no_v1_blob_refs(registry: &Registry) -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!(
        "veydan-v1-probe-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let result = probe_v1_blob_refs(registry, &dir).await;
    let _ = std::fs::remove_dir_all(&dir);
    result
}

async fn probe_v1_blob_refs(registry: &Registry, dir: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let engine = Engine::with_key(
        Box::new(veydan_sync::LocalDir::new(dir)),
        &veydan_sync::Vmk([7; 32]),
        "v1-probe",
        "v1-probe",
    );
    let body = b"a file";
    let file = engine.put_blob(body).await.map_err(|e| e.to_string())?;
    let listed = serde_json::json!([{
        "path": "a",
        "blob": file,
        "size": body.len(),
        "hash": veydan_sync::sha256_hex(body),
    }]);
    let manifest = serde_json::json!({ "files": listed }).to_string();
    let manifest_blob = engine
        .put_blob(manifest.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let payload = |files: serde_json::Value| {
        serde_json::json!({
            "blob": file,
            "parents": [file],
            "manifest_blob": manifest_blob,
            "files": files,
            "lf": { "manifest_id": manifest_blob, "blob": file },
            "lf_refs": [manifest_blob],
            "note_id": "probe",
            "name": "a",
            "size": body.len(),
            "format": "md",
            "title": "probe",
        })
    };
    // `files` is a count in a snapshot and could be a list anywhere.
    let probes = [payload(serde_json::json!(1)), payload(listed)];
    let mut clock = veydan_sync::HlcClock::new("v1-probe", None);
    let mut wrong = Vec::new();
    for entity in registry.entities() {
        let Some(handler) = registry.handler_of(entity) else {
            continue;
        };
        let mut named = false;
        for payload in &probes {
            let op = Op {
                entity_type: entity.to_string(),
                entity_id: "probe".into(),
                hlc: clock.now(),
                deleted: false,
                payload: payload.clone(),
            };
            match handler.blob_refs(&engine, &op).await {
                Ok(refs) if keeps_no_v1_blobs(entity) && !refs.is_empty() => wrong.push(format!(
                    "the handler of `{entity}`, a type of gc::NO_V1_BLOBS, names blobs of format v1: {refs:?}"
                )),
                Ok(refs) => named |= !refs.is_empty(),
                Err(e) if keeps_no_v1_blobs(entity) => {
                    wrong.push(format!("the handler of `{entity}` fails: {e}"))
                }
                Err(_) => {}
            }
        }
        if V1_BLOBS.contains(&entity) && !named {
            wrong.push(format!(
                "the handler of `{entity}`, a type of gc::V1_BLOBS, names no blob of the probe: it misses a field"
            ));
        }
    }
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(wrong.join("; "))
    }
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub blobs_total: usize,
    pub removed: usize,
    /// v2 manifests + chunks after the pass.
    pub lf_total: usize,
    pub lf_removed: usize,
    /// Entity types in the vault this build neither registers nor finds in
    /// [`NO_V1_BLOBS`]; while there are any, no blob of format v1 is deleted.
    pub unknown: Vec<String>,
    /// Types of [`NO_V1_BLOBS`] an op of which this build's handler says
    /// keeps a blob of format v1: the list is broken, and no blob of format
    /// v1 is deleted.
    pub breach: Vec<String>,
}

/// How often a pass reads the logs again while it deletes: before the first
/// delete, then after `every` deletes or `after` since the last read,
/// whichever comes first.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    pub every: usize,
    pub after: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            every: 256,
            after: Duration::from_secs(30),
        }
    }
}

/// The latest op of an entity that names a blob of format v1 the vault no
/// longer holds, or whose blobs could not be read at all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MissingRef {
    pub entity_type: String,
    pub entity_id: String,
    pub hlc: Hlc,
}

/// What the last pass found missing; empty before the first one.
pub async fn missing_refs(db: &Pool<Sqlite>) -> Vec<MissingRef> {
    settings::get(db, MISSING_KEY)
        .await
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// Once a day.
pub async fn due(db: &Pool<Sqlite>) -> bool {
    let last: i64 = settings::get(db, LAST_RUN_KEY)
        .await
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    now_ms() - last >= INTERVAL_MS
}

/// Blobs an op keeps alive: its handler knows. Table rows keep none.
async fn blob_refs(registry: &Registry, engine: &Engine, op: &Op) -> CmdResult<Vec<String>> {
    if op.deleted {
        return Ok(Vec::new());
    }
    match registry.handler_of(&op.entity_type) {
        Some(handler) => handler.blob_refs(engine, op).await,
        None => Ok(Vec::new()),
    }
}

/// Manifest ids every non-deleted op keeps alive, regardless of entity type.
fn large_file_roots(ops: &[Op]) -> BTreeSet<String> {
    ops.iter()
        .filter(|op| !op.deleted)
        .flat_map(|op| refs_from_payload(&op.payload))
        .collect()
}

/// What the latest ops keep alive, by every read of the logs in one pass:
/// an object live in any of them is live.
struct Marks<'a> {
    engine: &'a Engine,
    registry: &'a Registry,
    pace: Pace,
    /// The latest op of each entity already read, by its HLC.
    seen: HashMap<(String, String), Hlc>,
    /// Blobs of format v1.
    live: BTreeSet<String>,
    /// Manifest ids of large files v2.
    roots: BTreeSet<String>,
    unknown: BTreeSet<String>,
    breach: BTreeSet<String>,
    /// The blobs each op of the first read names; `None`: not readable.
    refs: Vec<(MissingRef, Option<Vec<String>>)>,
    /// The last read of the sweep; `None` before the first delete.
    read_at: Option<Instant>,
    since_read: usize,
}

impl<'a> Marks<'a> {
    fn new(engine: &'a Engine, registry: &'a Registry, pace: Pace) -> Self {
        Self {
            engine,
            registry,
            pace,
            seen: HashMap::new(),
            live: BTreeSet::new(),
            roots: BTreeSet::new(),
            unknown: BTreeSet::new(),
            breach: BTreeSet::new(),
            refs: Vec::new(),
            read_at: None,
            since_read: 0,
        }
    }

    /// Reads every log and adds what its latest ops keep. Returns the first
    /// error of a handler: the op is in `refs` without blobs.
    async fn read(&mut self) -> CmdResult<Option<String>> {
        let ops = self
            .engine
            .all_latest_ops()
            .await
            .map_err(AppError::other)?;
        let known: BTreeSet<&str> = self.registry.entities().into_iter().collect();
        self.unknown.extend(
            ops.iter()
                .map(|op| op.entity_type.as_str())
                .filter(|entity| !known.contains(entity) && !keeps_no_v1_blobs(entity))
                .map(str::to_string),
        );
        self.roots.extend(large_file_roots(&ops));
        if !self.unknown.is_empty() {
            return Ok(None);
        }
        let mut failed = None;
        for op in ops {
            let entity = (op.entity_type.clone(), op.entity_id.clone());
            if self.seen.get(&entity) == Some(&op.hlc) {
                continue;
            }
            let at = MissingRef {
                entity_type: op.entity_type.clone(),
                entity_id: op.entity_id.clone(),
                hlc: op.hlc.clone(),
            };
            match blob_refs(self.registry, self.engine, &op).await {
                Ok(refs) if refs.is_empty() => {}
                Ok(refs) => {
                    // A build that does not register the type would take
                    // these blobs for garbage: none goes, here either.
                    if keeps_no_v1_blobs(&op.entity_type) {
                        self.breach.insert(op.entity_type.clone());
                    }
                    self.live.extend(refs.iter().cloned());
                    self.refs.push((at, Some(refs)));
                }
                Err(e) => {
                    failed.get_or_insert_with(|| e.to_string());
                    self.refs.push((at, None));
                }
            }
            self.seen.insert(entity, op.hlc);
        }
        Ok(failed)
    }

    /// No blob of format v1 may go: a type in the vault this build cannot
    /// judge, or a type of [`NO_V1_BLOBS`] whose handler names one.
    fn v1_stopped(&self) -> bool {
        !self.unknown.is_empty() || !self.breach.is_empty()
    }

    /// Before a delete: the logs are read again when the pace says so.
    /// Returns whether they were.
    async fn before_delete(&mut self) -> CmdResult<bool> {
        let again = match self.read_at {
            None => true,
            Some(at) => at.elapsed() >= self.pace.after || self.since_read >= self.pace.every,
        };
        if again {
            if let Some(e) = self.read().await? {
                return Err(AppError::other(e));
            }
            self.read_at = Some(Instant::now());
            self.since_read = 0;
        }
        self.since_read += 1;
        Ok(again)
    }
}

#[async_trait::async_trait]
impl GcRoots for Marks<'_> {
    async fn recheck(&mut self) -> veydan_sync::Result<Option<BTreeSet<String>>> {
        match self.before_delete().await {
            Ok(true) => Ok(Some(self.roots.clone())),
            Ok(false) => Ok(None),
            Err(e) => Err(SyncError::Storage(e.to_string())),
        }
    }
}

/// The ops of the first read whose blobs are not all in `all`, for
/// `missing_refs`.
async fn record_missing(
    db: &Pool<Sqlite>,
    marks: &Marks<'_>,
    all: &BTreeSet<String>,
) -> CmdResult<()> {
    let missing: Vec<&MissingRef> = marks
        .refs
        .iter()
        .filter(|(_, refs)| match refs {
            Some(refs) => refs.iter().any(|b| !all.contains(b)),
            None => true,
        })
        .map(|(at, _)| at)
        .collect();
    let json = serde_json::to_string(&missing).map_err(AppError::other)?;
    settings::set(db, MISSING_KEY, &json).await
}

/// Every log this device has read must be in the listing: a folder a cloud
/// client has not fully downloaded hides a device, and every blob only its
/// ops name would look dead.
async fn check_listing(engine: &Engine, db: &Pool<Sqlite>) -> CmdResult<()> {
    let (local, _) = state::load_local_state(db).await?;
    let listed: BTreeSet<String> = engine
        .list_device_cards()
        .await
        .map_err(AppError::other)?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let mut read: Vec<&str> = local
        .peers
        .iter()
        .filter(|(_, head)| head.seq > 0)
        .map(|(id, _)| id.as_str())
        .collect();
    if local.own_seq > 0 {
        read.push(engine.device_id());
    }
    let mut absent: Vec<&str> = read
        .into_iter()
        .filter(|id| !listed.contains(*id))
        .collect();
    if absent.is_empty() {
        return Ok(());
    }
    absent.sort_unstable();
    Err(AppError::other(format!(
        "the storage lists no log of {}, which this device has read: it is not whole here, nothing is deleted",
        absent.join(", ")
    )))
}

/// One GC pass. Fails (and changes nothing) when some device's log is not fully readable.
pub async fn run(engine: &Engine, db: &Pool<Sqlite>, registry: &Registry) -> CmdResult<Outcome> {
    run_paced(engine, db, registry, Pace::default()).await
}

/// `run` with the logs read again at `pace` while it deletes.
pub async fn run_paced(
    engine: &Engine,
    db: &Pool<Sqlite>,
    registry: &Registry,
    pace: Pace,
) -> CmdResult<Outcome> {
    check_listing(engine, db).await?;
    let mut marks = Marks::new(engine, registry, pace);
    let failed = marks.read().await?;
    let all = engine.list_blobs().await.map_err(AppError::other)?;
    record_missing(db, &marks, &all).await?;
    if let Some(e) = failed {
        return Err(AppError::other(e));
    }
    marks.refs.clear();

    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT blob, first_seen FROM sync_gc_candidates")
            .fetch_all(db)
            .await
            .map_err(AppError::db)?;
    let (lf_candidates, candidates): (HashMap<String, i64>, HashMap<String, i64>) = rows
        .into_iter()
        .partition(|(k, _)| LargeFileStore::is_v2_key(k));
    let now = now_ms();
    large_files::forget_touches_before(now - GRACE_MS);
    let mut outcome = Outcome {
        blobs_total: all.len(),
        ..Default::default()
    };

    // v2 first: it is fail-closed and must not run after v1 already deleted objects.
    let store = engine
        .large_files(Default::default())
        .map_err(AppError::other)?;
    let roots = marks.roots.clone();
    let lf = store
        .gc_with_complete_root_set(&roots, &lf_candidates, now, GRACE_MS, &mut marks)
        .await
        .map_err(AppError::other)?;
    // Forgotten first: a key in both starts its grace again.
    for key in &lf.forgotten {
        forget(db, key).await?;
    }
    for (key, first_seen) in &lf.remembered {
        remember(db, key, *first_seen).await?;
    }
    outcome.lf_removed = lf.removed.len();
    outcome.lf_total = lf.manifests_total + lf.chunks_total - lf.removed.len();

    // Blobs only an op of an unknown type names would look dead: the pass
    // over them waits, its candidates as they are, for a build that knows
    // every type. A broken list waits the same, for a build that mends it.
    if !marks.v1_stopped() {
        outcome.removed = sweep(engine, db, &all, &mut marks, candidates, now).await?;
    }
    outcome.unknown = marks.unknown.iter().cloned().collect();
    outcome.breach = marks.breach.iter().cloned().collect();

    outcome.blobs_total -= outcome.removed;
    settings::set(db, LAST_RUN_KEY, &now.to_string()).await?;
    settings::set(db, BLOBS_TOTAL_KEY, &outcome.blobs_total.to_string()).await?;
    settings::set(db, REMOVED_KEY, &outcome.removed.to_string()).await?;
    settings::set(db, LF_TOTAL_KEY, &outcome.lf_total.to_string()).await?;
    settings::set(db, LF_REMOVED_KEY, &outcome.lf_removed.to_string()).await?;
    Ok(outcome)
}

/// The pass over the blobs of format v1. Returns how many it deleted.
async fn sweep(
    engine: &Engine,
    db: &Pool<Sqlite>,
    all: &BTreeSet<String>,
    marks: &mut Marks<'_>,
    mut candidates: HashMap<String, i64>,
    now: i64,
) -> CmdResult<usize> {
    let touched = |blob: &str| large_files::touched_since(blob, now - GRACE_MS);
    let mut due = Vec::new();
    for blob in all {
        if marks.live.contains(blob) {
            if candidates.remove(blob).is_some() {
                forget(db, blob).await?;
            }
            continue;
        }
        match candidates.remove(blob) {
            Some(_) if touched(blob) => {
                forget(db, blob).await?;
                remember(db, blob, now).await?;
            }
            Some(first_seen) if now - first_seen >= GRACE_MS => due.push(blob),
            Some(_) => {}
            None => remember(db, blob, now).await?,
        }
    }
    // Whatever is left was deleted by another device.
    for blob in candidates.keys() {
        forget(db, blob).await?;
    }
    // What was dead at the first read must be dead at the last one.
    let mut removed = 0;
    for blob in due {
        marks.before_delete().await?;
        if marks.v1_stopped() {
            break;
        }
        if marks.live.contains(blob) {
            forget(db, blob).await?;
            continue;
        }
        if touched(blob) {
            forget(db, blob).await?;
            remember(db, blob, now).await?;
            continue;
        }
        engine.delete_blob(blob).await.map_err(AppError::other)?;
        forget(db, blob).await?;
        removed += 1;
    }
    Ok(removed)
}

async fn remember(db: &Pool<Sqlite>, blob: &str, first_seen: i64) -> CmdResult<()> {
    sqlx::query("INSERT OR IGNORE INTO sync_gc_candidates (blob, first_seen) VALUES (?, ?)")
        .bind(blob)
        .bind(first_seen)
        .execute(db)
        .await
        .map_err(AppError::db)?;
    Ok(())
}

/// Start the grace periods over: the data whose blobs were candidates is
/// gone from this device, as when the demo data replaces everything. The
/// positions in the logs and the states of rows stay, so the next cycle
/// publishes the tombstones of what disappeared.
pub async fn forget_candidates(db: &Pool<Sqlite>) -> CmdResult<()> {
    sqlx::query("DELETE FROM sync_gc_candidates")
        .execute(db)
        .await
        .map_err(AppError::db)?;
    Ok(())
}

async fn forget(db: &Pool<Sqlite>, blob: &str) -> CmdResult<()> {
    sqlx::query("DELETE FROM sync_gc_candidates WHERE blob = ?")
        .bind(blob)
        .execute(db)
        .await
        .map_err(AppError::db)?;
    Ok(())
}

/// The pass as every platform runs it (it is no longer under `cfg(desktop)`):
/// a vault of one device whose files are blobs of format v1 and large files
/// v2, as the notes keep theirs.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Handler, Plan, Step};
    use serde_json::{json, Value};
    use veydan_core::db;
    use veydan_sync::{
        CancelFlag, HlcClock, LargeFileConfig, LargeFileRef, LocalDir, LocalState, PathSource, Vmk,
    };

    /// Ops of its types name their blob of format v1 in `blob`, as a note
    /// does: `file`, a type of neither list, as a product's own; or a type
    /// of `NO_V1_BLOBS`, as a build that breaks the list.
    struct Files(&'static [&'static str]);

    #[async_trait::async_trait]
    impl Handler for Files {
        fn entities(&self) -> &'static [&'static str] {
            self.0
        }

        async fn blob_refs(&self, _engine: &Engine, op: &Op) -> CmdResult<Vec<String>> {
            Ok(op
                .payload
                .get("blob")
                .and_then(Value::as_str)
                .map(str::to_string)
                .into_iter()
                .collect())
        }
    }

    const ROWS: &[&str] = &["password_vault", "setting", "label"];
    const PLAN: Plan = Plan {
        collect: &[
            Step::rows("rows", None, "app", ROWS),
            Step::handler("files", None, "files"),
            Step::handler("broken", None, "broken"),
        ],
        apply: &[
            Step::rows("rows", None, "app", ROWS),
            Step::handler("files", None, "files"),
            Step::handler("broken", None, "broken"),
        ],
        late: &[],
    };

    /// The system entities and `file`.
    fn files() -> Registry {
        let mut registry = Registry::new();
        registry.add("files", |registry| {
            registry.handler("files", Files(&["file"]))
        });
        registry.finish(&PLAN).unwrap()
    }

    /// `files`, and a handler that names blobs of format v1 for `note_meta`,
    /// a type of `NO_V1_BLOBS`.
    fn broken() -> Registry {
        let mut registry = Registry::new();
        registry.add("files", |registry| {
            registry.handler("files", Files(&["file"]));
            registry.handler("broken", Files(&["note_meta"]));
        });
        registry.finish(&PLAN).unwrap()
    }

    struct Vault {
        dir: tempfile::TempDir,
        db: Pool<Sqlite>,
        engine: Engine,
        registry: Registry,
        local: LocalState,
        clock: HlcClock,
    }

    impl Vault {
        async fn new() -> Self {
            Self::of(files()).await
        }

        /// A vault whose device syncs what `registry` registers.
        async fn of(registry: Registry) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let db = db::open(
                &dir.path().join(db::DB_FILE),
                &[veydan_core::SCHEMA, crate::SCHEMA],
            )
            .await
            .unwrap();
            let storage = dir.path().join("vault");
            std::fs::create_dir_all(&storage).unwrap();
            let engine = Engine::with_key(
                Box::new(LocalDir::new(storage)),
                &Vmk([7; 32]),
                "vault-gc",
                "phone",
            );
            Self {
                dir,
                db,
                engine,
                registry,
                local: LocalState::default(),
                clock: HlcClock::new("phone", None),
            }
        }

        /// One op published, and the position of the own log kept, as a
        /// cycle keeps it.
        async fn publish(&mut self, entity: &str, id: &str, payload: Option<Value>) {
            let op = Op {
                entity_type: entity.into(),
                entity_id: id.into(),
                hlc: self.clock.now(),
                deleted: payload.is_none(),
                payload: payload.unwrap_or_else(|| json!({})),
            };
            self.engine.push(&mut self.local, vec![op]).await.unwrap();
            state::save_own_state(&self.db, &self.local, &self.clock.last())
                .await
                .unwrap();
        }

        /// A large file v2 in the vault; the touch of this upload is
        /// forgotten, as by another process.
        async fn upload(&self, body: &[u8]) -> LargeFileRef {
            let path = self.dir.path().join("upload.bin");
            std::fs::write(&path, body).unwrap();
            let lf = self
                .engine
                .large_files(LargeFileConfig::default())
                .unwrap()
                .upload(
                    &PathSource::new(&path).unwrap(),
                    &|_| {},
                    &CancelFlag::default(),
                )
                .await
                .unwrap();
            large_files::forget_touches_before(i64::MAX);
            lf
        }

        async fn holds(&self, lf: &LargeFileRef) -> bool {
            self.engine
                .large_files(LargeFileConfig::default())
                .unwrap()
                .inspect(lf)
                .await
                .is_ok()
        }

        async fn run(&self) -> Outcome {
            run(&self.engine, &self.db, &self.registry).await.unwrap()
        }

        async fn candidates(&self) -> BTreeSet<String> {
            sqlx::query_scalar("SELECT blob FROM sync_gc_candidates")
                .fetch_all(&self.db)
                .await
                .unwrap()
                .into_iter()
                .collect()
        }

        /// A grace period goes by.
        async fn a_day_later(&self) {
            sqlx::query("UPDATE sync_gc_candidates SET first_seen = first_seen - ?")
                .bind(GRACE_MS)
                .execute(&self.db)
                .await
                .unwrap();
        }
    }

    /// A file deleted (its tombstone published) is marked by the first pass,
    /// kept by a pass within the grace and deleted by the first one after
    /// it: its blob, the manifest and the chunks of its large file, and
    /// nothing a live op names.
    #[tokio::test]
    async fn a_deleted_file_goes_a_grace_after_the_pass_that_marked_it() {
        let mut vault = Vault::new().await;
        let kept = vault.engine.put_blob(b"kept").await.unwrap();
        let deleted = vault.engine.put_blob(b"deleted").await.unwrap();
        let kept_lf = vault.upload(b"a large file that stays").await;
        let deleted_lf = vault.upload(b"a large file that goes").await;
        vault
            .publish(
                "file",
                "a",
                Some(json!({ "blob": kept, "lf_refs": [kept_lf.manifest_id] })),
            )
            .await;
        vault
            .publish(
                "file",
                "b",
                Some(json!({ "blob": deleted, "lf_refs": [deleted_lf.manifest_id] })),
            )
            .await;
        vault.publish("file", "b", None).await;

        let first = vault.run().await;
        assert!(first.unknown.is_empty(), "{:?}", first.unknown);
        assert_eq!((first.removed, first.lf_removed), (0, 0));
        let marked = vault.candidates().await;
        assert!(marked.contains(&deleted), "{marked:?}");
        assert!(!marked.contains(&kept), "{marked:?}");
        let marked_lf: Vec<&String> = marked
            .iter()
            .filter(|k| LargeFileStore::is_v2_key(k))
            .collect();
        // The manifest of the deleted file and at least one chunk.
        assert!(marked_lf.len() >= 2, "{marked:?}");
        assert!(
            marked_lf.iter().all(|k| !k.ends_with(&kept_lf.manifest_id)),
            "{marked:?}"
        );
        assert!(!due(&vault.db).await, "once a day");

        let within = vault.run().await;
        assert_eq!((within.removed, within.lf_removed), (0, 0));
        assert_eq!(vault.candidates().await, marked);

        vault.a_day_later().await;
        let after = vault.run().await;
        assert_eq!(after.removed, 1);
        assert_eq!(after.lf_removed, marked_lf.len());
        assert_eq!(
            vault.engine.list_blobs().await.unwrap(),
            BTreeSet::from([kept])
        );
        assert!(vault.holds(&kept_lf).await);
        assert!(!vault.holds(&deleted_lf).await);
        assert!(vault.candidates().await.is_empty());
    }

    /// The cards of the devices (`card.bin`, platform-spec 9.8) are no
    /// part of the collection: a device whose only object is a card does
    /// not stop it, and a pass deletes no card and nothing a live op names.
    #[tokio::test]
    async fn the_cards_of_the_devices_change_nothing_of_the_collection() {
        let mut vault = Vault::new().await;
        let kept = vault.engine.put_blob(b"kept").await.unwrap();
        let deleted = vault.engine.put_blob(b"deleted").await.unwrap();
        vault.publish("file", "a", Some(json!({ "blob": kept }))).await;
        vault.publish("file", "b", Some(json!({ "blob": deleted }))).await;
        vault.publish("file", "b", None).await;
        let card = veydan_sync::DeviceCard::new(Some(1), 1, 1, "", Vec::new());
        vault.engine.write_device_card(&card).await.unwrap();
        let storage = vault.dir.path().join("vault");
        let other = Engine::with_key(Box::new(LocalDir::new(&storage)), &Vmk([7; 32]), "vault-gc", "only-a-card");
        other.write_device_card(&card).await.unwrap();

        vault.run().await;
        vault.a_day_later().await;
        let after = vault.run().await;
        assert_eq!(after.removed, 1);
        assert_eq!(vault.engine.list_blobs().await.unwrap(), BTreeSet::from([kept]));
        for device in ["phone", "only-a-card"] {
            assert_eq!(vault.engine.read_device_card(device).await.unwrap(), Some(card.clone()), "{device}");
        }
    }

    /// Spec 9.2, rule 2, on every platform: a phone does not register what
    /// only a desktop syncs. While an op of a type this build neither
    /// registers nor finds in `NO_V1_BLOBS` is in the vault, no blob of
    /// format v1 goes — not the one only that op names, not one nothing
    /// names, not one a tombstone of a known type freed — and none is
    /// marked; an op of a listed type beside it changes nothing. Large files
    /// v2 are kept by the `lf_refs` of every type, known or not, and one
    /// nothing names goes.
    #[tokio::test]
    async fn an_op_of_a_type_this_build_does_not_register_keeps_every_blob() {
        let mut vault = Vault::new().await;
        vault
            .publish("password", "pw", Some(json!({ "title": "a login" })))
            .await;
        let snapshot = vault.engine.put_blob(b"files of a profile").await.unwrap();
        let orphan = vault.engine.put_blob(b"named by nothing").await.unwrap();
        let freed = vault.engine.put_blob(b"a deleted file").await.unwrap();
        let segment = vault.upload(b"a segment of the archive").await;
        let orphan_lf = vault.upload(b"a large file nothing names").await;
        vault
            .publish(
                "profile_snapshot",
                "p",
                Some(json!({ "manifest_blob": snapshot })),
            )
            .await;
        vault
            .publish(
                "from_a_newer_build",
                "s",
                Some(json!({ "lf_refs": [segment.manifest_id] })),
            )
            .await;
        vault
            .publish("file", "f", Some(json!({ "blob": freed })))
            .await;
        vault.publish("file", "f", None).await;

        let mut lf_removed = 0;
        for _ in 0..3 {
            let outcome = vault.run().await;
            assert_eq!(outcome.unknown, ["from_a_newer_build", "profile_snapshot"]);
            assert_eq!(outcome.removed, 0);
            lf_removed += outcome.lf_removed;
            vault.a_day_later().await;
        }
        // The manifest of the file nothing names and at least one chunk.
        assert!(lf_removed >= 2, "{lf_removed}");
        assert_eq!(
            vault.engine.list_blobs().await.unwrap(),
            BTreeSet::from([snapshot, orphan, freed])
        );
        assert!(vault.holds(&segment).await);
        assert!(!vault.holds(&orphan_lf).await);
        let v1_marked: Vec<String> = vault
            .candidates()
            .await
            .into_iter()
            .filter(|k| !LargeFileStore::is_v2_key(k))
            .collect();
        assert!(v1_marked.is_empty(), "{v1_marked:?}");
    }

    /// Spec 9.2, rule 2: a phone beside a computer, Notes beside Pass. The
    /// vault holds ops of types of `NO_V1_BLOBS` this build does not
    /// register — rows of pass, a segment of the archive of the messenger —
    /// and the pass goes as in a vault of its own types: the blob of a
    /// deleted file goes a grace after the pass that marked it, the blob a
    /// live op of its own names stays. A listed type keeps no blob of format
    /// v1 whatever its payload names, as every build that registers it
    /// says; its `lf_refs` keep its large file.
    #[tokio::test]
    async fn a_type_listed_as_keeping_no_blobs_does_not_stop_the_pass() {
        let mut vault = Vault::new().await;
        for entity in ["totp", "password", "messenger_segment"] {
            assert!(NO_V1_BLOBS.contains(&entity));
            assert!(!vault.registry.entities().contains(&entity), "{entity}");
        }
        let kept = vault.engine.put_blob(b"kept").await.unwrap();
        let deleted = vault.engine.put_blob(b"deleted").await.unwrap();
        let in_a_row = vault.engine.put_blob(b"named by a row").await.unwrap();
        let segment = vault.upload(b"a segment of the archive").await;
        vault
            .publish("totp", "t", Some(json!({ "blob": in_a_row })))
            .await;
        vault
            .publish("password", "p", Some(json!({ "title": "a login" })))
            .await;
        vault
            .publish(
                "messenger_segment",
                "s",
                Some(json!({ "lf_refs": [segment.manifest_id] })),
            )
            .await;
        vault
            .publish("file", "a", Some(json!({ "blob": kept })))
            .await;
        vault
            .publish("file", "b", Some(json!({ "blob": deleted })))
            .await;
        vault.publish("file", "b", None).await;

        let first = vault.run().await;
        assert!(first.unknown.is_empty(), "{:?}", first.unknown);
        assert!(first.breach.is_empty(), "{:?}", first.breach);
        assert_eq!(first.removed, 0);
        let v1_marked: BTreeSet<String> = vault
            .candidates()
            .await
            .into_iter()
            .filter(|k| !LargeFileStore::is_v2_key(k))
            .collect();
        assert_eq!(
            v1_marked,
            BTreeSet::from([deleted.clone(), in_a_row.clone()])
        );

        vault.a_day_later().await;
        let after = vault.run().await;
        assert!(after.unknown.is_empty(), "{:?}", after.unknown);
        assert_eq!(after.removed, 2);
        assert_eq!(after.lf_removed, 0);
        assert_eq!(
            vault.engine.list_blobs().await.unwrap(),
            BTreeSet::from([kept])
        );
        assert!(vault.holds(&segment).await);
    }

    /// Fails closed: a handler of this build names a blob of format v1 for
    /// a type of `NO_V1_BLOBS` (`note_meta` here). Every build that does
    /// not register the type would take that blob for garbage, so the list
    /// is broken, and this build deletes no blob of format v1 at all — not
    /// the one it names, not one nothing names, not one a tombstone freed —
    /// marks none and says the type in `breach`. Large files v2 go on.
    #[tokio::test]
    async fn a_handler_that_names_a_blob_for_a_listed_type_stops_the_pass() {
        let mut vault = Vault::of(broken()).await;
        let named = vault.engine.put_blob(b"named by a meta row").await.unwrap();
        let orphan = vault.engine.put_blob(b"named by nothing").await.unwrap();
        let freed = vault.engine.put_blob(b"a deleted file").await.unwrap();
        let orphan_lf = vault.upload(b"a large file nothing names").await;
        vault
            .publish("note_meta", "m", Some(json!({ "blob": named })))
            .await;
        vault
            .publish("file", "f", Some(json!({ "blob": freed })))
            .await;
        vault.publish("file", "f", None).await;

        let mut lf_removed = 0;
        for _ in 0..3 {
            let outcome = vault.run().await;
            assert_eq!(outcome.breach, ["note_meta"]);
            assert!(outcome.unknown.is_empty(), "{:?}", outcome.unknown);
            assert_eq!(outcome.removed, 0);
            lf_removed += outcome.lf_removed;
            vault.a_day_later().await;
        }
        assert!(lf_removed >= 2, "{lf_removed}");
        assert!(!vault.holds(&orphan_lf).await);
        assert_eq!(
            vault.engine.list_blobs().await.unwrap(),
            BTreeSet::from([named, orphan, freed])
        );
        let v1_marked: Vec<String> = vault
            .candidates()
            .await
            .into_iter()
            .filter(|k| !LargeFileStore::is_v2_key(k))
            .collect();
        assert!(v1_marked.is_empty(), "{v1_marked:?}");
        // The names pass `note_meta` (only the test's `file` is unclassed):
        // it is the pass that finds the breach.
        assert_eq!(
            check_v1_classes(&vault.registry).unwrap_err(),
            "`file` is in neither gc::NO_V1_BLOBS nor gc::V1_BLOBS"
        );
    }

    /// The two lists: no type twice, none in both, the system entities in
    /// the list of types without blobs. The check of a registry names a type
    /// in neither list, and passes one whose types are all classed.
    #[test]
    fn every_type_is_on_one_side_of_the_blobs_of_format_v1() {
        let no: BTreeSet<&str> = NO_V1_BLOBS.iter().copied().collect();
        let v1: BTreeSet<&str> = V1_BLOBS.iter().copied().collect();
        assert_eq!(no.len(), NO_V1_BLOBS.len());
        assert_eq!(v1.len(), V1_BLOBS.len());
        assert!(no.is_disjoint(&v1), "{:?}", no.intersection(&v1));
        for entity in [
            crate::LABEL_ENTITY,
            crate::SETTING_ENTITY,
            crate::VAULT_KEY_ENTITY,
        ] {
            assert!(keeps_no_v1_blobs(entity), "{entity}");
        }
        for entity in V1_BLOBS {
            assert!(!keeps_no_v1_blobs(entity), "{entity}");
        }

        let system = Registry::new().finish(&PLAN).unwrap();
        check_v1_classes(&system).unwrap();
        assert_eq!(
            check_v1_classes(&files()).unwrap_err(),
            "`file` is in neither gc::NO_V1_BLOBS nor gc::V1_BLOBS"
        );
    }

    /// The probe of the handlers: one that names the blob of `blob` for a
    /// type of `NO_V1_BLOBS` fails it; one that names it for a type of
    /// `V1_BLOBS` passes, one that names nothing for such a type fails it
    /// (the probe would miss its field); a type of neither list, and the
    /// tables, are not asked.
    #[tokio::test]
    async fn the_probe_of_the_handlers_finds_a_listed_type_that_names_a_blob() {
        files().check_no_v1_blob_refs().await.unwrap();
        let err = broken().check_no_v1_blob_refs().await.unwrap_err();
        assert!(err.contains("`note_meta`, a type of gc::NO_V1_BLOBS"), "{err}");

        /// A handler of `note_attachment` that names no blob.
        struct Silent;
        #[async_trait::async_trait]
        impl Handler for Silent {
            fn entities(&self) -> &'static [&'static str] {
                &["note_attachment"]
            }
        }
        const NOTES: Plan = Plan {
            collect: &[
                Step::rows("rows", None, "app", ROWS),
                Step::handler("notes", None, "notes"),
                Step::handler("silent", None, "silent"),
            ],
            apply: &[
                Step::rows("rows", None, "app", ROWS),
                Step::handler("notes", None, "notes"),
                Step::handler("silent", None, "silent"),
            ],
            late: &[],
        };
        let mut registry = Registry::new();
        registry.add("notes", |registry| {
            registry.handler("notes", Files(&["note"]));
        });
        registry.finish(&NOTES).unwrap().check_no_v1_blob_refs().await.unwrap();
        let mut registry = Registry::new();
        registry.add("notes", |registry| {
            registry.handler("notes", Files(&["note"]));
            registry.handler("silent", Silent);
        });
        let err = registry
            .finish(&NOTES)
            .unwrap()
            .check_no_v1_blob_refs()
            .await
            .unwrap_err();
        assert!(err.contains("`note_attachment`, a type of gc::V1_BLOBS"), "{err}");
    }

    /// A pass the app was killed in leaves the ledger behind the storage:
    /// a row of an object it already deleted, a row of a blob that is live
    /// again (or was, while a phone was away for weeks). The next pass
    /// forgets both and deletes nothing.
    #[tokio::test]
    async fn the_ledger_of_a_pass_that_stopped_halfway_deletes_nothing() {
        let mut vault = Vault::new().await;
        let live = vault.engine.put_blob(b"live").await.unwrap();
        vault
            .publish("file", "a", Some(json!({ "blob": live })))
            .await;
        for key in [live.as_str(), "deleted-by-the-pass-that-stopped"] {
            remember(&vault.db, key, 0).await.unwrap();
        }

        let outcome = vault.run().await;
        assert_eq!((outcome.removed, outcome.lf_removed), (0, 0));
        assert_eq!(
            vault.engine.list_blobs().await.unwrap(),
            BTreeSet::from([live])
        );
        assert!(vault.candidates().await.is_empty());
    }
}
