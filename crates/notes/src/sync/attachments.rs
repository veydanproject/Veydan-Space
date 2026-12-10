// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Note attachments as a sync entity. Each file under `attachments/<note_id>/`
//! is one logical entity `<note_id>/<name>` that travels in one of two forms:
//!
//! - `note_attachment` (v1): `{ note_id, name, blob, size }`, bytes in one blob;
//! - `note_attachment_v2`: `{ note_id, name, size, lf: LargeFileRef, lf_refs: [manifest_id] }`,
//!   bytes as large-file chunks. Old clients ignore the unknown entity type.
//!
//! The notes policy picks the form per file (size threshold). Both forms share
//! one sync state row and are reconciled by HLC (LWW, no merge). A tombstone
//! uses the form of the last published version so old clients see v1 deletes.

use super::config::load_config;
use super::notes::{docs_dir, valid_id, write_raw};
use super::state::{
    load_attachment_state, load_attachment_states, load_deferred_attachments,
    save_attachment_state, AttachmentSyncState,
};
use super::SyncManager;
use crate::{
    attachments_dir_for, is_staging_name, load_attachment_policy, resolve_note_abs_path,
    safe_file_name, unique_path, NoteAttachmentPolicy, NotesState,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter};
use veydan_core::Core;
use veydan_core::{AppError, CmdResult};
use veydan_sync::{
    sha256_hex, Engine, Hlc, HlcClock, LargeFileRef, LargeFileStore, Op, PathSink, PathSource,
    Progress, SyncError,
};
use veydan_sync_host::{Collected, Cycle, Handler, Host};

use crate::attachments_clean::{file_key, record_tombstoned, FileId, HistoryLinks, Known};

pub const ENTITY: &str = "note_attachment";
pub const ENTITY_V2: &str = "note_attachment_v2";
pub const EVENT_CHANGED: &str = "notes://attachments-changed";
/// The automatic clean removed files: its `AutoClean` (the files, the
/// orphans still counting their days).
pub const EVENT_CLEANED: &str = "notes://attachments-cleaned";
/// Per-file transfer progress for the editor UI.
pub const EVENT_TRANSFER: &str = "notes://attachment-transfer";
/// `head_blob` marker for a v2 head: `lf:<manifest_id>`.
const LF_HEAD_PREFIX: &str = "lf:";

#[derive(Debug, Default, Serialize, Deserialize)]
struct AttachmentPayload {
    #[serde(default)]
    note_id: String,
    #[serde(default)]
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    blob: String,
    #[serde(default)]
    size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lf: Option<LargeFileRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lf_refs: Vec<String>,
    /// A put: the user keeps this file with no link (`note_attachment_keep`);
    /// every device that applies it keeps it too. Since 2026-12-04; older
    /// builds ignore it (they have no clean).
    #[serde(default, skip_serializing_if = "is_false")]
    keep: bool,
    /// A tombstone: the clean let the file go, no user deleted it. A device
    /// whose user keeps the file keeps it and sends it again. Since
    /// 2026-12-04; older builds ignore it.
    #[serde(default, skip_serializing_if = "is_false")]
    auto: bool,
}

fn is_false(on: &bool) -> bool {
    !*on
}

/// `op` with the flag `keep` or `auto` of its payload set, when `on`.
fn flagged(mut op: Op, flag: &str, on: bool) -> Op {
    if on {
        if let Some(payload) = op.payload.as_object_mut() {
            payload.insert(flag.into(), true.into());
        }
    }
    op
}

#[derive(Debug, Clone, Serialize)]
pub struct TransferEvent {
    pub note_id: String,
    pub name: String,
    /// "up" | "down"
    pub direction: &'static str,
    pub phase: String,
    pub done: u64,
    pub total: Option<u64>,
    pub error: Option<String>,
    pub finished: bool,
}

/// A name is safe when the sanitizer leaves it untouched.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 255 && safe_file_name(name) == name && !is_staging_name(name)
}

fn entity_id(note_id: &str, name: &str) -> String {
    format!("{note_id}/{name}")
}

pub fn transfer_key(note_id: &str, name: &str) -> String {
    entity_id(note_id, name)
}

fn head_for_v2(manifest_id: &str) -> String {
    format!("{LF_HEAD_PREFIX}{manifest_id}")
}

fn is_v2_head(head_blob: &str) -> bool {
    head_blob.starts_with(LF_HEAD_PREFIX)
}

fn op_with(
    entity_type: &str,
    note_id: &str,
    name: &str,
    hlc: Hlc,
    payload: AttachmentPayload,
) -> Op {
    Op {
        entity_type: entity_type.into(),
        entity_id: entity_id(note_id, name),
        hlc,
        deleted: false,
        payload: serde_json::to_value(payload).unwrap_or_default(),
    }
}

fn base_payload(note_id: &str, name: &str) -> AttachmentPayload {
    AttachmentPayload {
        note_id: note_id.into(),
        name: name.into(),
        ..Default::default()
    }
}

fn make_op_v1(note_id: &str, name: &str, hlc: Hlc, blob: String, size: u64) -> Op {
    op_with(
        ENTITY,
        note_id,
        name,
        hlc,
        AttachmentPayload {
            blob,
            size,
            ..base_payload(note_id, name)
        },
    )
}

fn make_op_v2(note_id: &str, name: &str, hlc: Hlc, lf: LargeFileRef) -> Op {
    let payload = AttachmentPayload {
        size: lf.size,
        lf_refs: vec![lf.manifest_id.clone()],
        lf: Some(lf),
        ..base_payload(note_id, name)
    };
    op_with(ENTITY_V2, note_id, name, hlc, payload)
}

fn delete_op(entity_type: &str, note_id: &str, name: &str, hlc: Hlc) -> Op {
    let mut op = op_with(entity_type, note_id, name, hlc, base_payload(note_id, name));
    op.deleted = true;
    op
}

/// Attachment directory: next to the note file, or the default location for a
/// note that has not arrived yet.
async fn attachment_dir(core: &Core, notes: &NotesState, note_id: &str) -> CmdResult<PathBuf> {
    let row: Option<(String,)> = sqlx::query_as("SELECT file_path FROM notes WHERE id = ?")
        .bind(note_id)
        .fetch_optional(&core.db)
        .await
        .map_err(AppError::db)?;
    Ok(match row {
        Some((file_path,)) => attachments_dir_for(
            &resolve_note_abs_path(&core.app_data_dir, &file_path),
            note_id,
        ),
        None => docs_dir(core, notes).join("attachments").join(note_id),
    })
}

/// The note file of a note that has a row, and whether the note is in the trash.
type NoteHead = (PathBuf, bool);

async fn note_head(core: &Core, note_id: &str) -> CmdResult<Option<NoteHead>> {
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT file_path, deleted FROM notes WHERE id = ?")
            .bind(note_id)
            .fetch_optional(&core.db)
            .await
            .map_err(AppError::db)?;
    Ok(row.map(|(file_path, deleted)| {
        (
            resolve_note_abs_path(&core.app_data_dir, &file_path),
            deleted != 0,
        )
    }))
}

/// Whether `path` is the very file this device keeps under the tombstone of
/// its state: the state is a tombstone of a file this device had synced,
/// this device recorded the file when it kept it under that tombstone
/// (`recorded`, `crate::attachments_clean::record_tombstoned`) and the file
/// is still the one recorded, with the bytes synced (`hash`, asked last). A
/// file attached again under the name, even with the same bytes, is written
/// anew: another file, which goes as any new one. No record: not that file.
/// No clock of another device is read.
pub(crate) fn is_tombstoned_file(
    st: &AttachmentSyncState,
    path: &Path,
    recorded: Option<FileId>,
    hash: impl FnOnce() -> Option<String>,
) -> bool {
    if !st.deleted || st.synced_hash.is_empty() {
        return false;
    }
    if recorded.is_none() || recorded != FileId::of(path) {
        return false;
    }
    hash().is_some_and(|h| h == st.synced_hash)
}

/// The texts and records of this device, read once per step when needed.
async fn texts_of<'k>(slot: &'k mut Option<Known>, core: &Core) -> CmdResult<&'k Known> {
    if slot.is_none() {
        *slot = Some(Known::load(&core.db, &core.app_data_dir).await?);
    }
    slot.as_ref()
        .ok_or_else(|| AppError::other("attachment texts not read"))
}

/// A file under a tombstone this device holds (retired by the clean here,
/// or kept when the tombstone of another device came), seen again by the
/// collect: it goes to the vault again when a text out of the trash links
/// it (the body or draft of any note, loose; a note not read links all its
/// files), or it is newer than its note, not in the trash (an edit not
/// saved yet may link it), or the note has no row (as before). Else the
/// tombstone stands and nothing is sent: the file stays here for the
/// history, and the daily clean deletes it once no version links it
/// (`crate::attachments_clean::auto_clean`). The history never sends a
/// file, so no device can send back what another let go.
fn sends_again(
    known: &Known,
    note: Option<&NoteHead>,
    (note_id, name): (&str, &str),
    path: &Path,
) -> bool {
    let Some((note_file, trashed)) = note else {
        return true;
    };
    if known.refs.linked(note_id, name, false) {
        return true;
    }
    if *trashed {
        return false;
    }
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified());
    !matches!((mtime(path), mtime(note_file)), (Ok(file), Ok(note)) if file <= note)
}

/// The tombstone of a file this device keeps (retired): the vault lets it
/// go, the state remembers the file as it is so it is not uploaded again.
/// It says the clean let the file go (`auto`).
fn retire(
    prev: Option<AttachmentSyncState>,
    (note_id, name): (&str, &str),
    hash: String,
    hlc: Hlc,
) -> (Op, AttachmentSyncState) {
    let mut st = prev.unwrap_or_else(|| AttachmentSyncState {
        note_id: note_id.into(),
        name: name.into(),
        ..Default::default()
    });
    let entity_type = if is_v2_head(&st.head_blob) {
        ENTITY_V2
    } else {
        ENTITY
    };
    st.deleted = true;
    st.head_hlc = Some(hlc.clone());
    st.synced_hash = hash;
    st.deferred = None;
    // The clean let it go: a device whose user keeps it sends it again.
    (
        flagged(delete_op(entity_type, note_id, name, hlc), "auto", true),
        st,
    )
}

/// Attachment names in a directory (sanitizer-safe, no staging files). A
/// folder that cannot be listed is an error, not an empty folder; an entry
/// whose type cannot be read is listed, and its read reports it.
pub(super) fn dir_names(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !valid_name(&name) {
            continue;
        }
        match std::fs::metadata(entry.path()) {
            Ok(meta) if !meta.is_file() => {}
            // Gone since the listing, or a link to nothing.
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            _ => names.push(name),
        }
    }
    Ok(names)
}

/// Leave out of this cycle every attachment of the notes `withheld` takes:
/// their folder was not read, and what was not read is not deleted. True
/// when one of them was on this device (it would have gone as a tombstone).
fn withhold(
    states: &mut HashMap<(String, String), AttachmentSyncState>,
    withheld: impl Fn(&str) -> bool,
) -> bool {
    let live = states
        .iter()
        .any(|((id, _), s)| withheld(id) && !s.deleted && s.deferred.is_none());
    states.retain(|(id, _), _| !withheld(id));
    live
}

/// Name for a local file the vault does not know, kept beside the remote
/// version that takes its name: `<stem> (conflict).<ext>`.
fn conflict_name(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} (conflict).{ext}"),
        _ => format!("{name} (conflict)"),
    }
}

/// Keep the local file at `path` under a conflict name before a remote
/// version is written there: a hard link (a copy where links are not
/// supported), so the name stays whole if the write fails, and the remote
/// write replaces the file, not the content of the copy. The next collect
/// publishes the copy as an attachment of its own.
fn keep_local_copy(path: &Path, reserved: &HashSet<String>) -> CmdResult<PathBuf> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return Err(AppError::other("attachment path has no name"));
    };
    let copy = unique_path(dir, &conflict_name(name), reserved);
    if std::fs::hard_link(path, &copy).is_err() {
        std::fs::copy(path, &copy).map_err(AppError::io)?;
    }
    Ok(copy)
}

/// Names of a note's attachments that are only in the vault: a new local
/// file must not take one (it would stand for that file on every device).
pub(crate) async fn deferred_names(core: &Core, note_id: &str) -> CmdResult<HashSet<String>> {
    Ok(deferred_for_note(core, note_id)
        .await?
        .into_iter()
        .map(|d| d.name)
        .collect())
}

fn emit_transfer(
    app: &AppHandle,
    note_id: &str,
    name: &str,
    direction: &'static str,
    p: &Progress,
) {
    let _ = app.emit(
        EVENT_TRANSFER,
        TransferEvent {
            note_id: note_id.into(),
            name: name.into(),
            direction,
            phase: format!("{:?}", p.phase).to_lowercase(),
            done: p.done,
            total: p.total,
            error: None,
            finished: false,
        },
    );
}

fn emit_transfer_end(
    app: &AppHandle,
    note_id: &str,
    name: &str,
    direction: &'static str,
    error: Option<String>,
) {
    let _ = app.emit(
        EVENT_TRANSFER,
        TransferEvent {
            note_id: note_id.into(),
            name: name.into(),
            direction,
            phase: "done".into(),
            done: 0,
            total: None,
            error,
            finished: true,
        },
    );
}

/// Large-file store for the joined vault with the device-local transfer settings.
async fn open_store<'a>(engine: &'a Engine, core: &Core) -> CmdResult<LargeFileStore<'a>> {
    let cfg = load_config(&core.db).await.large_files.to_config()?;
    engine.large_files(cfg).map_err(AppError::other)
}

// ── Push ─────────────────────────────────────────────────────────────────────

pub struct LocalChanges {
    pub ops: Vec<Op>,
    pub states: Vec<AttachmentSyncState>,
    /// Files that could not be uploaded this cycle; they stay dirty and come back.
    pub errors: Vec<String>,
    /// The files this device now keeps under a tombstone (`Some`, retired)
    /// and those it no longer does (`None`: sent again, or gone), saved
    /// with `states` (`record_tombstoned`).
    pub records: Vec<(String, Option<FileId>)>,
    /// Kept files whose put with `keep` this collect sends (`Some`), and
    /// files whose put goes without it (`None`), saved with `states`.
    pub keep_sent: Vec<(String, Option<FileId>)>,
    /// Files the clean deleted whose tombstone this collect sends, or that
    /// owe none any more: forgotten with `states`.
    pub auto_gone: Vec<(String, Option<FileId>)>,
}

/// Scan every attachment directory: new/changed files become put ops,
/// files that disappeared become tombstones, and the files of `retire_now`
/// (the daily clean) and those removed from the text a new binding finds
/// become tombstones while the files stay (`retire`). Without the app no
/// transfer events go out.
pub async fn collect_local_changes(
    engine: &Engine,
    app: Option<&AppHandle>,
    core: &Core,
    sync: &SyncManager,
    notes: &NotesState,
    clock: &mut HlcClock,
    retire_now: &HashSet<(String, String)>,
) -> CmdResult<LocalChanges> {
    let db = &core.db;
    // The texts of every note, read at the first file that needs them.
    let mut texts: Option<Known> = None;
    let tombstoned = crate::attachments_clean::load_tombstoned(db).await;
    let kept = crate::attachments_clean::load_kept(db).await;
    let keep_sent = crate::attachments_clean::load_keep_sent(db).await;
    let auto_gone = crate::attachments_clean::load_auto_gone(db).await;
    let rows: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT id, file_path, deleted FROM notes")
            .fetch_all(db)
            .await
            .map_err(AppError::db)?;
    let mut states = load_attachment_states(db).await?;
    let mut out = LocalChanges {
        ops: Vec::new(),
        states: Vec::new(),
        errors: Vec::new(),
        records: Vec::new(),
        keep_sent: Vec::new(),
        auto_gone: Vec::new(),
    };
    // A file the clean deleted owes a tombstone only while its state is live.
    for key in auto_gone.keys() {
        let live = key
            .split_once('/')
            .and_then(|(id, name)| states.get(&(id.to_string(), name.to_string())))
            .is_some_and(|s| !s.deleted);
        if !live {
            out.auto_gone.push((key.clone(), None));
        }
    }
    let policy = load_attachment_policy(db).await;
    let store = open_store(engine, core).await?;

    // Directories to scan: next to each known note, plus default-location dirs
    // of notes whose row has not been created yet.
    // Only a note id names a directory: `.` or `..` would be `attachments/`
    // itself or the documents folder.
    // Each with the note file and whether the note is in the trash, when
    // the note has a row.
    let mut dirs: Vec<(String, PathBuf, Option<NoteHead>)> = rows
        .iter()
        .filter(|(id, _, _)| valid_id(id))
        .map(|(id, fp, deleted)| {
            let note_file = resolve_note_abs_path(&core.app_data_dir, fp);
            (
                id.clone(),
                attachments_dir_for(&note_file, id),
                Some((note_file, *deleted != 0)),
            )
        })
        .collect();
    let known: HashSet<&String> = rows.iter().map(|(id, _, _)| id).collect();
    let docs = docs_dir(core, notes);
    // False when a folder of a note without a row may have been missed.
    let mut listed_all = true;
    match std::fs::read_dir(docs.join("attachments")) {
        Ok(rd) => {
            for e in rd {
                let Ok(e) = e else {
                    listed_all = false;
                    continue;
                };
                let id = e.file_name().to_string_lossy().to_string();
                if e.path().is_dir() && valid_id(&id) && !known.contains(&id) {
                    dirs.push((id, e.path(), None));
                }
            }
        }
        Err(e) => listed_all = e.kind() == ErrorKind::NotFound && docs.is_dir(),
    }
    let scanned: HashSet<String> = dirs.iter().map(|(id, _, _)| id.clone()).collect();
    if !listed_all
        && withhold(&mut states, |id| {
            !scanned.contains(id) && !known.contains(&id.to_string())
        })
    {
        out.errors
            .push(format!("{}: not read", docs.join("attachments").display()));
    }

    for (note_id, dir, note_file) in &dirs {
        let names = match dir_names(dir) {
            Ok(names) => names,
            // No folder beside a note that is there: its attachments were
            // all removed. Without the note file too, the folder may have
            // moved or its disk is not mounted.
            Err(e)
                if e.kind() == ErrorKind::NotFound
                    && note_file.as_ref().is_some_and(|(f, _)| f.is_file()) =>
            {
                Vec::new()
            }
            Err(e) => {
                if withhold(&mut states, |id| id == note_id.as_str())
                    || e.kind() != ErrorKind::NotFound
                {
                    out.errors.push(format!("{}: {e}", dir.display()));
                }
                continue;
            }
        };
        for name in names {
            let path = dir.join(&name);
            let key = (note_id.clone(), name.clone());
            let hash = match sync.file_hashes.try_file_hash(&path) {
                Ok(hash) => hash,
                // Not read is not deleted: the file keeps its state. One gone
                // since the listing is a tombstone of the next cycle.
                Err(e) => {
                    states.remove(&key);
                    if e.kind() != ErrorKind::NotFound {
                        out.errors.push(format!("{name}: {e}"));
                    }
                    continue;
                }
            };
            let prev = states.remove(&key);
            // The vault holds a file of this name this device has not
            // downloaded (`fetch_deferred` clears `deferred`): this one is
            // another file, and its put would replace that one everywhere.
            if prev.as_ref().is_some_and(|s| s.deferred.is_some()) {
                out.errors.push(format!(
                    "{name}: not sent, the vault holds another file of this name; download or rename it"
                ));
                continue;
            }
            let note = note_file.as_ref();
            let record = file_key(note_id, &name);
            // The user keeps this very file: never retired, and its put
            // says so (sent again once when the vault has no put of it with
            // `keep` yet, a file kept under a tombstone too).
            let file = FileId::of(&path);
            let keep = file.is_some() && kept.get(&record) == file.as_ref();
            let keep_owed = keep && keep_sent.get(&record) != file.as_ref();
            let retiring = retire_now.contains(&key) && !prev.as_ref().is_some_and(|s| s.deleted);
            // Under a tombstone and the very file this device kept then:
            // retired, unless a text links it again or the user keeps it.
            let under_tombstone = !keep
                && prev.as_ref().is_some_and(|s| {
                    is_tombstoned_file(s, &path, tombstoned.get(&record).copied(), || {
                        Some(hash.clone())
                    })
                });
            let retired = retiring
                || (under_tombstone
                    && !sends_again(
                        texts_of(&mut texts, core).await?,
                        note,
                        (note_id, &name),
                        &path,
                    ))
                // No state (a new binding forgot them): a file this device
                // let go before is retired again, not uploaded.
                || match (&prev, note) {
                    (None, Some((note_file, _))) => texts_of(&mut texts, core)
                        .await?
                        .let_go_before((note_id, &name), note_file, &path),
                    _ => false,
                };
            if retired {
                if !under_tombstone {
                    match FileId::of(&path) {
                        Some(file) => {
                            let (op, st) = retire(prev, (note_id, &name), hash, clock.now());
                            out.ops.push(op);
                            out.states.push(st);
                            out.records.push((record, Some(file)));
                        }
                        // Not known as a file: neither sent nor let go.
                        None => out.errors.push(format!("{name}: not read")),
                    }
                }
                continue;
            }
            if tombstoned.contains_key(&record) {
                // Sent again, or another file under the name: no longer
                // kept under a tombstone.
                out.records.push((record.clone(), None));
            }
            if !keep_owed
                && prev
                    .as_ref()
                    .map(|s| s.synced_hash == hash && !s.deleted)
                    .unwrap_or(false)
            {
                continue;
            }
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let published = if policy.uses_large_files(size) {
                match upload_large(&store, app, sync, &policy, note_id, &name, &path, size).await {
                    Ok(lf) => (
                        flagged(
                            make_op_v2(note_id, &name, clock.now(), lf.clone()),
                            "keep",
                            keep,
                        ),
                        head_for_v2(&lf.manifest_id),
                    ),
                    Err(e) => {
                        out.errors.push(format!("{name}: {e}"));
                        continue;
                    }
                }
            } else {
                let raw = match std::fs::read(&path) {
                    Ok(raw) => raw,
                    Err(e) => {
                        out.errors.push(format!("{name}: {e}"));
                        continue;
                    }
                };
                // A full pool (`quota`) or a failed upload stops this file
                // only: the rest of the cycle goes on, as for large files.
                let blob = match engine.put_blob(&raw).await {
                    Ok(blob) => blob,
                    Err(e) => {
                        out.errors.push(format!("{name}: {e}"));
                        continue;
                    }
                };
                (
                    flagged(
                        make_op_v1(note_id, &name, clock.now(), blob.clone(), raw.len() as u64),
                        "keep",
                        keep,
                    ),
                    blob,
                )
            };
            let (op, head_blob) = published;
            if keep {
                out.keep_sent.push((record, file));
            } else if keep_sent.contains_key(&record) {
                out.keep_sent.push((record, None));
            }
            out.states.push(AttachmentSyncState {
                note_id: note_id.clone(),
                name,
                head_blob,
                head_hlc: Some(op.hlc.clone()),
                synced_hash: hash,
                deleted: false,
                deferred: None,
            });
            out.ops.push(op);
        }
    }

    // Whatever is left in `states` is no longer on disk. Deferred files were
    // never downloaded, so their absence is not a delete. A note that is
    // not a note id had no directory scanned: its files are not gone. The
    // notes whose folder was not read are out of `states` already.
    for (note_id, name) in states.keys() {
        let record = file_key(note_id, name);
        if tombstoned.contains_key(&record) {
            out.records.push((record, None));
        }
    }
    for (_, mut st) in states
        .into_iter()
        .filter(|(_, s)| !s.deleted && s.deferred.is_none() && valid_id(&s.note_id))
    {
        let hlc = clock.now();
        let entity_type = if is_v2_head(&st.head_blob) {
            ENTITY_V2
        } else {
            ENTITY
        };
        // The clean deleted it (`auto`), or the user did, or it is gone.
        let record = file_key(&st.note_id, &st.name);
        let auto = auto_gone.contains_key(&record);
        if auto {
            out.auto_gone.push((record, None));
        }
        out.ops.push(flagged(
            delete_op(entity_type, &st.note_id, &st.name, hlc.clone()),
            "auto",
            auto,
        ));
        st.deleted = true;
        st.head_hlc = Some(hlc);
        out.states.push(st);
    }
    Ok(out)
}

/// Chunked upload with progress events; errors are reported, not fatal.
#[allow(clippy::too_many_arguments)]
async fn upload_large(
    store: &LargeFileStore<'_>,
    app: Option<&AppHandle>,
    sync: &SyncManager,
    policy: &NoteAttachmentPolicy,
    note_id: &str,
    name: &str,
    path: &Path,
    size: u64,
) -> CmdResult<LargeFileRef> {
    let key = transfer_key(note_id, name);
    let cancel = sync.begin_transfer(&key);
    let result = match (policy.check_size(Some(size)), PathSource::new(path)) {
        (Err(e), _) => Err(e),
        (Ok(()), Err(e)) => Err(AppError::other(e)),
        (Ok(()), Ok(source)) => {
            let progress = |p: Progress| {
                if let Some(app) = app {
                    emit_transfer(app, note_id, name, "up", &p);
                    super::emit_progress(app, "attachments_up", 20, 0, 0, name);
                }
            };
            store
                .upload(&source, &progress, &cancel)
                .await
                .map_err(AppError::other)
        }
    };
    sync.end_transfer(&key);
    if let Some(app) = app {
        emit_transfer_end(
            app,
            note_id,
            name,
            "up",
            result.as_ref().err().map(|e| e.to_string()),
        );
    }
    result
}

// ── Pull ─────────────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct ApplyOutcome {
    /// Notes whose attachment set changed; the editor refreshes its list.
    pub changed_notes: Vec<String>,
    /// Set when a blob was not yet available; peer heads must not advance.
    pub retry: Option<String>,
    /// The devices of the ops `retry` is for: only their heads stay.
    pub retry_from: Vec<String>,
    /// Blobs collected by GC or quarantined (they do not open). Reported as
    /// warnings; peer heads still advance.
    pub skipped: Vec<String>,
}

impl ApplyOutcome {
    /// `op` is delivered again next cycle; the log it came in keeps its head.
    fn retry_op(&mut self, op: &Op, reason: String) {
        self.retry.get_or_insert(reason);
        if !self.retry_from.contains(&op.hlc.device_id) {
            self.retry_from.push(op.hlc.device_id.clone());
        }
    }
}

/// Apply remote attachment ops of both forms (LWW by HLC on the shared state row).
/// Without the app no progress or transfer events go out.
pub async fn apply_remote(
    engine: &Engine,
    app: Option<&AppHandle>,
    core: &Core,
    sync: &SyncManager,
    notes: &NotesState,
    ops: &[Op],
) -> CmdResult<ApplyOutcome> {
    let db = &core.db;
    let mut outcome = ApplyOutcome::default();
    let is_ours = |op: &Op| op.entity_type == ENTITY || op.entity_type == ENTITY_V2;
    let total = ops.iter().filter(|op| is_ours(op) && !op.deleted).count() as u32;
    let mut current = 0u32;
    let store = open_store(engine, core).await?;
    let policy = load_attachment_policy(db).await;
    // What a tombstone asks of a file here, read at the first that needs it.
    let mut texts: Option<Known> = None;
    let mut history = HistoryLinks::new(db);
    let mut tombstoned = crate::attachments_clean::load_tombstoned(db).await;

    for op in ops.iter().filter(|op| is_ours(op)) {
        let payload: AttachmentPayload =
            serde_json::from_value(op.payload.clone()).unwrap_or_default();
        if !valid_id(&payload.note_id) || !valid_name(&payload.name) {
            continue;
        }
        let prev = load_attachment_state(db, &payload.note_id, &payload.name).await?;
        if prev
            .as_ref()
            .and_then(|s| s.head_hlc.as_ref())
            .map(|h| *h >= op.hlc)
            .unwrap_or(false)
        {
            continue;
        }
        let path = attachment_dir(core, notes, &payload.note_id)
            .await?
            .join(&payload.name);
        let mut st = prev.unwrap_or_else(|| AttachmentSyncState {
            note_id: payload.note_id.clone(),
            name: payload.name.clone(),
            ..Default::default()
        });

        let record = file_key(&payload.note_id, &payload.name);
        if op.deleted {
            // The user keeps this very file here (`note_attachment_keep`).
            // The clean of another device let it go (`auto`): it stays, with
            // no record, so the next collect sends it again with `keep`. A
            // deletion by hand (no `auto`, or an older build) wins over the
            // keep: the keep is forgotten and the file goes as any other.
            let user_kept = path.is_file()
                && crate::attachments_clean::load_kept(db)
                    .await
                    .get(&record)
                    .is_some_and(|f| FileId::of(&path) == Some(*f));
            if user_kept && payload.auto {
                if tombstoned.remove(&record).is_some() {
                    record_tombstoned(db, &[(record.clone(), None)]).await?;
                }
                if st.deferred.take().is_some() {
                    outcome.changed_notes.push(payload.note_id.clone());
                }
                st.deleted = true;
                st.head_hlc = Some(op.hlc.clone());
                save_attachment_state(db, &st).await?;
                continue;
            }
            if user_kept {
                crate::attachments_clean::forget_kept(db, std::slice::from_ref(&record)).await?;
                crate::attachments_clean::record_keep_sent(db, &[(record.clone(), None)]).await?;
                outcome.changed_notes.push(payload.note_id.clone());
            }
            // The file stays when a text here links it: the body or draft
            // of any note out of the trash (loose; a note not read keeps
            // all its files), edited where the tombstone was not seen. The
            // next collect sends it again unless the texts this pull brings
            // no longer link it (`sends_again`). It stays too, and nothing
            // is sent, when the note has a row and its history here may
            // link it (a version links it, or the history cannot be read).
            // A file kept is recorded as kept under the tombstone. The state
            // takes the tombstone either way.
            let keep = path.is_file() && {
                let texts = texts_of(&mut texts, core).await?;
                texts.refs.linked(&payload.note_id, &payload.name, false)
                    || (note_head(core, &payload.note_id).await?.is_some()
                        && history.keeps(&payload.note_id, &payload.name).await)
            };
            let kept_file = if keep { FileId::of(&path) } else { None };
            if kept_file.is_some() || tombstoned.contains_key(&record) {
                // Before the state: a record without its tombstone names no
                // file (`is_tombstoned_file`).
                record_tombstoned(db, &[(record.clone(), kept_file)]).await?;
                match kept_file {
                    Some(file) => tombstoned.insert(record, file),
                    None => tombstoned.remove(&record),
                };
            }
            if path.is_file() && !keep {
                // A file that cannot be removed (in use, a share gone) holds
                // this op alone; the rest of the pull goes on.
                if let Err(e) = std::fs::remove_file(&path) {
                    outcome.retry_op(
                        op,
                        format!("attachment {}/{}: {e}", payload.note_id, payload.name),
                    );
                    continue;
                }
                outcome.changed_notes.push(payload.note_id.clone());
            }
            if st.deferred.take().is_some() {
                outcome.changed_notes.push(payload.note_id.clone());
            }
            st.deleted = true;
            st.head_hlc = Some(op.hlc.clone());
            save_attachment_state(db, &st).await?;
            continue;
        }

        current += 1;
        if let Some(app) = app {
            super::emit_progress(
                app,
                "apply",
                super::progress_pct(40, 44, current, total.max(1)),
                current,
                total,
                &payload.name,
            );
        }

        let reserved = deferred_names(core, &payload.note_id).await?;
        let applied = if op.entity_type == ENTITY_V2 {
            let Some(lf) = payload.lf.as_ref() else {
                continue;
            };
            apply_large(
                &store, app, sync, &policy, op, &payload, lf, &path, &reserved, &mut st,
            )
            .await
        } else {
            apply_blob(engine, op, &payload, &path, &reserved, &mut st).await
        };
        // A copy beside the file, the write or the download failing holds
        // this op alone: the state is not saved and it comes again.
        let applied = applied.unwrap_or_else(|e| {
            Applied::Retry(format!(
                "attachment {}/{}: {e}",
                payload.note_id, payload.name
            ))
        });
        match applied {
            Applied::Written => outcome.changed_notes.push(payload.note_id.clone()),
            Applied::Unchanged => {}
            Applied::Gone(reason) => {
                outcome.skipped.push(reason);
                continue;
            }
            Applied::Retry(reason) => {
                outcome.retry_op(op, reason);
                continue;
            }
        }
        if tombstoned.contains_key(&record) {
            record_tombstoned(db, &[(record.clone(), None)]).await?;
            tombstoned.remove(&record);
        }
        // Another device's user keeps this file: so does this device, for
        // the file as it is here now. A put without `keep` changes no keep.
        if payload.keep {
            if let Some(file) = FileId::of(&path) {
                crate::attachments_clean::keep_file(db, record.clone(), file).await?;
                crate::attachments_clean::record_keep_sent(db, &[(record.clone(), Some(file))])
                    .await?;
                outcome.changed_notes.push(payload.note_id.clone());
            }
        }
        st.head_hlc = Some(op.hlc.clone());
        st.deleted = false;
        save_attachment_state(db, &st).await?;
    }
    outcome.changed_notes.sort();
    outcome.changed_notes.dedup();
    Ok(outcome)
}

enum Applied {
    Written,
    Unchanged,
    Retry(String),
    Gone(String),
}

/// `reserved`: the names a conflict copy must not take (`deferred_names`).
async fn apply_blob(
    engine: &Engine,
    op: &Op,
    payload: &AttachmentPayload,
    path: &Path,
    reserved: &HashSet<String>,
    st: &mut AttachmentSyncState,
) -> CmdResult<Applied> {
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let fetched = match engine.get_blob(&payload.blob).await {
        Ok(fetched) => fetched,
        // Long after its op: quarantined, skipped and the heads advance.
        Err(e) if super::blob_quarantined(op, &e, now_ms) => {
            return Ok(Applied::Gone(format!(
                "blob for attachment {}/{} does not open, skipped: {e}",
                payload.note_id, payload.name
            )));
        }
        Err(e) => {
            return Ok(Applied::Retry(format!(
                "blob for attachment {}/{}: {e}",
                payload.note_id, payload.name
            )));
        }
    };
    let Some(raw) = fetched else {
        if super::blob_gone(op, now_ms) {
            return Ok(Applied::Gone(format!(
                "blob for attachment {}/{} was collected",
                payload.note_id, payload.name
            )));
        }
        return Ok(Applied::Retry(format!(
            "blob for attachment {}/{} not available yet",
            payload.note_id, payload.name
        )));
    };
    let local = match std::fs::read(path) {
        Ok(local) => Some(local),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        // A file that cannot be read is not overwritten unseen.
        Err(e) => {
            return Ok(Applied::Retry(format!(
                "attachment {}/{}: {e}",
                payload.note_id, payload.name
            )))
        }
    };
    let synced = std::mem::replace(&mut st.synced_hash, sha256_hex(&raw));
    st.head_blob = payload.blob.clone();
    if local.as_deref() == Some(raw.as_slice()) {
        return Ok(Applied::Unchanged);
    }
    // A local version this device never synced stays beside the remote one.
    let copy = match &local {
        Some(local) if synced.is_empty() || sha256_hex(local) != synced => {
            Some(keep_local_copy(path, reserved)?)
        }
        _ => None,
    };
    if let Err(e) = write_raw(&path.to_path_buf(), &raw) {
        if let Some(copy) = copy {
            let _ = std::fs::remove_file(copy);
        }
        return Err(e);
    }
    Ok(Applied::Written)
}

/// Download into `.veydanpart` staging; the file appears only after every chunk verified.
/// Files the policy keeps remote are recorded as deferred unless a local copy already exists.
#[allow(clippy::too_many_arguments)]
async fn apply_large(
    store: &LargeFileStore<'_>,
    app: Option<&AppHandle>,
    sync: &SyncManager,
    policy: &NoteAttachmentPolicy,
    op: &Op,
    payload: &AttachmentPayload,
    lf: &LargeFileRef,
    path: &Path,
    reserved: &HashSet<String>,
    st: &mut AttachmentSyncState,
) -> CmdResult<Applied> {
    let head = head_for_v2(&lf.manifest_id);
    let current_hash = match sync.file_hashes.try_file_hash(path) {
        Ok(hash) => Some(hash),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        // A file that cannot be read is not overwritten unseen.
        Err(e) => {
            return Ok(Applied::Retry(format!(
                "attachment {}/{}: {e}",
                payload.note_id, payload.name
            )))
        }
    };
    if st.head_blob == head && current_hash.as_deref() == Some(st.synced_hash.as_str()) {
        return Ok(Applied::Unchanged);
    }
    if current_hash.is_none() && !policy.downloads_on_sync(lf.size) {
        st.deferred = Some(lf.clone());
        st.synced_hash.clear();
        st.head_blob = head;
        return Ok(Applied::Written);
    }
    let result = download_keeping_local(
        store,
        app,
        sync,
        (&payload.note_id, &payload.name),
        lf,
        path,
        current_hash.as_deref(),
        &st.synced_hash,
        reserved,
    )
    .await?;
    match result {
        Ok(()) => {}
        // Not fully published yet, or the user paused it: come back next cycle.
        Err(SyncError::Storage(msg)) => {
            return Ok(Applied::Retry(format!(
                "{}/{}: {msg}",
                payload.note_id, payload.name
            )))
        }
        Err(SyncError::Cancelled) => {
            return Ok(Applied::Retry(format!(
                "{}/{} cancelled",
                payload.note_id, payload.name
            )))
        }
        // A manifest or a chunk that does not open, long after its op, is
        // quarantined; anything else comes back next cycle.
        Err(e) => {
            let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
            let reason = format!("{}/{}: {e}", payload.note_id, payload.name);
            if super::blob_quarantined(op, &e, now_ms) {
                return Ok(Applied::Gone(format!(
                    "attachment {reason}: does not open, skipped"
                )));
            }
            return Ok(Applied::Retry(reason));
        }
    }
    st.synced_hash = sync.file_hashes.file_hash(path).unwrap_or_default();
    st.head_blob = head;
    st.deferred = None;
    Ok(Applied::Written)
}

/// `download_large` over a local file whose hash (`local`) is not `synced`
/// (empty: this device synced none): that file is kept as a conflict copy,
/// which goes again when the download fails or brought the same bytes.
#[allow(clippy::too_many_arguments)]
async fn download_keeping_local(
    store: &LargeFileStore<'_>,
    app: Option<&AppHandle>,
    sync: &SyncManager,
    (note_id, name): (&str, &str),
    lf: &LargeFileRef,
    path: &Path,
    local: Option<&str>,
    synced: &str,
    reserved: &HashSet<String>,
) -> CmdResult<veydan_sync::Result<()>> {
    let copy = match local {
        Some(hash) if synced.is_empty() || hash != synced => Some(keep_local_copy(path, reserved)?),
        _ => None,
    };
    let result = download_large(store, app, sync, note_id, name, lf, path).await;
    if let Some(copy) = copy {
        if result.is_err() || sync.file_hashes.file_hash(path).as_deref() == local {
            let _ = std::fs::remove_file(copy);
        }
    }
    Ok(result)
}

/// Chunked download with progress events and a cancel flag registered for the UI.
async fn download_large(
    store: &LargeFileStore<'_>,
    app: Option<&AppHandle>,
    sync: &SyncManager,
    note_id: &str,
    name: &str,
    lf: &LargeFileRef,
    path: &Path,
) -> veydan_sync::Result<()> {
    let key = transfer_key(note_id, name);
    let cancel = sync.begin_transfer(&key);
    let sink = PathSink::new(path);
    let progress = |p: Progress| {
        if let Some(app) = app {
            emit_transfer(app, note_id, name, "down", &p);
            super::emit_progress(app, "attachments_down", 42, 0, 0, name);
        }
    };
    let result = store.download(lf, &sink, &progress, &cancel).await;
    sync.end_transfer(&key);
    if let Some(app) = app {
        emit_transfer_end(
            app,
            note_id,
            name,
            "down",
            result.as_ref().err().map(|e| e.to_string()),
        );
    }
    result
}

/// A remote-only attachment as the editor lists it.
pub struct DeferredAttachment {
    pub name: String,
    pub size: u64,
}

pub async fn deferred_for_note(core: &Core, note_id: &str) -> CmdResult<Vec<DeferredAttachment>> {
    Ok(load_deferred_attachments(&core.db, note_id)
        .await?
        .into_iter()
        .filter_map(|s| {
            s.deferred.map(|lf| DeferredAttachment {
                name: s.name,
                size: lf.size,
            })
        })
        .collect())
}

/// Download one deferred attachment on request; the file then syncs like any other.
pub async fn fetch_deferred(
    app: &AppHandle,
    core: &Core,
    sync: &SyncManager,
    notes: &NotesState,
    note_id: &str,
    name: &str,
) -> CmdResult<()> {
    let mut st = load_attachment_state(&core.db, note_id, name)
        .await?
        .filter(|s| !s.deleted)
        .ok_or_else(|| AppError::not_found(format!("attachment {note_id}/{name}")))?;
    let lf = st
        .deferred
        .clone()
        .ok_or_else(|| AppError::other("attachment is already downloaded"))?;
    let engine = super::open_engine(core).await?;
    let store = open_store(&engine, core).await?;
    let path = attachment_dir(core, notes, note_id).await?.join(name);
    // A file that took the name meanwhile is not the deferred one: it is kept.
    let local = match sync.file_hashes.try_file_hash(&path) {
        Ok(hash) => Some(hash),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(AppError::io(e)),
    };
    let reserved = deferred_names(core, note_id).await?;
    download_keeping_local(
        &store,
        Some(app),
        sync,
        (note_id, name),
        &lf,
        &path,
        local.as_deref(),
        "",
        &reserved,
    )
    .await?
    .map_err(AppError::other)?;
    st.synced_hash = sync.file_hashes.file_hash(&path).unwrap_or_default();
    st.deferred = None;
    save_attachment_state(&core.db, &st).await?;
    let _ = app.emit(EVENT_CHANGED, note_id);
    Ok(())
}

/// Tell the editor which notes got new or removed attachments.
pub fn notify(app: &AppHandle, outcome: &ApplyOutcome) {
    for id in &outcome.changed_notes {
        let _ = app.emit(EVENT_CHANGED, id);
    }
}

/// Both forms of attachments as entities of sync, with a handler of their own.
pub(crate) struct Attachments;

#[async_trait::async_trait]
impl Handler for Attachments {
    fn entities(&self) -> &'static [&'static str] {
        &[ENTITY, ENTITY_V2]
    }

    fn state_tables(&self) -> &'static [&'static str] {
        &["sync_attachment_state"]
    }

    async fn collect(&self, cx: &mut Cycle<'_>) -> CmdResult<Collected> {
        let notes = cx
            .host
            .state::<NotesState>()
            .ok_or_else(|| AppError::other("notes are not set up"))?;
        // Once a day, before the scan: what it removes goes out as
        // tombstones in this very collect.
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let mut retire_now = HashSet::new();
        let clean = crate::attachments_clean::auto_clean(
            &cx.core.db,
            &cx.core.app_data_dir,
            &cx.sync.file_hashes,
            now_ms,
        )
        .await;
        match clean {
            Ok(Some(clean)) if !clean.removed.is_empty() || !clean.retired.is_empty() => {
                retire_now = clean.retire_keys();
                if let Some(app) = cx.host.app() {
                    let mut ids: Vec<&str> =
                        clean.removed.iter().map(|o| o.note_id.as_str()).collect();
                    ids.dedup();
                    for id in ids {
                        let _ = app.emit(EVENT_CHANGED, id);
                    }
                    let _ = app.emit(EVENT_CLEANED, &clean);
                }
            }
            Ok(_) => {}
            // The clean is no part of sync: the cycle goes on.
            Err(e) => eprintln!("notes: attachment clean: {e}"),
        }
        let changes = collect_local_changes(
            cx.engine,
            cx.host.app(),
            cx.core,
            cx.sync,
            notes,
            cx.clock,
            &retire_now,
        )
        .await?;
        let states = changes.states;
        let records = changes.records;
        let keep_sent = changes.keep_sent;
        let auto_gone = changes.auto_gone;
        Ok(Collected {
            ops: changes.ops,
            commit: Some(Box::new(move |db| {
                Box::pin(async move {
                    for st in &states {
                        save_attachment_state(&db, st).await?;
                    }
                    record_tombstoned(&db, &records).await?;
                    crate::attachments_clean::record_keep_sent(&db, &keep_sent).await?;
                    crate::attachments_clean::record_auto_gone(&db, &auto_gone).await?;
                    Ok(())
                })
            })),
            warnings: changes
                .errors
                .iter()
                .map(|e| format!("attachment upload: {e}"))
                .collect(),
            errors: changes.errors,
            local: Vec::new(),
        })
    }

    async fn apply(&self, cx: &mut Cycle<'_>, ops: &[Op]) -> CmdResult<veydan_sync_host::Applied> {
        let notes = cx
            .host
            .state::<NotesState>()
            .ok_or_else(|| AppError::other("notes are not set up"))?;
        let outcome = apply_remote(cx.engine, cx.host.app(), cx.core, cx.sync, notes, ops).await?;
        Ok(veydan_sync_host::Applied {
            retry: outcome.retry.clone(),
            retry_from: outcome.retry_from.clone(),
            skipped: outcome.skipped.clone(),
            detail: Some(Box::new(outcome)),
        })
    }

    fn notify(&self, host: &Host<'_>, applied: &veydan_sync_host::Applied) {
        let outcome = applied
            .detail
            .as_ref()
            .and_then(|detail| detail.downcast_ref::<ApplyOutcome>());
        if let (Some(app), Some(outcome)) = (host.app(), outcome) {
            notify(app, outcome);
        }
    }

    /// A v1 attachment keeps its blob; a v2 one keeps large files, which the
    /// collection of large files finds by `lf_refs`.
    async fn blob_refs(&self, _engine: &Engine, op: &Op) -> CmdResult<Vec<String>> {
        if op.entity_type != ENTITY {
            return Ok(Vec::new());
        }
        Ok(op
            .payload
            .get("blob")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .into_iter()
            .collect())
    }

    /// The device moved to the successor of its vault: the states stay, the
    /// names of blobs and manifests in them are put as the successor names
    /// them, and an attachment newer than the successor holds is pushed
    /// again (`state::move_attachment_states`). Without it every file would
    /// be taken again from the successor.
    async fn successor(
        &self,
        tx: &mut sqlx::SqliteConnection,
        moved: &veydan_sync_host::Moved<'_>,
    ) -> CmdResult<()> {
        super::state::move_attachment_states(tx, moved, [ENTITY, ENTITY_V2], LF_HEAD_PREFIX).await
    }

    /// A file of an attachment pushed after `newest` was lost with its chunk: its state
    /// forgets the push, and the next collect publishes it again, or its
    /// tombstone.
    async fn forget_pushed_after(
        &self,
        tx: &mut sqlx::SqliteConnection,
        device: &str,
        newest: Option<&Hlc>,
    ) -> CmdResult<()> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE sync_attachment_state SET synced_hash = '', deleted = 0 WHERE {}",
            veydan_sync_host::state::pushed_after("head_hlc")
        )))
        .bind(device)
        .bind(veydan_sync_host::state::hlc_floor(newest))
        .execute(tx)
        .await
        .map_err(AppError::db)?;
        Ok(())
    }
}

/// Both attachment entities are part of the vault's wire format, frozen at
/// what a 4.0.7 client writes and reads.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hlc() -> Hlc {
        Hlc {
            wall_ms: 1,
            counter: 0,
            device_id: "dev-a".into(),
        }
    }

    #[test]
    fn a_v1_attachment_of_4_0_7_is_read_and_written_alike() {
        let wire = json!({ "note_id": "n1", "name": "scan.pdf", "blob": "b7", "size": 2048 });

        let read: AttachmentPayload = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(
            (read.note_id.as_str(), read.name.as_str()),
            ("n1", "scan.pdf")
        );
        assert_eq!((read.blob.as_str(), read.size), ("b7", 2048));
        assert!(read.lf.is_none() && read.lf_refs.is_empty());

        let op = make_op_v1("n1", "scan.pdf", hlc(), "b7".into(), 2048);
        assert_eq!(op.entity_type, "note_attachment");
        assert_eq!(op.entity_id, "n1/scan.pdf");
        assert_eq!(op.payload, wire);
    }

    #[test]
    fn a_v2_attachment_of_4_0_7_is_read_and_written_alike() {
        let wire = json!({
            "note_id": "n1",
            "name": "video.mp4",
            "size": 734003200u64,
            "lf": { "version": 1, "manifest_id": "m1", "size": 734003200u64, "file_id": "f1" },
            "lf_refs": ["m1"],
        });

        let read: AttachmentPayload = serde_json::from_value(wire.clone()).unwrap();
        let lf = read.lf.expect("large file ref");
        assert_eq!(
            (lf.version, lf.manifest_id.as_str(), lf.file_id.as_str()),
            (1, "m1", "f1")
        );
        assert_eq!(read.lf_refs, vec!["m1"]);
        assert!(read.blob.is_empty());

        let op = make_op_v2("n1", "video.mp4", hlc(), lf);
        assert_eq!(op.entity_type, "note_attachment_v2");
        assert_eq!(op.entity_id, "n1/video.mp4");
        assert_eq!(op.payload, wire);
    }

    /// Every attachment op 4.0.7 wrote to a vault, of both forms, puts and
    /// tombstones, reads into the payload and comes out of it as 4.0.7
    /// wrote it.
    #[test]
    fn every_attachment_op_4_0_7_wrote_is_read_and_written_alike() {
        for entity in [ENTITY, ENTITY_V2] {
            let ops = crate::sync::golden::ops(entity);
            assert!(ops.iter().any(|op| op.deleted) && ops.iter().any(|op| !op.deleted));
            for theirs in ops {
                let read: AttachmentPayload =
                    serde_json::from_value(theirs.payload.clone()).unwrap();
                assert_eq!(theirs.entity_id, format!("{}/{}", read.note_id, read.name));
                let hlc = theirs.hlc.clone();
                let ours = match (theirs.deleted, read.lf) {
                    (true, _) => delete_op(entity, &read.note_id, &read.name, hlc),
                    (false, Some(lf)) => make_op_v2(&read.note_id, &read.name, hlc, lf),
                    (false, None) => {
                        make_op_v1(&read.note_id, &read.name, hlc, read.blob, read.size)
                    }
                };
                assert_eq!(
                    serde_json::to_value(&ours).unwrap(),
                    serde_json::to_value(&theirs).unwrap()
                );
            }
        }
    }

    /// A vault on Veydan Cloud whose pool `files` is full: `blobs/` answers
    /// `413 quota`, the journal still goes in (spec/vstore.md §9).
    struct FullFiles(veydan_sync::LocalDir);

    #[async_trait::async_trait]
    impl veydan_sync::Storage for FullFiles {
        async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
            self.0.list(prefix).await
        }
        async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
            self.0.get(key).await
        }
        async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
            if key.starts_with("blobs/") {
                return Err(SyncError::Quota {
                    pool: "files".into(),
                    used: 10,
                    limit: 10,
                });
            }
            self.0.put(key, data).await
        }
        async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
            self.0.delete(key).await
        }
    }

    /// Plan 4.7: a full pool stops the files, not the sync.
    #[tokio::test]
    async fn a_full_pool_stops_the_file_and_not_the_cycle() {
        let state = crate::testing::States::new().await;
        let vault = tempfile::tempdir().unwrap();
        let storage = FullFiles(veydan_sync::LocalDir::new(vault.path()));
        let (engine, _) = Engine::create(Box::new(storage), "passphrase", "dev-a")
            .await
            .unwrap();
        let dir = docs_dir(&state.core, &state.notes)
            .join("attachments")
            .join("n1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("scan.txt"), b"a small file").unwrap();
        let mut clock = HlcClock::new("dev-a", None);

        let changes = collect_local_changes(
            &engine,
            None,
            &state.core,
            &state.sync,
            &state.notes,
            &mut clock,
            &HashSet::new(),
        )
        .await
        .expect("the cycle goes on");
        assert!(changes.ops.is_empty() && changes.states.is_empty());
        assert_eq!(changes.errors.len(), 1, "{:?}", changes.errors);
        assert!(
            changes.errors[0].starts_with("scan.txt: quota"),
            "{:?}",
            changes.errors
        );
        // The rest of the cycle: the journal is in the other pool.
        let mut log = veydan_sync::LocalState::default();
        let op = make_op_v1("n1", "other.txt", clock.now(), "b7".into(), 1);
        engine
            .push(&mut log, vec![op])
            .await
            .expect("the journal goes");
    }

    async fn local_vault() -> (Engine, tempfile::TempDir) {
        let vault = tempfile::tempdir().unwrap();
        let storage = veydan_sync::LocalDir::new(vault.path());
        let (engine, _) = Engine::create(Box::new(storage), "passphrase", "dev-a")
            .await
            .unwrap();
        (engine, vault)
    }

    async fn collect(state: &crate::testing::States, engine: &Engine) -> LocalChanges {
        let mut clock = HlcClock::new("dev-a", None);
        collect_local_changes(
            engine,
            None,
            &state.core,
            &state.sync,
            &state.notes,
            &mut clock,
            &HashSet::new(),
        )
        .await
        .unwrap()
    }

    async fn add_note(state: &crate::testing::States, id: &str) -> PathBuf {
        let file = docs_dir(&state.core, &state.notes).join(format!("{id}.md"));
        std::fs::write(&file, "body").unwrap();
        sqlx::query(
            "INSERT INTO notes (id, title, file_path, created_at, updated_at)
             VALUES (?, ?, ?, '2026-01-01', '2026-01-01')",
        )
        .bind(id)
        .bind(id)
        .bind(file.to_string_lossy().to_string())
        .execute(&state.core.db)
        .await
        .unwrap();
        file
    }

    async fn synced(state: &crate::testing::States, note_id: &str, name: &str) {
        let st = AttachmentSyncState {
            note_id: note_id.into(),
            name: name.into(),
            head_blob: "b1".into(),
            head_hlc: Some(hlc()),
            synced_hash: sha256_hex(b"png"),
            deleted: false,
            deferred: None,
        };
        save_attachment_state(&state.core.db, &st).await.unwrap();
    }

    /// SYNCCORE-06: a folder that cannot be read, or that is gone with its
    /// note file (moved, a disk not mounted), sends no tombstone; a folder
    /// gone beside a note that is there is the removal of its files.
    #[tokio::test]
    async fn an_attachment_folder_not_read_is_not_a_deletion() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let note = add_note(&state, "n1").await;
        synced(&state, "n1", "a.png").await;
        let dir = attachments_dir_for(&note, "n1");

        // The folder is a file.
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::fs::write(&dir, b"not a folder").unwrap();
        let changes = collect(&state, &engine).await;
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);
        assert_eq!(changes.errors.len(), 1, "{:?}", changes.errors);

        // The folder and the note file are both gone.
        std::fs::remove_file(&dir).unwrap();
        std::fs::remove_file(&note).unwrap();
        let changes = collect(&state, &engine).await;
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);
        assert_eq!(changes.errors.len(), 1, "{:?}", changes.errors);

        // The note is there and its folder is not: its files were removed.
        std::fs::write(&note, "body").unwrap();
        let changes = collect(&state, &engine).await;
        assert_eq!(changes.ops.len(), 1);
        assert!(changes.ops[0].deleted && changes.ops[0].entity_id == "n1/a.png");
        assert!(changes.errors.is_empty(), "{:?}", changes.errors);
    }

    /// SYNCROWS-10: a remote put over a local file of the same name that
    /// this device never synced keeps the local one beside it, and the next
    /// collect sends that copy; a file still as synced is replaced.
    #[tokio::test]
    async fn a_remote_put_keeps_the_local_file_beside_it() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let dir = docs_dir(&state.core, &state.notes)
            .join("attachments")
            .join("n1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"local").unwrap();
        let mut clock = HlcClock::new("dev-b", None);

        let blob = engine.put_blob(b"remote").await.unwrap();
        let op = make_op_v1("n1", "a.txt", clock.now(), blob, 6);
        let outcome = apply_remote(&engine, None, &state.core, &state.sync, &state.notes, &[op])
            .await
            .unwrap();
        assert!(outcome.retry.is_none());
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"remote");
        assert_eq!(
            std::fs::read(dir.join("a (conflict).txt")).unwrap(),
            b"local"
        );

        // The file is as this device synced it: the next version replaces it.
        let blob = engine.put_blob(b"remote 2").await.unwrap();
        let op = make_op_v1("n1", "a.txt", clock.now(), blob, 8);
        apply_remote(&engine, None, &state.core, &state.sync, &state.notes, &[op])
            .await
            .unwrap();
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"remote 2");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

        let changes = collect(&state, &engine).await;
        let ids: Vec<&str> = changes.ops.iter().map(|op| op.entity_id.as_str()).collect();
        assert_eq!(ids, ["n1/a (conflict).txt"]);
    }

    /// SYNCROWS-09: a file that cannot be written holds its op alone, and
    /// the retry names the device of that op; the attachment after it is
    /// written. The next delivery writes the held one, and the one applied
    /// already is cut by its head.
    #[tokio::test]
    async fn an_attachment_that_cannot_be_written_is_retried_alone() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let attachments = docs_dir(&state.core, &state.notes).join("attachments");
        // The temporary file of the write is a folder.
        let blocker = attachments.join("n1").join("a.tmp");
        std::fs::create_dir_all(&blocker).unwrap();
        let mut clock_b = HlcClock::new("dev-b", None);
        let mut clock_c = HlcClock::new("dev-c", None);
        let held = engine.put_blob(b"held").await.unwrap();
        let fine = engine.put_blob(b"fine").await.unwrap();
        let ops = [
            make_op_v1("n1", "a.txt", clock_b.now(), held, 4),
            make_op_v1("n2", "b.txt", clock_c.now(), fine, 4),
        ];

        let outcome = apply_remote(&engine, None, &state.core, &state.sync, &state.notes, &ops)
            .await
            .unwrap();

        assert!(outcome
            .retry
            .as_deref()
            .is_some_and(|r| r.contains("n1/a.txt")));
        assert_eq!(outcome.retry_from, ["dev-b"]);
        assert_eq!(outcome.changed_notes, ["n2"]);
        assert_eq!(
            std::fs::read(attachments.join("n2").join("b.txt")).unwrap(),
            b"fine"
        );
        assert!(!attachments.join("n1").join("a.txt").exists());

        std::fs::remove_dir(&blocker).unwrap();
        let outcome = apply_remote(&engine, None, &state.core, &state.sync, &state.notes, &ops)
            .await
            .unwrap();

        assert!(outcome.retry.is_none());
        assert_eq!(outcome.changed_notes, ["n1"]);
        assert_eq!(
            std::fs::read(attachments.join("n1").join("a.txt")).unwrap(),
            b"held"
        );
    }

    /// SYNCROWS-09: a blob that does not open, long after its op, is
    /// quarantined (a warning, no retry); a young one is retried.
    #[tokio::test]
    async fn an_attachment_blob_that_does_not_open_is_quarantined_once_old() {
        let state = crate::testing::States::new().await;
        let (engine, vault) = local_vault().await;
        let blob = engine.put_blob(b"broken").await.unwrap();
        let path = vault.path().join("blobs").join(&blob);
        let mut raw = std::fs::read(&path).unwrap();
        *raw.last_mut().unwrap() ^= 0xff;
        std::fs::write(&path, raw).unwrap();
        let now = chrono::Utc::now().timestamp_millis() as u64;
        let stamp = |wall_ms| Hlc {
            wall_ms,
            counter: 0,
            device_id: "dev-b".into(),
        };

        let young = make_op_v1("n1", "a.txt", stamp(now), blob.clone(), 6);
        let outcome = apply_remote(
            &engine,
            None,
            &state.core,
            &state.sync,
            &state.notes,
            &[young],
        )
        .await
        .unwrap();
        assert!(outcome.retry.is_some());
        assert_eq!(outcome.retry_from, ["dev-b"]);
        assert!(outcome.skipped.is_empty(), "{:?}", outcome.skipped);

        let old = make_op_v1("n1", "a.txt", stamp(now - 2 * 24 * 3600 * 1000), blob, 6);
        let outcome = apply_remote(
            &engine,
            None,
            &state.core,
            &state.sync,
            &state.notes,
            &[old],
        )
        .await
        .unwrap();
        assert!(outcome.retry.is_none());
        assert_eq!(outcome.skipped.len(), 1, "{:?}", outcome.skipped);
        assert!(
            outcome.skipped[0].contains("does not open"),
            "{:?}",
            outcome.skipped
        );
    }

    /// MOBILE-11: a file the vault holds and this device has not downloaded
    /// keeps its name: a new local file takes `a-1.png`, and a file put
    /// there by hand is not sent in its place.
    #[tokio::test]
    async fn a_deferred_name_is_not_taken_by_a_local_file() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let lf: LargeFileRef = serde_json::from_value(json!({
            "version": 1, "manifest_id": "m1", "size": 734003200u64, "file_id": "f1",
        }))
        .unwrap();
        let st = AttachmentSyncState {
            note_id: "n1".into(),
            name: "a.png".into(),
            head_blob: head_for_v2("m1"),
            head_hlc: Some(hlc()),
            deferred: Some(lf),
            ..Default::default()
        };
        save_attachment_state(&state.core.db, &st).await.unwrap();
        let note = docs_dir(&state.core, &state.notes).join("n1.md");

        let reserved = deferred_names(&state.core, "n1").await.unwrap();
        let added = crate::attachments::store_attachment_stream(
            &note,
            "n1",
            "a.png",
            &reserved,
            Some(3),
            None,
            &mut &b"png"[..],
        )
        .unwrap();
        assert_eq!(added.name, "a-1.png");

        std::fs::write(attachments_dir_for(&note, "n1").join("a.png"), b"other").unwrap();
        let changes = collect(&state, &engine).await;
        let ids: Vec<&str> = changes.ops.iter().map(|op| op.entity_id.as_str()).collect();
        assert_eq!(ids, ["n1/a-1.png"]);
        assert_eq!(changes.errors.len(), 1, "{:?}", changes.errors);
        assert!(
            changes.errors[0].starts_with("a.png: "),
            "{:?}",
            changes.errors
        );
    }

    /// A note of `body`, `a.png` synced as it is (older than the note),
    /// and the tombstone of the file from another device, made now.
    async fn tombstoned(state: &crate::testing::States, body: &str) -> (PathBuf, PathBuf, Op) {
        tombstoned_at(state, body, chrono::Utc::now().timestamp_millis() as u64).await
    }

    /// As `tombstoned`, the tombstone stamped `wall_ms` by its device.
    async fn tombstoned_at(
        state: &crate::testing::States,
        body: &str,
        wall_ms: u64,
    ) -> (PathBuf, PathBuf, Op) {
        let note = add_note(state, "n1").await;
        std::fs::write(&note, body).unwrap();
        let dir = attachments_dir_for(&note, "n1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.png"), b"png").unwrap();
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(dir.join("a.png"))
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
        synced(state, "n1", "a.png").await;
        let stamp = Hlc {
            wall_ms,
            counter: 0,
            device_id: "dev-b".into(),
        };
        (note, dir, delete_op(ENTITY, "n1", "a.png", stamp))
    }

    async fn apply(state: &crate::testing::States, engine: &Engine, op: Op) -> ApplyOutcome {
        apply_remote(engine, None, &state.core, &state.sync, &state.notes, &[op])
            .await
            .unwrap()
    }

    /// A tombstone of a file the note here no longer links removes it.
    #[tokio::test]
    async fn a_tombstone_removes_a_file_the_note_does_not_link() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (_, dir, op) = tombstoned(&state, "no links").await;

        let outcome = apply(&state, &engine, op).await;
        assert_eq!(outcome.changed_notes, ["n1"]);
        assert!(!dir.join("a.png").exists());
        assert!(collect(&state, &engine).await.ops.is_empty());
    }

    /// Another device removed the file (its clean, or by hand) while the
    /// note here links it again: the link wins, the file stays and goes to
    /// the vault again, newer than the tombstone.
    #[tokio::test]
    async fn a_tombstone_keeps_a_file_the_note_links_and_sends_it_again() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (_, dir, op) = tombstoned(&state, "![](attachments/n1/a.png)").await;

        let outcome = apply(&state, &engine, op.clone()).await;
        assert!(outcome.changed_notes.is_empty());
        assert!(dir.join("a.png").exists());
        let st = load_attachment_state(&state.core.db, "n1", "a.png")
            .await
            .unwrap()
            .unwrap();
        assert!(st.deleted && st.head_hlc == Some(op.hlc.clone()));

        let changes = collect(&state, &engine).await;
        assert_eq!(changes.ops.len(), 1, "{:?}", changes.ops);
        assert!(!changes.ops[0].deleted && changes.ops[0].entity_id == "n1/a.png");
        assert!(changes.ops[0].hlc > op.hlc);
        assert!(dir.join("a.png").exists());
    }

    /// An unsaved draft that links the file keeps it as the body does.
    #[tokio::test]
    async fn a_tombstone_keeps_a_file_the_draft_links() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (_, dir, op) = tombstoned(&state, "no links").await;
        let draft = crate::files::draft_file_path(&state.core.app_data_dir, "n1").unwrap();
        std::fs::write(draft, "![](attachments/n1/a.png)").unwrap();

        apply(&state, &engine, op).await;
        assert!(dir.join("a.png").exists());
        let ids: Vec<String> = collect(&state, &engine)
            .await
            .ops
            .into_iter()
            .map(|op| op.entity_id)
            .collect();
        assert_eq!(ids, ["n1/a.png"]);
    }

    /// The tombstone came with a newer body (applied after the attachments)
    /// that no longer links the file, or with the note in the trash: the
    /// tombstone stands, nothing is sent, so no device gets the file back;
    /// with no version of the history linking it, the daily clean deletes
    /// it here.
    #[tokio::test]
    async fn a_kept_file_the_note_no_longer_links_stands_under_the_tombstone() {
        for trash in [false, true] {
            let state = crate::testing::States::new().await;
            let (engine, _vault) = local_vault().await;
            let (note, dir, op) = tombstoned(&state, "![](attachments/n1/a.png)").await;

            apply(&state, &engine, op).await;
            assert!(dir.join("a.png").exists());
            if trash {
                sqlx::query("UPDATE notes SET deleted = 1 WHERE id = 'n1'")
                    .execute(&state.core.db)
                    .await
                    .unwrap();
            } else {
                std::fs::write(&note, "the body of the other device").unwrap();
            }

            let changes = collect(&state, &engine).await;
            assert!(changes.ops.is_empty(), "{:?}", changes.ops);
            assert!(changes.errors.is_empty(), "{:?}", changes.errors);
            assert!(dir.join("a.png").exists(), "trash: {trash}");

            let run = clean_at(&state, now_ms()).await;
            assert_eq!(run.removed.len(), 1, "trash: {trash}");
            assert!(!dir.join("a.png").exists());
            assert!(collect(&state, &engine).await.ops.is_empty());
        }
    }

    /// A file newer than the note that no longer links it (an edit not
    /// saved yet may link it) is sent again, not removed.
    #[tokio::test]
    async fn a_kept_file_newer_than_its_note_is_sent_again() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (note, dir, op) = tombstoned(&state, "![](attachments/n1/a.png)").await;

        apply(&state, &engine, op).await;
        std::fs::write(&note, "no links").unwrap();
        let two_hours_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        std::fs::File::options()
            .write(true)
            .open(&note)
            .unwrap()
            .set_modified(two_hours_ago)
            .unwrap();

        let ids: Vec<String> = collect(&state, &engine)
            .await
            .ops
            .into_iter()
            .map(|op| op.entity_id)
            .collect();
        assert_eq!(ids, ["n1/a.png"]);
        assert!(dir.join("a.png").exists());
    }

    fn now_ms() -> u64 {
        chrono::Utc::now().timestamp_millis() as u64
    }

    const DAY: u64 = 24 * 60 * 60 * 1000;

    async fn clean_at(
        state: &crate::testing::States,
        at: u64,
    ) -> crate::attachments_clean::AutoClean {
        crate::attachments_clean::tests::cycle_ended(&state.core.db, at - 60_000).await;
        let hashes = &state.sync.file_hashes;
        crate::attachments_clean::auto_clean(&state.core.db, &state.core.app_data_dir, hashes, at)
            .await
            .unwrap()
            .expect("a day since the last run")
    }

    async fn collect_retiring(
        state: &crate::testing::States,
        engine: &Engine,
        clean: &crate::attachments_clean::AutoClean,
    ) -> LocalChanges {
        let mut clock = HlcClock::new("dev-a", None);
        collect_local_changes(
            engine,
            None,
            &state.core,
            &state.sync,
            &state.notes,
            &mut clock,
            &clean.retire_keys(),
        )
        .await
        .unwrap()
    }

    /// The states and records the collect leaves, saved as its commit does.
    async fn commit(state: &crate::testing::States, changes: &LocalChanges) {
        for st in &changes.states {
            save_attachment_state(&state.core.db, st).await.unwrap();
        }
        record_tombstoned(&state.core.db, &changes.records)
            .await
            .unwrap();
        crate::attachments_clean::record_keep_sent(&state.core.db, &changes.keep_sent)
            .await
            .unwrap();
        crate::attachments_clean::record_auto_gone(&state.core.db, &changes.auto_gone)
            .await
            .unwrap();
    }

    async fn recorded(state: &crate::testing::States, key: &str) -> Option<FileId> {
        crate::attachments_clean::load_tombstoned(&state.core.db)
            .await
            .get(key)
            .copied()
    }

    fn ids(changes: &LocalChanges) -> Vec<(String, bool)> {
        changes
            .ops
            .iter()
            .map(|op| (op.entity_id.clone(), op.deleted))
            .collect()
    }

    /// Point 1: a file of `n1` the text of another note links is linked:
    /// the tombstone of another device is not obeyed here, the file is
    /// recorded as kept under it, and the collect sends it again.
    #[tokio::test]
    async fn a_tombstone_keeps_a_file_another_note_links() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (_, dir, op) = tombstoned(&state, "no links").await;
        let other = add_note(&state, "n2").await;
        std::fs::write(&other, "see ![](attachments/n1/a.png)").unwrap();

        let outcome = apply(&state, &engine, op.clone()).await;
        assert!(outcome.changed_notes.is_empty());
        assert!(dir.join("a.png").exists());
        assert_eq!(
            recorded(&state, "n1/a.png").await,
            FileId::of(&dir.join("a.png"))
        );

        let changes = collect(&state, &engine).await;
        assert_eq!(ids(&changes), [("n1/a.png".to_string(), false)]);
        assert!(changes.ops[0].hlc > op.hlc);
        commit(&state, &changes).await;
        assert_eq!(recorded(&state, "n1/a.png").await, None, "sent again");
    }

    /// Point 1b: a link as the rich editor writes a resolved path back
    /// (`%2F`), to a page of the file (`#page=3`), keeps the file under the
    /// tombstone of another device.
    #[tokio::test]
    async fn a_tombstone_keeps_a_file_an_encoded_link_names() {
        for body in [
            "[a](attachments%2Fn1%2Fa.png)",
            "[a](attachments/n1/a.png#page=3)",
            "<img src=\"asset://localhost/%2Fdocs%2Fattachments%2Fn1%2Fa.png\">",
        ] {
            let state = crate::testing::States::new().await;
            let (engine, _vault) = local_vault().await;
            let (_, dir, op) = tombstoned(&state, body).await;
            apply(&state, &engine, op).await;
            assert!(dir.join("a.png").exists(), "{body}");
        }
    }

    /// Point 3: a file kept under the tombstone of a device whose clock is
    /// behind (stamped before the file was written here) is still the file
    /// of that tombstone: once no text links it, nothing is sent. The old
    /// rule compared the times and would have sent it back.
    #[tokio::test]
    async fn a_file_kept_under_a_tombstone_of_a_clock_behind_is_not_sent_again() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let two_days_ago = now_ms() - 2 * DAY;
        let (note, dir, op) =
            tombstoned_at(&state, "![](attachments/n1/a.png)", two_days_ago).await;
        apply(&state, &engine, op).await;
        assert!(dir.join("a.png").exists());
        std::fs::write(&note, "the body of the other device").unwrap();

        let changes = collect(&state, &engine).await;
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);
        assert!(changes.errors.is_empty(), "{:?}", changes.errors);
        assert!(dir.join("a.png").exists());
    }

    /// Point 3: no record, no tombstoned file. A file under a tombstone
    /// this device never recorded (a state of an older build) goes the
    /// ordinary way: sent.
    #[tokio::test]
    async fn a_file_under_a_tombstone_never_recorded_is_sent() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (note, dir, op) = tombstoned(&state, "![](attachments/n1/a.png)").await;
        apply(&state, &engine, op).await;
        record_tombstoned(&state.core.db, &[("n1/a.png".into(), None)])
            .await
            .unwrap();
        std::fs::write(&note, "no links").unwrap();

        let changes = collect(&state, &engine).await;
        assert_eq!(ids(&changes), [("n1/a.png".to_string(), false)]);
        assert!(dir.join("a.png").exists());
    }

    async fn snapshot(state: &crate::testing::States, body: &str) {
        crate::history::history_snapshot("n1", "n1", body, "save", None, &state.core.db)
            .await
            .unwrap();
    }

    /// The note links `a.png` (synced, older than the note) at a first run
    /// of the clean, then no longer: the file was removed from the text.
    async fn removed_from_text(state: &crate::testing::States, at: u64) -> (PathBuf, PathBuf) {
        let (note, dir, _) = tombstoned(state, "![](attachments/n1/a.png)").await;
        clean_at(state, at).await;
        std::fs::write(&note, "no links").unwrap();
        (note, dir)
    }

    /// What the automatic clean deleted (no version links it) goes out as
    /// a tombstone in the collect that follows it.
    #[tokio::test]
    async fn a_file_the_clean_removed_goes_out_as_a_tombstone() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let now = now_ms();
        let (_, dir) = removed_from_text(&state, now).await;

        assert_eq!(clean_at(&state, now + DAY).await.waiting, 1);
        assert!(collect(&state, &engine).await.ops.is_empty());
        let run = clean_at(&state, now + 8 * DAY).await;
        assert_eq!(run.removed.len(), 1);
        assert!(!dir.join("a.png").exists());

        let changes = collect_retiring(&state, &engine, &run).await;
        assert_eq!(changes.ops.len(), 1, "{:?}", changes.ops);
        assert!(changes.ops[0].deleted && changes.ops[0].entity_id == "n1/a.png");
    }

    /// A picture removed from the text that a version of the history links:
    /// after its seven days the tombstone goes, the file stays here, and no
    /// later collect sends it. Restoring the version (the body links it
    /// again) sends it again, newer than the tombstone.
    #[tokio::test]
    async fn a_removed_picture_a_version_links_leaves_the_vault_and_stays_here() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let now = now_ms();
        let (note, dir) = removed_from_text(&state, now).await;
        snapshot(&state, "![](attachments/n1/a.png)").await;

        clean_at(&state, now + DAY).await;
        let run = clean_at(&state, now + 8 * DAY).await;
        assert_eq!(run.retired.len(), 1);
        let changes = collect_retiring(&state, &engine, &run).await;
        assert_eq!(changes.ops.len(), 1, "{:?}", changes.ops);
        let tombstone = changes.ops[0].clone();
        assert!(tombstone.deleted && tombstone.entity_id == "n1/a.png");
        commit(&state, &changes).await;
        assert!(dir.join("a.png").exists());

        assert!(collect(&state, &engine).await.ops.is_empty());
        // The next runs keep it: the history still links it.
        let next = clean_at(&state, now + 9 * DAY).await;
        assert!(next.removed.is_empty() && next.retired.is_empty() && next.waiting == 0);
        assert!(collect(&state, &engine).await.ops.is_empty());
        assert!(dir.join("a.png").exists());

        // The version restored.
        std::fs::write(&note, "![](attachments/n1/a.png)").unwrap();
        let changes = collect(&state, &engine).await;
        assert_eq!(changes.ops.len(), 1, "{:?}", changes.ops);
        assert!(!changes.ops[0].deleted && changes.ops[0].entity_id == "n1/a.png");
        assert!(changes.ops[0].hlc > tombstone.hlc);
    }

    /// A retired file goes here at the next daily run once the history no
    /// longer links it, with no tombstone coming again.
    #[tokio::test]
    async fn a_retired_file_goes_once_the_history_forgets_it() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (_, dir, op) = tombstoned(&state, "no links").await;
        snapshot(&state, "![](attachments/n1/a.png)").await;
        apply(&state, &engine, op).await;
        let now = now_ms();
        assert!(clean_at(&state, now).await.removed.is_empty());
        assert!(dir.join("a.png").exists());

        sqlx::query("DELETE FROM note_history")
            .execute(&state.core.db)
            .await
            .unwrap();
        assert_eq!(clean_at(&state, now + DAY).await.removed.len(), 1);
        assert!(!dir.join("a.png").exists());
        assert!(collect(&state, &engine).await.ops.is_empty());
    }

    /// The tombstone of another device, of both forms, over a file the body
    /// here no longer links and a version of the history here does: the
    /// file stays here, nothing is sent.
    #[tokio::test]
    async fn a_remote_tombstone_keeps_a_file_the_history_links_and_sends_nothing() {
        for entity in [ENTITY, ENTITY_V2] {
            let state = crate::testing::States::new().await;
            let (engine, _vault) = local_vault().await;
            let (_, dir, mut op) = tombstoned(&state, "no links").await;
            op.entity_type = entity.into();
            if entity == ENTITY_V2 {
                let mut st = load_attachment_state(&state.core.db, "n1", "a.png")
                    .await
                    .unwrap()
                    .unwrap();
                st.head_blob = head_for_v2("m1");
                save_attachment_state(&state.core.db, &st).await.unwrap();
            }
            snapshot(&state, "![](attachments/n1/a.png)").await;

            let outcome = apply(&state, &engine, op).await;
            assert!(outcome.changed_notes.is_empty() && outcome.retry.is_none());
            assert!(dir.join("a.png").exists(), "{entity}");
            let st = load_attachment_state(&state.core.db, "n1", "a.png")
                .await
                .unwrap()
                .unwrap();
            assert!(st.deleted);
            let changes = collect(&state, &engine).await;
            assert!(changes.ops.is_empty(), "{entity}: {:?}", changes.ops);
            assert!(changes.errors.is_empty(), "{:?}", changes.errors);
        }
    }

    /// A large attachment is retired as a small one: its tombstone is of
    /// its form, and it is not uploaded again.
    #[tokio::test]
    async fn a_large_attachment_is_retired_in_its_own_form() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let now = now_ms();
        let (_, dir) = removed_from_text(&state, now).await;
        let mut st = load_attachment_state(&state.core.db, "n1", "a.png")
            .await
            .unwrap()
            .unwrap();
        st.head_blob = head_for_v2("m1");
        save_attachment_state(&state.core.db, &st).await.unwrap();
        snapshot(&state, "![](attachments/n1/a.png)").await;

        clean_at(&state, now + DAY).await;
        let run = clean_at(&state, now + 8 * DAY).await;
        let changes = collect_retiring(&state, &engine, &run).await;
        assert_eq!(changes.ops.len(), 1, "{:?}", changes.ops);
        assert_eq!(changes.ops[0].entity_type, ENTITY_V2);
        assert!(changes.ops[0].deleted);
        commit(&state, &changes).await;
        assert!(dir.join("a.png").exists());
        assert!(collect(&state, &engine).await.ops.is_empty());
    }

    /// A new binding forgets every state: a retired file is not uploaded,
    /// its tombstone goes again and it stays here; a file of the note's
    /// list no text ever linked is uploaded as before.
    #[tokio::test]
    async fn a_new_binding_does_not_upload_a_retired_file() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (note, dir, op) = tombstoned(&state, "no links").await;
        snapshot(&state, "![](attachments/n1/a.png)").await;
        apply(&state, &engine, op).await;
        std::fs::write(dir.join("list.pdf"), b"pdf").unwrap();
        let old = std::fs::metadata(dir.join("a.png"))
            .unwrap()
            .modified()
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(dir.join("list.pdf"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(std::fs::metadata(&note).unwrap().modified().unwrap() > old);

        sqlx::query("DELETE FROM sync_attachment_state")
            .execute(&state.core.db)
            .await
            .unwrap();
        let changes = collect(&state, &engine).await;
        let mut ops: Vec<(String, bool)> = changes
            .ops
            .iter()
            .map(|op| (op.entity_id.clone(), op.deleted))
            .collect();
        ops.sort();
        assert_eq!(
            ops,
            [
                ("n1/a.png".to_string(), true),
                ("n1/list.pdf".to_string(), false)
            ]
        );
        commit(&state, &changes).await;
        assert!(dir.join("a.png").exists());
        assert!(collect(&state, &engine).await.ops.is_empty());
    }

    /// `scan.pdf` deleted here two hours ago (its tombstone sent), another
    /// `scan.pdf` of `bytes` attached an hour ago with no link (a file of
    /// the list), the note saved since.
    async fn attached_again(state: &crate::testing::States, bytes: &[u8]) -> PathBuf {
        let note = add_note(state, "n1").await;
        let dir = attachments_dir_for(&note, "n1");
        std::fs::create_dir_all(&dir).unwrap();
        let now = std::time::SystemTime::now();
        let ms = |t: std::time::SystemTime| {
            t.duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
        };
        let deleted_at = now - std::time::Duration::from_secs(7200);
        let st = AttachmentSyncState {
            note_id: "n1".into(),
            name: "scan.pdf".into(),
            head_blob: "b1".into(),
            head_hlc: Some(Hlc {
                wall_ms: ms(deleted_at),
                counter: 0,
                device_id: "dev-a".into(),
            }),
            synced_hash: sha256_hex(b"png"),
            deleted: true,
            deferred: None,
        };
        save_attachment_state(&state.core.db, &st).await.unwrap();
        std::fs::write(dir.join("scan.pdf"), bytes).unwrap();
        std::fs::File::options()
            .write(true)
            .open(dir.join("scan.pdf"))
            .unwrap()
            .set_modified(now - std::time::Duration::from_secs(3600))
            .unwrap();
        std::fs::write(&note, "no links, saved after the file").unwrap();
        dir
    }

    /// A file attached again under the name of one deleted is not the
    /// file of the tombstone, whatever its bytes: the daily clean leaves it,
    /// and the collect sends it as any new file.
    #[tokio::test]
    async fn a_file_attached_again_under_a_deleted_name_is_sent() {
        for bytes in [&b"other bytes"[..], b"png"] {
            let state = crate::testing::States::new().await;
            let (engine, _vault) = local_vault().await;
            let dir = attached_again(&state, bytes).await;

            let run = clean_at(&state, now_ms()).await;
            assert!(run.removed.is_empty() && run.retired.is_empty(), "{run:?}");
            assert!(dir.join("scan.pdf").exists());

            let changes = collect(&state, &engine).await;
            let ops: Vec<(&str, bool)> = changes
                .ops
                .iter()
                .map(|op| (op.entity_id.as_str(), op.deleted))
                .collect();
            assert_eq!(ops, [("n1/scan.pdf", false)], "{bytes:?}");
        }
    }

    /// The predicate: the very file this device recorded under the
    /// tombstone, with the bytes synced, and nothing else; no clock read.
    #[test]
    fn the_tombstoned_file_is_the_one_recorded_under_the_tombstone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, b"png").unwrap();
        let file = FileId::of(&path);
        let st = AttachmentSyncState {
            note_id: "n1".into(),
            name: "a.png".into(),
            // A clock of another device far behind changes nothing.
            head_hlc: Some(Hlc {
                wall_ms: 1,
                counter: 0,
                device_id: "dev-b".into(),
            }),
            synced_hash: sha256_hex(b"png"),
            deleted: true,
            ..Default::default()
        };
        let same = || Some(sha256_hex(b"png"));
        assert!(is_tombstoned_file(&st, &path, file, same));
        assert!(!is_tombstoned_file(&st, &path, file, || Some(sha256_hex(
            b"other"
        ))));
        assert!(!is_tombstoned_file(&st, &path, None, same), "no record");
        let other = file.map(|f| FileId {
            mtime_ms: f.mtime_ms + 1,
            ..f
        });
        assert!(
            !is_tombstoned_file(&st, &path, other, same),
            "written again"
        );
        let live = AttachmentSyncState {
            deleted: false,
            ..st.clone()
        };
        assert!(!is_tombstoned_file(&live, &path, file, same));
        let never_synced = AttachmentSyncState {
            synced_hash: String::new(),
            ..st.clone()
        };
        assert!(!is_tombstoned_file(&never_synced, &path, file, same));
        assert!(!is_tombstoned_file(
            &st,
            &dir.path().join("gone.png"),
            file,
            same
        ));
    }

    // ── Two devices: what the user keeps ──────────────────────────────────

    /// The JSON of a payload holds `keep` and `auto` only when set.
    #[test]
    fn the_flags_of_a_payload_are_absent_when_false() {
        let put = make_op_v1("n1", "a.png", hlc(), "b1".into(), 3);
        let tombstone = delete_op(ENTITY, "n1", "a.png", hlc());
        assert!(put.payload.get("keep").is_none(), "{}", put.payload);
        assert!(tombstone.payload.get("auto").is_none());
        let kept = flagged(put, "keep", true);
        assert_eq!(kept.payload["keep"], json!(true));
        let read: AttachmentPayload = serde_json::from_value(kept.payload).unwrap();
        assert!(read.keep && !read.auto);
        let auto = flagged(tombstone, "auto", true);
        let read: AttachmentPayload = serde_json::from_value(auto.payload.clone()).unwrap();
        assert!(read.auto && !read.keep);
        assert_eq!(
            serde_json::to_value(&read).unwrap(),
            auto.payload,
            "written as read"
        );
        assert!(!flagged(
            make_op_v1("n1", "a.png", hlc(), "b1".into(), 3),
            "keep",
            false
        )
        .payload
        .as_object()
        .unwrap()
        .contains_key("keep"));
    }

    async fn apply_all(
        state: &crate::testing::States,
        engine: &Engine,
        ops: &[Op],
    ) -> ApplyOutcome {
        apply_remote(engine, None, &state.core, &state.sync, &state.notes, ops)
            .await
            .unwrap()
    }

    async fn kept_of(state: &crate::testing::States) -> Option<FileId> {
        crate::attachments_clean::load_kept(&state.core.db)
            .await
            .get("n1/a.png")
            .copied()
    }

    /// `n1` of `body` on devices A and B over one vault, `a.png` attached
    /// on A an hour ago, sent and applied on B, the note of B saved since.
    /// Returns the files of A and B and the put.
    async fn shared(
        a: &crate::testing::States,
        b: &crate::testing::States,
        engine: &Engine,
        body: &str,
    ) -> (PathBuf, PathBuf, Op) {
        let note_a = add_note(a, "n1").await;
        let note_b = add_note(b, "n1").await;
        std::fs::write(&note_a, body).unwrap();
        let dir = attachments_dir_for(&note_a, "n1");
        std::fs::create_dir_all(&dir).unwrap();
        let file_a = dir.join("a.png");
        std::fs::write(&file_a, b"png").unwrap();
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&file_a)
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
        let changes = collect(a, engine).await;
        assert_eq!(ids(&changes), [("n1/a.png".to_string(), false)]);
        commit(a, &changes).await;
        let put = changes.ops[0].clone();
        apply_all(b, engine, std::slice::from_ref(&put)).await;
        let file_b = attachments_dir_for(&note_b, "n1").join("a.png");
        assert!(file_b.exists());
        std::fs::File::options()
            .write(true)
            .open(&file_b)
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
        std::fs::write(&note_b, body).unwrap();
        (file_a, file_b, put)
    }

    /// Both notes no longer link `a.png` (the note synced).
    fn unlink(a: &crate::testing::States, b: &crate::testing::States) {
        for state in [a, b] {
            let note = docs_dir(&state.core, &state.notes).join("n1.md");
            std::fs::write(note, "no links").unwrap();
        }
    }

    /// Point 1: the user keeps a file on A; the put goes again with `keep`,
    /// B keeps it too: its clean never takes it and its list gives no time
    /// of removal. Neither device sends the put once more.
    #[tokio::test]
    async fn a_file_kept_on_one_device_is_kept_on_the_other() {
        let a = crate::testing::States::new().await;
        let b = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (_, file_b, _) = shared(&a, &b, &engine, "![](attachments/n1/a.png)").await;
        let now = now_ms();
        clean_at(&b, now).await;
        unlink(&a, &b);

        crate::attachments::keep_attachment(&a.core, "n1", "a.png")
            .await
            .unwrap();
        let changes = collect(&a, &engine).await;
        assert_eq!(ids(&changes), [("n1/a.png".to_string(), false)]);
        assert_eq!(changes.ops[0].payload["keep"], json!(true));
        commit(&a, &changes).await;
        let outcome = apply_all(&b, &engine, &changes.ops).await;
        assert_eq!(outcome.changed_notes, ["n1"]);
        assert_eq!(kept_of(&b).await, FileId::of(&file_b));

        for day in [1, 8, 15] {
            let run = clean_at(&b, now + day * DAY).await;
            assert!(run.removed.is_empty() && run.retired.is_empty() && run.waiting == 0);
        }
        assert!(file_b.exists());
        let list = crate::attachments::list_attachments(&b.core, "n1".into())
            .await
            .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].auto_remove_at_ms, None);
        assert!(collect(&a, &engine).await.ops.is_empty(), "sent once");
        assert!(collect(&b, &engine).await.ops.is_empty(), "no echo");
    }

    /// Point 1: B's clean let the file go before A's keep came (`auto`);
    /// A, whose user keeps it, keeps it and sends it again with `keep`;
    /// B has the file again and keeps it.
    #[tokio::test]
    async fn a_kept_file_the_clean_of_another_device_let_go_comes_back() {
        let a = crate::testing::States::new().await;
        let b = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (file_a, file_b, _) = shared(&a, &b, &engine, "![](attachments/n1/a.png)").await;
        let now = now_ms();
        clean_at(&b, now).await;
        unlink(&a, &b);
        assert_eq!(clean_at(&b, now + DAY).await.waiting, 1);
        let run = clean_at(&b, now + 8 * DAY).await;
        assert_eq!(run.removed.len(), 1);
        assert!(!file_b.exists());
        let changes = collect_retiring(&b, &engine, &run).await;
        assert_eq!(ids(&changes), [("n1/a.png".to_string(), true)]);
        assert_eq!(changes.ops[0].payload["auto"], json!(true));
        commit(&b, &changes).await;
        assert!(crate::attachments_clean::load_auto_gone(&b.core.db)
            .await
            .is_empty());

        crate::attachments::keep_attachment(&a.core, "n1", "a.png")
            .await
            .unwrap();
        apply_all(&a, &engine, &changes.ops).await;
        assert!(file_a.exists(), "kept on A");
        assert_eq!(recorded(&a, "n1/a.png").await, None);
        let back = collect(&a, &engine).await;
        assert_eq!(ids(&back), [("n1/a.png".to_string(), false)]);
        assert_eq!(back.ops[0].payload["keep"], json!(true));
        assert!(back.ops[0].hlc > changes.ops[0].hlc);
        commit(&a, &back).await;

        apply_all(&b, &engine, &back.ops).await;
        assert!(file_b.exists(), "back on B");
        assert_eq!(kept_of(&b).await, FileId::of(&file_b));
        let run = clean_at(&b, now + 9 * DAY).await;
        assert!(run.removed.is_empty() && run.retired.is_empty());
    }

    /// Point 1: a deletion by hand on B wins over a keep of A: the file
    /// goes on A and its keep is forgotten there and on B.
    #[tokio::test]
    async fn a_deletion_by_hand_wins_over_a_keep() {
        let a = crate::testing::States::new().await;
        let b = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (file_a, file_b, _) = shared(&a, &b, &engine, "no links").await;
        crate::attachments::keep_attachment(&a.core, "n1", "a.png")
            .await
            .unwrap();
        let kept = collect(&a, &engine).await;
        commit(&a, &kept).await;
        apply_all(&b, &engine, &kept.ops).await;
        assert!(kept_of(&b).await.is_some());

        crate::attachments::delete_attachment(&b.core, "n1", "a.png")
            .await
            .unwrap();
        assert!(!file_b.exists());
        assert_eq!(kept_of(&b).await, None, "forgotten by the deletion");
        let changes = collect(&b, &engine).await;
        assert_eq!(ids(&changes), [("n1/a.png".to_string(), true)]);
        assert!(changes.ops[0].payload.get("auto").is_none());
        commit(&b, &changes).await;

        apply_all(&a, &engine, &changes.ops).await;
        assert!(!file_a.exists(), "deleted on A");
        assert_eq!(kept_of(&a).await, None);
        assert!(collect(&a, &engine).await.ops.is_empty());
    }

    /// Point 1: a put without `keep` (the same bytes sent again by a device
    /// that does not keep the file) changes no keep.
    #[tokio::test]
    async fn a_put_without_keep_leaves_the_keep_alone() {
        let a = crate::testing::States::new().await;
        let b = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let (file_a, _, put) = shared(&a, &b, &engine, "no links").await;
        crate::attachments::keep_attachment(&a.core, "n1", "a.png")
            .await
            .unwrap();
        let before = kept_of(&a).await;
        assert_eq!(before, FileId::of(&file_a));
        let mut again = put.clone();
        again.hlc = Hlc {
            wall_ms: put.hlc.wall_ms + 1000,
            counter: 0,
            device_id: "dev-b".into(),
        };
        let outcome = apply_all(&a, &engine, &[again]).await;
        assert!(outcome.retry.is_none());
        assert_eq!(kept_of(&a).await, before);
        assert_eq!(kept_of(&b).await, None);
    }

    /// Point 1: a file this device retired (kept here for the history) that
    /// the user then keeps goes to the vault again, with `keep`.
    #[tokio::test]
    async fn a_retired_file_the_user_keeps_is_sent_again() {
        let state = crate::testing::States::new().await;
        let (engine, _vault) = local_vault().await;
        let now = now_ms();
        let (_, dir) = removed_from_text(&state, now).await;
        snapshot(&state, "![](attachments/n1/a.png)").await;
        clean_at(&state, now + DAY).await;
        let run = clean_at(&state, now + 8 * DAY).await;
        assert_eq!(run.retired.len(), 1);
        let changes = collect_retiring(&state, &engine, &run).await;
        assert_eq!(changes.ops[0].payload["auto"], json!(true));
        commit(&state, &changes).await;
        assert!(collect(&state, &engine).await.ops.is_empty());

        crate::attachments::keep_attachment(&state.core, "n1", "a.png")
            .await
            .unwrap();
        let changes = collect(&state, &engine).await;
        assert_eq!(ids(&changes), [("n1/a.png".to_string(), false)]);
        assert_eq!(changes.ops[0].payload["keep"], json!(true));
        commit(&state, &changes).await;
        assert_eq!(recorded(&state, "n1/a.png").await, None);
        assert!(dir.join("a.png").exists());
        assert!(collect(&state, &engine).await.ops.is_empty());
    }
}
