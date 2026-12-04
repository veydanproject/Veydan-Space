// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The clean of attachments: a file removed from the text of its note
//! leaves the vault, and this device, by itself (the owner, 2026-12-04).
//! When the clean is not sure, the file stays: an orphan kept for good is a
//! miss, a file deleted wrongly is a loss.
//!
//! - `Refs`        — which files the texts of every note link now (loose)
//! - `Ledger`      — what the clean saw: files linked, files counting days
//! - `Kept`        — files the user wants without a link (the `keep` of a
//!   put carries it to the other devices)
//! - `Tombstoned`  — files this device keeps under a tombstone (sync's own)
//! - `KeepSent`, `AutoGone` — what the collect still owes the vault
//! - `auto_clean`  — the daily clean, in the collect of sync
//! - `collect_orphans` — the manual clean of a computer

use crate::attachments::{attachments_dir_for, body_references, is_staging_name, OrphanAttachment};
use crate::files::{draft_file_path, read_note_file, resolve_note_abs_path, valid_id};
use crate::history::decompress_content;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use veydan_core::{settings, AppError, CmdResult};
use veydan_sync_host::config::LAST_CLEAN_CYCLE_KEY;

type Db = sqlx::Pool<sqlx::Sqlite>;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// How long a file removed from the text of its note stays in the vault.
pub(crate) const ORPHAN_GRACE_MS: u64 = 7 * DAY_MS;

/// `<note_id>/<name>`, the key of a file in every record here.
pub(crate) fn file_key(note_id: &str, name: &str) -> String {
    format!("{note_id}/{name}")
}

// ── The identity of a file ────────────────────────────────────────────────────

/// What tells one file from another under the same name on this device:
/// its time of writing (ms) and its size. A file attached again, replaced
/// or brought by sync is written anew, so it is another file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileId {
    pub mtime_ms: u64,
    pub size: u64,
}

impl FileId {
    pub(crate) fn of_meta(meta: &std::fs::Metadata) -> Option<Self> {
        let mtime_ms = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis();
        Some(Self {
            mtime_ms: u64::try_from(mtime_ms).ok()?,
            size: meta.len(),
        })
    }

    pub(crate) fn of(path: &Path) -> Option<Self> {
        Self::of_meta(&std::fs::metadata(path).ok()?)
    }
}

// ── Who links a file now ──────────────────────────────────────────────────────

/// How much of a line after `attachments/<id>/` a mention keeps: a name is
/// at most 255 bytes, encoded twice at most three times that.
const TAIL_BYTES: usize = 1024;

/// A text's mention of a file of a note: what follows `attachments/<id>/`
/// up to the end of its line.
struct Mention {
    tail: String,
    /// The note whose text it is is in the trash.
    trashed: bool,
}

/// Which files the bodies and the unsaved drafts of every note link now,
/// each text read and scanned once. The match is loose (`loose_match`):
/// a wrong "linked" only keeps a file. A note whose file or draft cannot be
/// read links every file of its own.
#[derive(Default)]
pub(crate) struct Refs {
    mentions: HashMap<String, Vec<Mention>>,
    unread: HashSet<String>,
}

/// What a read of the texts saw of a note: its row and the size and times
/// of its file and its draft (none: no draft).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    id: String,
    deleted: bool,
    note: Stamp,
    draft: Option<Stamp>,
}

/// A file as the file system tells it: a rewrite changes it even when the
/// time of writing is put back (the time of the change, on unix).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    changed: (i64, i64, u64),
}

impl Stamp {
    fn of(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            changed: {
                use std::os::unix::fs::MetadataExt;
                (meta.ctime(), meta.ctime_nsec(), meta.ino())
            },
        })
    }
}

/// The last texts read, per data folder, with what the read saw.
type Memo = HashMap<PathBuf, (Vec<Seen>, Arc<Refs>)>;
static MEMO: Mutex<Option<Memo>> = Mutex::new(None);

impl Refs {
    /// The texts of every note, read again only when a note, its file or
    /// its draft changed since the last read of this data folder (a sync
    /// cycle a minute asks for them while a file is kept under a
    /// tombstone). A file whose state cannot be told is read, and nothing
    /// is kept for the next time.
    pub(crate) async fn load(db: &Db, app_data_dir: &Path) -> CmdResult<Arc<Self>> {
        let rows: Vec<(String, String, i64)> =
            sqlx::query_as("SELECT id, file_path, deleted FROM notes ORDER BY id")
                .fetch_all(db)
                .await
                .map_err(AppError::db)?;
        let rows: Vec<(String, PathBuf, bool)> = rows
            .into_iter()
            .map(|(id, file_path, deleted)| {
                let note_file = resolve_note_abs_path(app_data_dir, &file_path);
                (id, note_file, deleted != 0)
            })
            .collect();
        let seen = seen(app_data_dir, &rows);
        if let Some(seen) = &seen {
            let memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((was, refs)) = memo.as_ref().and_then(|m| m.get(app_data_dir)) {
                if was == seen {
                    return Ok(refs.clone());
                }
            }
        }
        let refs = Arc::new(Self::read(app_data_dir, &rows));
        let mut memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
        let memo = memo.get_or_insert_with(HashMap::new);
        match seen {
            Some(seen) => {
                memo.insert(app_data_dir.to_path_buf(), (seen, refs.clone()));
            }
            None => {
                memo.remove(app_data_dir);
            }
        }
        Ok(refs)
    }

    fn read(app_data_dir: &Path, rows: &[(String, PathBuf, bool)]) -> Self {
        let mut refs = Refs::default();
        for (id, note_file, trashed) in rows {
            match read_note_file(note_file) {
                Ok((_, _, body)) => refs.scan(&body, *trashed),
                Err(_) => {
                    refs.unread.insert(id.clone());
                }
            }
            match read_draft(app_data_dir, id) {
                Ok(Some(draft)) => refs.scan(&draft, *trashed),
                Ok(None) => {}
                Err(_) => {
                    refs.unread.insert(id.clone());
                }
            }
        }
        refs
    }

    /// Whether a text of some note could not be read: it may link any file.
    pub(crate) fn any_unread(&self) -> bool {
        !self.unread.is_empty()
    }

    fn scan(&mut self, text: &str, trashed: bool) {
        for (note_id, tail) in mentions(text) {
            self.mentions.entry(note_id).or_default().push(Mention {
                tail: tail.to_string(),
                trashed,
            });
        }
    }

    /// Whether a text links the file `name` of the note `note_id`: the
    /// texts of notes in the trash count only `with_trash`.
    pub(crate) fn linked(&self, note_id: &str, name: &str, with_trash: bool) -> bool {
        if self.unread.contains(note_id) {
            return true;
        }
        let forms = name_forms(name);
        self.mentions.get(note_id).is_some_and(|list| {
            list.iter()
                .filter(|m| with_trash || !m.trashed)
                .any(|m| forms.iter().any(|f| loose_match(&m.tail, f)))
        })
    }
}

/// What a read of the texts of `rows` would see now; `None` when the state
/// of a file cannot be told (a note file that is not there is unread, and
/// is read each time).
fn seen(app_data_dir: &Path, rows: &[(String, PathBuf, bool)]) -> Option<Vec<Seen>> {
    rows.iter()
        .map(|(id, note_file, deleted)| {
            let draft = match draft_file_path(app_data_dir, id).map(|p| Stamp::of(&p)) {
                None => None,
                Some(Ok(stamp)) => Some(stamp),
                Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
                Some(Err(_)) => return None,
            };
            Some(Seen {
                id: id.clone(),
                deleted: *deleted,
                note: Stamp::of(note_file).ok()?,
                draft,
            })
        })
        .collect()
}

/// The separators of a path a text may hold: `/`, a Windows `\`, and the
/// slash percent-encoded once or twice (a resolved URL the rich editor
/// wrote back into the text).
const SEPARATORS: &[&str] = &["/", "\\", "%2F", "%2f", "%252F", "%252f"];

fn separator_at(text: &str, at: usize) -> Option<usize> {
    SEPARATORS
        .iter()
        .find(|s| text[at..].starts_with(*s))
        .map(|s| s.len())
}

/// Every `attachments<sep><id><sep>` of `text`: the note id and the rest of
/// the line after it.
fn mentions(text: &str) -> Vec<(String, &str)> {
    let mut out = Vec::new();
    let mut start = 0;
    while let Some(rel) = text[start..].find("attachments") {
        let at = start + rel + "attachments".len();
        start = at;
        let Some(sep) = separator_at(text, at) else {
            continue;
        };
        let id_at = at + sep;
        let id_len = text[id_at..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(text.len() - id_at);
        let id = &text[id_at..id_at + id_len];
        if !valid_id(id) {
            continue;
        }
        let Some(sep) = separator_at(text, id_at + id_len) else {
            continue;
        };
        let tail_at = id_at + id_len + sep;
        let line_end = text[tail_at..]
            .find('\n')
            .map_or(text.len(), |n| tail_at + n);
        let mut end = line_end.min(tail_at + TAIL_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        out.push((id.to_string(), &text[tail_at..end]));
    }
    out
}

/// The ways a text may spell a file name after its folder: raw, as
/// `encodeURIComponent`, in the app's encoding (also `'` `(` `)`), and both
/// encodings encoded once more (`%` as `%25`, a resolved URL written back).
fn name_forms(name: &str) -> Vec<String> {
    let uri = encode_path_name(name, true);
    let app = encode_path_name(name, false);
    let mut forms = vec![
        name.to_string(),
        uri.replace('%', "%25"),
        app.replace('%', "%25"),
        uri,
        app,
    ];
    forms.sort();
    forms.dedup();
    forms
}

/// Whether `tail` starts with `form` (ASCII case aside) and the link ends
/// there: whatever follows ends it unless it clearly goes on with a file
/// name (a letter, a digit, `-`, `_`, `%`, or a `.` before a letter or a
/// digit). So `a.pdf#page=3`, `a.png?x`, `a.png,` and `a.png.` at the end
/// of a sentence link `a.png`, and `a.png.bak` does not.
fn loose_match(tail: &str, form: &str) -> bool {
    let Some(head) = tail.get(..form.len()) else {
        return false;
    };
    if !head.eq_ignore_ascii_case(form) {
        return false;
    }
    let mut rest = tail[form.len()..].chars();
    match rest.next() {
        None => true,
        Some(c) if c.is_alphanumeric() || matches!(c, '-' | '_' | '%') => false,
        Some('.') => !rest.next().is_some_and(char::is_alphanumeric),
        Some(_) => true,
    }
}

/// Whether `text` links the file `name` of the note `note_id` (loose).
fn text_links(text: &str, note_id: &str, name: &str) -> bool {
    let forms = name_forms(name);
    mentions(text)
        .into_iter()
        .any(|(id, tail)| id == note_id && forms.iter().any(|f| loose_match(tail, f)))
}

fn encode_path_name(name: &str, keep_parens: bool) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        let plain = ch.is_ascii_alphanumeric()
            || matches!(ch, '-' | '_' | '.' | '!' | '~' | '*')
            || (keep_parens && matches!(ch, '\'' | '(' | ')'));
        if plain {
            out.push(ch);
            continue;
        }
        let mut buf = [0; 4];
        for b in ch.encode_utf8(&mut buf).bytes() {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The unsaved draft of a note: `None` when there is none.
pub(crate) fn read_draft(app_data_dir: &Path, note_id: &str) -> std::io::Result<Option<String>> {
    match draft_file_path(app_data_dir, note_id).map(std::fs::read_to_string) {
        None => Ok(None),
        Some(Ok(draft)) => Ok(Some(draft)),
        Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Some(Err(e)) => Err(e),
    }
}

/// Whether a kept version of a note's history links a file (loose), each
/// history read once. It only chooses between deleting a file here and
/// keeping it here (retired): `None`, a history that cannot be read, keeps.
pub(crate) struct HistoryLinks<'a> {
    db: &'a Db,
    read: HashMap<String, Option<Vec<String>>>,
}

impl<'a> HistoryLinks<'a> {
    pub(crate) fn new(db: &'a Db) -> Self {
        Self {
            db,
            read: HashMap::new(),
        }
    }

    pub(crate) async fn known(&mut self, note_id: &str, name: &str) -> Option<bool> {
        if !self.read.contains_key(note_id) {
            let versions = history_texts(self.db, note_id).await;
            self.read.insert(note_id.to_string(), versions);
        }
        self.read
            .get(note_id)?
            .as_ref()
            .map(|versions| versions.iter().any(|v| text_links(v, note_id, name)))
    }

    /// Only a history read that links nothing lets the file go here.
    pub(crate) async fn keeps(&mut self, note_id: &str, name: &str) -> bool {
        self.known(note_id, name).await != Some(false)
    }
}

/// Every kept version of a note's history; `None` when one cannot be read.
async fn history_texts(db: &Db, note_id: &str) -> Option<Vec<String>> {
    let versions: Vec<(Vec<u8>,)> =
        sqlx::query_as("SELECT content FROM note_history WHERE note_id = ?")
            .bind(note_id)
            .fetch_all(db)
            .await
            .ok()?;
    versions
        .into_iter()
        .map(|(content,)| decompress_content(&content).ok())
        .collect()
}

// ── The records of this device ────────────────────────────────────────────────

/// The device-local key of the ledger; no synced setting. Written by the
/// automatic clean alone.
const LEDGER_KEY: &str = "notes_attachment_orphans";
/// Files the user keeps with no link; written by `note_attachment_keep` alone.
const KEPT_KEY: &str = "notes_attachment_kept";
/// Files this device keeps under a tombstone; written by sync alone (the
/// apply of a tombstone, the collect, the clean in it) and by the manual
/// clean, which forgets the files it deletes.
const TOMBSTONED_KEY: &str = "notes_attachment_tombstoned";
/// Kept files whose put with `keep` the vault has (sent or applied here);
/// written by sync alone. A kept file not in it is sent again.
const KEEP_SENT_KEY: &str = "notes_attachment_keep_sent";
/// Files the automatic clean deleted whose tombstone (with `auto`) the
/// collect has not committed yet; written by sync alone.
const AUTO_GONE_KEY: &str = "notes_attachment_auto_gone";

/// Every change of the maps of files above goes through this lock: a
/// command (keep, delete, the manual clean) and the cycle of sync write
/// the same rows, and none may lose the other's change.
static RECORDS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A file counting its days: since when, and which file it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Waiting {
    pub since_ms: u64,
    pub file: FileId,
}

/// What the clean saw at its last run. The evidence that a file was
/// removed from its text is here alone, and of that very file: its own
/// note linked it (strictly) at a run, and it is still the same file.
/// A ledger that cannot be read is an empty one: nothing was let go.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Ledger {
    #[serde(default)]
    pub last_run_ms: Option<u64>,
    /// Files their own note's body or draft linked at the last run.
    #[serde(default)]
    pub linked: BTreeMap<String, FileId>,
    /// Files removed from the text, counting their days.
    #[serde(default)]
    pub first_seen: BTreeMap<String, Waiting>,
}

impl Ledger {
    pub(crate) async fn load(db: &Db) -> Self {
        settings::get_json(db, LEDGER_KEY).await.unwrap_or_default()
    }

    /// Whether the clean holds evidence that `file` was removed from its text.
    pub(crate) fn evidence(&self, key: &str, file: FileId) -> bool {
        self.linked.get(key) == Some(&file)
            || self.first_seen.get(key).is_some_and(|w| w.file == file)
    }

    /// When the file leaves the vault, if it is counting its days.
    pub(crate) fn leaves_at(&self, key: &str, file: FileId) -> Option<u64> {
        self.first_seen
            .get(key)
            .filter(|w| w.file == file)
            .map(|w| w.since_ms.saturating_add(ORPHAN_GRACE_MS))
    }

    /// The entries of a note whose folder or texts were not read stay.
    fn carry(&mut self, from: &Ledger, note_id: &str) {
        let prefix = format!("{note_id}/");
        let mine = |key: &&String| key.starts_with(&prefix);
        for (key, file) in from
            .linked
            .range(prefix.clone()..)
            .take_while(|(k, _)| mine(k))
        {
            self.linked.insert(key.clone(), *file);
        }
        for (key, w) in from
            .first_seen
            .range(prefix.clone()..)
            .take_while(|(k, _)| mine(k))
        {
            self.first_seen.insert(key.clone(), *w);
        }
    }
}

/// A map of files to their identity, kept as JSON under a settings key.
async fn load_files(db: &Db, key: &str) -> BTreeMap<String, FileId> {
    settings::get_json(db, key).await.unwrap_or_default()
}

/// The files the user keeps though no text links them (`note_attachment_keep`).
pub(crate) async fn load_kept(db: &Db) -> BTreeMap<String, FileId> {
    load_files(db, KEPT_KEY).await
}

/// Set (`Some`) or forget (`None`) entries of the map of files under `key`.
async fn change_files(db: &Db, key: &str, changes: &[(String, Option<FileId>)]) -> CmdResult<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let _held = RECORDS.lock().await;
    let mut files = load_files(db, key).await;
    let before = files.clone();
    for (name, file) in changes {
        match file {
            Some(file) => files.insert(name.clone(), *file),
            None => files.remove(name),
        };
    }
    if files == before {
        return Ok(());
    }
    settings::set_json(db, key, &files).await
}

/// Keep a file for good, whatever the texts link.
pub(crate) async fn keep_file(db: &Db, key: String, file: FileId) -> CmdResult<()> {
    change_files(db, KEPT_KEY, &[(key, Some(file))]).await
}

/// No longer keep these files (deleted by hand, here or on another device).
pub(crate) async fn forget_kept(db: &Db, keys: &[String]) -> CmdResult<()> {
    let changes: Vec<_> = keys.iter().map(|k| (k.clone(), None)).collect();
    change_files(db, KEPT_KEY, &changes).await
}

/// The kept files whose put with `keep` the vault has.
pub(crate) async fn load_keep_sent(db: &Db) -> BTreeMap<String, FileId> {
    load_files(db, KEEP_SENT_KEY).await
}

pub(crate) async fn record_keep_sent(
    db: &Db,
    changes: &[(String, Option<FileId>)],
) -> CmdResult<()> {
    change_files(db, KEEP_SENT_KEY, changes).await
}

/// The files the automatic clean deleted whose tombstone is still owed.
pub(crate) async fn load_auto_gone(db: &Db) -> BTreeMap<String, FileId> {
    load_files(db, AUTO_GONE_KEY).await
}

pub(crate) async fn record_auto_gone(
    db: &Db,
    changes: &[(String, Option<FileId>)],
) -> CmdResult<()> {
    change_files(db, AUTO_GONE_KEY, changes).await
}

/// The files this device keeps under a tombstone, as it held them then.
pub(crate) async fn load_tombstoned(db: &Db) -> BTreeMap<String, FileId> {
    load_files(db, TOMBSTONED_KEY).await
}

/// Record (`Some`) or forget (`None`) the files kept under a tombstone.
pub(crate) async fn record_tombstoned(
    db: &Db,
    changes: &[(String, Option<FileId>)],
) -> CmdResult<()> {
    change_files(db, TOMBSTONED_KEY, changes).await
}

// ── The automatic clean ───────────────────────────────────────────────────────

/// What a run of the automatic clean did.
#[derive(Debug, Clone, Serialize)]
pub struct AutoClean {
    /// Files deleted on this device. Those the vault still held leave it
    /// with the collect that follows (their tombstones).
    pub removed: Vec<OrphanAttachment>,
    /// Files to leave the vault while this device keeps them for the
    /// versions of the history that link them (`retire` of the collect).
    pub retired: Vec<OrphanAttachment>,
    /// Files removed from the text still counting their days.
    pub waiting: usize,
}

impl AutoClean {
    /// The (note id, name) of `retired`, as the collect takes them.
    pub(crate) fn retire_keys(&self) -> HashSet<(String, String)> {
        self.retired
            .iter()
            .map(|o| (o.note_id.clone(), o.name.clone()))
            .collect()
    }
}

/// The automatic clean, at most once a day (`now_ms` is the clock).
///
/// A file of a note is removed from the text when no text links it now
/// (`Refs`: the body and the draft of every note, the trash too, loose),
/// it is not newer than its note (an edit not saved yet may link it), the
/// user does not keep it (`note_attachment_keep`), and the ledger holds the
/// evidence that its own note once linked this very file (`Ledger`). Seven
/// days after the run that first found it so, it leaves the vault: deleted
/// here when the history read links it nowhere and every note was read,
/// else retired (kept here for
/// the history, its tombstone sent, never uploaded again unless a text
/// links it). A file this device keeps under a tombstone (`Tombstoned`, the
/// very file) that no text out of the trash links is deleted here once the
/// history read links it nowhere. A file under the name of one tombstoned
/// that is another file is left to the collect, which sends it. What was
/// not read (a folder, a note file, a draft, the history) removes nothing
/// of its note. `None` when the last run was less than a day ago, or when
/// this device ended no clean cycle lately (`pulled_lately`): the ledger
/// is then left as it was.
pub(crate) async fn auto_clean(
    db: &Db,
    app_data_dir: &Path,
    hashes: &veydan_sync_host::HashCache,
    now_ms: u64,
) -> CmdResult<Option<AutoClean>> {
    let ledger = Ledger::load(db).await;
    if ledger
        .last_run_ms
        .is_some_and(|last| last <= now_ms && now_ms - last < DAY_MS)
    {
        return Ok(None);
    }
    // The clean runs in the collect, before this cycle pulls: it judges by
    // the texts the last cycle brought. Too old a pull (a device closed for
    // days), or one that missed a device, and another device may have
    // linked the file again since; the run waits, with its ledger.
    if !pulled_lately(db, now_ms).await {
        return Ok(None);
    }
    let rows: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT id, file_path, deleted FROM notes")
            .fetch_all(db)
            .await
            .map_err(AppError::db)?;
    let states = crate::sync::state::load_attachment_states(db).await?;
    let refs = Refs::load(db, app_data_dir).await?;
    // A note not read may link a file of any note: nothing is deleted
    // here while one is, a file is retired at most (it stays here).
    let unread_any = refs.any_unread();
    let kept = load_kept(db).await;
    let tombstoned = load_tombstoned(db).await;
    let mut gone = Vec::new();
    let mut auto_gone = Vec::new();
    let mut next = Ledger {
        last_run_ms: Some(now_ms),
        ..Default::default()
    };
    let mut history = HistoryLinks::new(db);
    let mut removed = Vec::new();
    let mut retired = Vec::new();
    for (id, file_path, deleted) in &rows {
        // `.` or `..` would name `attachments/` itself or the documents folder.
        if !valid_id(id) {
            continue;
        }
        let note_file = resolve_note_abs_path(app_data_dir, file_path);
        let dir = attachments_dir_for(&note_file, id);
        let (Ok(entries), Ok((_, _, body)), Ok(note_mtime), Ok(draft)) = (
            std::fs::read_dir(&dir),
            read_note_file(&note_file),
            std::fs::metadata(&note_file).and_then(|m| m.modified()),
            read_draft(app_data_dir, id),
        ) else {
            next.carry(&ledger, id);
            continue;
        };
        let trashed = *deleted != 0;
        let mut emptied = false;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            let Some(file) = FileId::of_meta(&meta).filter(|_| meta.is_file()) else {
                continue;
            };
            if is_staging_name(&name) {
                continue;
            }
            let key = file_key(id, &name);
            if kept.get(&key) == Some(&file) {
                continue;
            }
            let orphan = || OrphanAttachment {
                note_id: id.clone(),
                name: name.clone(),
                size: meta.len(),
            };
            let own = body_references(&body, id, &name)
                || draft
                    .as_deref()
                    .is_some_and(|d| body_references(d, id, &name));
            let newer = meta.modified().map_or(true, |m| m > note_mtime);
            let state = states.get(&(id.clone(), name.clone()));
            if state.is_some_and(|s| s.deleted) {
                let very = state.is_some_and(|s| {
                    crate::sync::attachments::is_tombstoned_file(
                        s,
                        &path,
                        tombstoned.get(&key).copied(),
                        || hashes.file_hash(&path),
                    )
                });
                if !very {
                    // Another file under the name of one deleted: the
                    // collect sends it as any new file.
                    if own {
                        next.linked.insert(key, file);
                    }
                    continue;
                }
                // The collect sends it again when a text links it.
                if refs.linked(id, &name, false) || (!trashed && newer) {
                    continue;
                }
                if !unread_any && !history.keeps(id, &name).await && remove_attachment(&path, &key)
                {
                    gone.push((key, None));
                    removed.push(orphan());
                    emptied = true;
                }
                continue;
            }
            if own {
                next.linked.insert(key, file);
                continue;
            }
            if refs.linked(id, &name, true) || newer {
                // Linked by another text, or maybe by an edit not saved:
                // what the ledger knew of this file stays.
                if ledger.linked.get(&key) == Some(&file) {
                    next.linked.insert(key, file);
                }
                continue;
            }
            if !ledger.evidence(&key, file) {
                // No text of its own ever linked this file: of the note's
                // list (a shared file, a document picked on a phone).
                continue;
            }
            let since = ledger
                .first_seen
                .get(&key)
                .filter(|w| w.file == file && w.since_ms <= now_ms)
                .map_or(now_ms, |w| w.since_ms);
            if now_ms - since >= ORPHAN_GRACE_MS {
                if unread_any || history.keeps(id, &name).await {
                    // Counted until the collect has sent its tombstone.
                    retired.push(orphan());
                } else if remove_attachment(&path, &key) {
                    // Its tombstone tells the clean let it go (`auto`).
                    auto_gone.push((key, Some(file)));
                    removed.push(orphan());
                    emptied = true;
                    continue;
                }
            }
            next.first_seen.insert(
                key,
                Waiting {
                    since_ms: since,
                    file,
                },
            );
        }
        if emptied {
            remove_dir_if_empty(&dir);
        }
    }
    let waiting = next.first_seen.len() - retired.len();
    settings::set_json(db, LEDGER_KEY, &next).await?;
    record_tombstoned(db, &gone).await?;
    record_auto_gone(db, &auto_gone).await?;
    Ok(Some(AutoClean {
        removed,
        retired,
        waiting,
    }))
}

/// How old the last clean cycle may be for the clean to run, at the least.
const PULL_FRESH_MS: u64 = 60 * 60 * 1000;
/// What the window adds to the user's interval of sync: the cycle itself,
/// and a timer that fires late.
const PULL_INTERVAL_SLACK_MS: u64 = 10 * 60 * 1000;
/// The bounds of `sync_interval_sec`, as the config of sync clamps it.
const SYNC_INTERVAL_SEC: std::ops::RangeInclusive<u64> = 1..=86_400;
/// How far in the future a last cycle may lie (clocks of a device moved).
const PULL_SKEW_MS: u64 = 5 * 60 * 1000;

/// Whether this device ended a clean cycle lately: one that read every
/// device's log and applied all it read, held nothing back and warned of
/// nothing (`sync_last_clean_cycle`, written by the cycle on the condition
/// that lets the vault's garbage collection run; a new binding clears it).
/// Lately is within an hour, or within the user's interval of sync and ten
/// minutes when that is longer: a device that syncs once a day judges by a
/// pull a day old, which is the freshness its user chose; with the hour
/// alone its clean would never run. The interval is read as the cycle reads
/// it (missing or not a number: the default of a minute, so the hour).
async fn pulled_lately(db: &Db, now_ms: u64) -> bool {
    let Some(last) = settings::get(db, LAST_CLEAN_CYCLE_KEY)
        .await
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok())
    else {
        return false;
    };
    let Ok(last_ms) = u64::try_from(last.timestamp_millis()) else {
        return false;
    };
    let interval_sec = settings::get(db, "sync_interval_sec")
        .await
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(veydan_sync_host::config::DEFAULT_INTERVAL_SEC)
        .clamp(*SYNC_INTERVAL_SEC.start(), *SYNC_INTERVAL_SEC.end());
    let window = PULL_FRESH_MS.max(interval_sec * 1000 + PULL_INTERVAL_SLACK_MS);
    last_ms <= now_ms.saturating_add(PULL_SKEW_MS) && now_ms.saturating_sub(last_ms) <= window
}

/// Delete an attachment file; false when it was not there or stays.
fn remove_attachment(path: &Path, key: &str) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        // Tried again at the next run.
        Err(e) => {
            eprintln!("notes: attachment {key} not removed: {e}");
            false
        }
    }
}

fn remove_dir_if_empty(dir: &Path) {
    if std::fs::read_dir(dir)
        .map(|mut d| d.next().is_none())
        .unwrap_or(false)
    {
        let _ = std::fs::remove_dir(dir);
    }
}

/// What sync asks of the clean when it meets a file under a tombstone or
/// one with no state: the texts and the records of this device, read once
/// per step.
pub(crate) struct Known {
    pub refs: Arc<Refs>,
    pub ledger: Ledger,
    pub kept: BTreeMap<String, FileId>,
    pub tombstoned: BTreeMap<String, FileId>,
}

impl Known {
    pub(crate) async fn load(db: &Db, app_data_dir: &Path) -> CmdResult<Self> {
        Ok(Self {
            refs: Refs::load(db, app_data_dir).await?,
            ledger: Ledger::load(db).await,
            kept: load_kept(db).await,
            tombstoned: load_tombstoned(db).await,
        })
    }

    /// Whether a file this device holds with no sync state (a new binding
    /// forgot every state) was let go here before: no text links it now,
    /// it is not newer than its note, the user does not keep it, and this
    /// very file is one the ledger saw removed from its text, or one this
    /// device kept under a tombstone. Such a file is retired again, not
    /// uploaded.
    pub(crate) fn let_go_before(
        &self,
        (note_id, name): (&str, &str),
        note_file: &Path,
        path: &Path,
    ) -> bool {
        let key = file_key(note_id, name);
        let (Ok(meta), Ok(note_mtime)) = (
            std::fs::metadata(path),
            std::fs::metadata(note_file).and_then(|m| m.modified()),
        ) else {
            return false;
        };
        let Some(file) = FileId::of_meta(&meta) else {
            return false;
        };
        if self.refs.linked(note_id, name, true)
            || meta.modified().map_or(true, |m| m > note_mtime)
            || self.kept.get(&key) == Some(&file)
        {
            return false;
        }
        self.ledger.evidence(&key, file) || self.tombstoned.get(&key) == Some(&file)
    }
}

// ── The manual clean ──────────────────────────────────────────────────────────

/// The attachments of `rows` (id, file path) removed from the text of
/// their note: the rule of the automatic clean (`auto_clean`) at once,
/// without its seven days, and with the same evidence: no text links the
/// file now, it is not newer than its note, the user does not keep it, and
/// this very file is one the ledger saw removed from its text or one this
/// device keeps under a tombstone. A version of the history that links the
/// file does not keep it here: the user asked. A note whose file or draft
/// cannot be read is skipped. The manual clean of a computer.
#[cfg(any(desktop, test))]
pub(crate) async fn collect_orphans(
    db: &Db,
    app_data_dir: &Path,
    rows: &[(String, String)],
    delete: bool,
) -> CmdResult<Vec<OrphanAttachment>> {
    let refs = Refs::load(db, app_data_dir).await?;
    let ledger = Ledger::load(db).await;
    let kept = load_kept(db).await;
    let tombstoned = load_tombstoned(db).await;
    let mut found = Vec::new();
    let mut gone = Vec::new();
    for (id, file_path) in rows {
        if !valid_id(id) || refs.unread.contains(id) {
            continue;
        }
        let note_file = resolve_note_abs_path(app_data_dir, file_path);
        let dir = attachments_dir_for(&note_file, id);
        let (Ok(entries), Ok(_), Ok(note_mtime)) = (
            std::fs::read_dir(&dir),
            read_note_file(&note_file),
            std::fs::metadata(&note_file).and_then(|m| m.modified()),
        ) else {
            continue;
        };
        let mut emptied = false;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            let Some(file) = FileId::of_meta(&meta).filter(|_| meta.is_file()) else {
                continue;
            };
            let key = file_key(id, &name);
            if is_staging_name(&name)
                || kept.get(&key) == Some(&file)
                || refs.linked(id, &name, true)
                || meta.modified().map_or(true, |m| m > note_mtime)
                || !(ledger.evidence(&key, file) || tombstoned.get(&key) == Some(&file))
            {
                continue;
            }
            if delete {
                // Listed only when deleted.
                if remove_attachment(&path, &key) {
                    emptied = true;
                    if tombstoned.contains_key(&key) {
                        gone.push((key, None));
                    }
                } else {
                    continue;
                }
            }
            found.push(OrphanAttachment {
                note_id: id.clone(),
                name,
                size: meta.len(),
            });
        }
        if emptied {
            remove_dir_if_empty(&dir);
        }
    }
    record_tombstoned(db, &gone).await?;
    Ok(found)
}

#[cfg(test)]
pub(crate) mod tests;
