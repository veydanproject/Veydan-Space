// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Sync positions of the files of notes and of their attachments, and the
//! conflicts notes add to the status of sync. The tables are notes'.

use sqlx::{Pool, Sqlite};
use std::collections::HashMap;
use veydan_core::{AppError, BoxFuture, CmdResult, Core};
use veydan_sync::{Hlc, LargeFileRef};
use veydan_sync_host::{ConflictInfo, Moved};

/// Where the local note file stands relative to the vault.
#[derive(Debug, Clone, Default)]
pub struct NoteSyncState {
    pub note_id: String,
    /// Blob of the version this device last pushed or applied.
    pub head_blob: String,
    pub head_parents: Vec<String>,
    pub head_hlc: Option<Hlc>,
    /// SHA-256 of the local file when `head_blob` was pushed/applied.
    pub synced_hash: String,
    pub deleted: bool,
    /// A remote version overlaps local edits; the note is not pushed until resolved.
    pub conflict: bool,
    pub conflict_ancestor_id: String,
    pub conflict_local_id: String,
    pub conflict_remote_id: String,
    /// Remote blob to record as second parent once the conflict is resolved.
    pub conflict_remote_blob: String,
}

type NoteStateRow = (
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
    String,
    String,
    String,
    String,
);

const SELECT_NOTE_STATE: &str = "SELECT note_id, head_blob, head_parents, head_hlc, synced_hash, deleted, conflict,
    conflict_ancestor_id, conflict_local_id, conflict_remote_id, conflict_remote_blob FROM sync_note_state";

fn row_to_state(r: NoteStateRow) -> NoteSyncState {
    NoteSyncState {
        note_id: r.0,
        head_blob: r.1,
        head_parents: serde_json::from_str(&r.2).unwrap_or_default(),
        head_hlc: Hlc::decode(&r.3),
        synced_hash: r.4,
        deleted: r.5 != 0,
        conflict: r.6 != 0,
        conflict_ancestor_id: r.7,
        conflict_local_id: r.8,
        conflict_remote_id: r.9,
        conflict_remote_blob: r.10,
    }
}

pub async fn load_note_states(db: &Pool<Sqlite>) -> CmdResult<HashMap<String, NoteSyncState>> {
    let rows: Vec<NoteStateRow> = sqlx::query_as(SELECT_NOTE_STATE)
        .fetch_all(db)
        .await
        .map_err(AppError::db)?;
    Ok(rows
        .into_iter()
        .map(row_to_state)
        .map(|s| (s.note_id.clone(), s))
        .collect())
}

pub async fn load_note_state(db: &Pool<Sqlite>, note_id: &str) -> CmdResult<Option<NoteSyncState>> {
    let row: Option<NoteStateRow> = sqlx::query_as(
        "SELECT note_id, head_blob, head_parents, head_hlc, synced_hash, deleted, conflict,
         conflict_ancestor_id, conflict_local_id, conflict_remote_id, conflict_remote_blob
         FROM sync_note_state WHERE note_id = ?",
    )
    .bind(note_id)
    .fetch_optional(db)
    .await
    .map_err(AppError::db)?;
    Ok(row.map(row_to_state))
}

pub async fn save_note_state(db: &Pool<Sqlite>, s: &NoteSyncState) -> CmdResult<()> {
    sqlx::query(
        "INSERT INTO sync_note_state (note_id, head_blob, head_parents, head_hlc, synced_hash, deleted, conflict,
           conflict_ancestor_id, conflict_local_id, conflict_remote_id, conflict_remote_blob)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(note_id) DO UPDATE SET
           head_blob = excluded.head_blob, head_parents = excluded.head_parents, head_hlc = excluded.head_hlc,
           synced_hash = excluded.synced_hash, deleted = excluded.deleted, conflict = excluded.conflict,
           conflict_ancestor_id = excluded.conflict_ancestor_id, conflict_local_id = excluded.conflict_local_id,
           conflict_remote_id = excluded.conflict_remote_id, conflict_remote_blob = excluded.conflict_remote_blob",
    )
    .bind(&s.note_id)
    .bind(&s.head_blob)
    .bind(serde_json::to_string(&s.head_parents).unwrap_or_else(|_| "[]".into()))
    .bind(s.head_hlc.as_ref().map(Hlc::encode).unwrap_or_default())
    .bind(&s.synced_hash)
    .bind(s.deleted as i64)
    .bind(s.conflict as i64)
    .bind(&s.conflict_ancestor_id)
    .bind(&s.conflict_local_id)
    .bind(&s.conflict_remote_id)
    .bind(&s.conflict_remote_blob)
    .execute(db)
    .await
    .map_err(AppError::db)?;
    Ok(())
}

// ── Attachments ──────────────────────────────────────────────────────────────

/// Where a local attachment file stands relative to the vault (LWW, no merge).
#[derive(Debug, Clone, Default)]
pub struct AttachmentSyncState {
    pub note_id: String,
    pub name: String,
    pub head_blob: String,
    pub head_hlc: Option<Hlc>,
    pub synced_hash: String,
    pub deleted: bool,
    /// Chunked file accepted from the vault but kept remote until the user asks for it.
    pub deferred: Option<LargeFileRef>,
}

type AttachmentStateRow = (String, String, String, String, String, i64, String);

fn row_to_attachment_state(r: AttachmentStateRow) -> AttachmentSyncState {
    AttachmentSyncState {
        note_id: r.0,
        name: r.1,
        head_blob: r.2,
        head_hlc: Hlc::decode(&r.3),
        synced_hash: r.4,
        deleted: r.5 != 0,
        deferred: serde_json::from_str(&r.6).ok(),
    }
}

pub async fn load_attachment_states(
    db: &Pool<Sqlite>,
) -> CmdResult<HashMap<(String, String), AttachmentSyncState>> {
    let rows: Vec<AttachmentStateRow> =
        sqlx::query_as("SELECT note_id, name, head_blob, head_hlc, synced_hash, deleted, deferred_ref FROM sync_attachment_state")
            .fetch_all(db)
            .await
            .map_err(AppError::db)?;
    Ok(rows
        .into_iter()
        .map(row_to_attachment_state)
        .map(|s| ((s.note_id.clone(), s.name.clone()), s))
        .collect())
}

pub async fn load_attachment_state(
    db: &Pool<Sqlite>,
    note_id: &str,
    name: &str,
) -> CmdResult<Option<AttachmentSyncState>> {
    let row: Option<AttachmentStateRow> = sqlx::query_as(
        "SELECT note_id, name, head_blob, head_hlc, synced_hash, deleted, deferred_ref FROM sync_attachment_state
         WHERE note_id = ? AND name = ?",
    )
    .bind(note_id)
    .bind(name)
    .fetch_optional(db)
    .await
    .map_err(AppError::db)?;
    Ok(row.map(row_to_attachment_state))
}

/// Deferred (not yet downloaded) attachments of one note.
pub async fn load_deferred_attachments(
    db: &Pool<Sqlite>,
    note_id: &str,
) -> CmdResult<Vec<AttachmentSyncState>> {
    let rows: Vec<AttachmentStateRow> = sqlx::query_as(
        "SELECT note_id, name, head_blob, head_hlc, synced_hash, deleted, deferred_ref FROM sync_attachment_state
         WHERE note_id = ? AND deleted = 0 AND deferred_ref != ''",
    )
    .bind(note_id)
    .fetch_all(db)
    .await
    .map_err(AppError::db)?;
    Ok(rows.into_iter().map(row_to_attachment_state).collect())
}

pub async fn save_attachment_state(db: &Pool<Sqlite>, s: &AttachmentSyncState) -> CmdResult<()> {
    let deferred = s
        .deferred
        .as_ref()
        .map(|r| serde_json::to_string(r).unwrap_or_default())
        .unwrap_or_default();
    sqlx::query(
        "INSERT INTO sync_attachment_state (note_id, name, head_blob, head_hlc, synced_hash, deleted, deferred_ref)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(note_id, name) DO UPDATE SET
           head_blob = excluded.head_blob, head_hlc = excluded.head_hlc,
           synced_hash = excluded.synced_hash, deleted = excluded.deleted,
           deferred_ref = excluded.deferred_ref",
    )
    .bind(&s.note_id)
    .bind(&s.name)
    .bind(&s.head_blob)
    .bind(s.head_hlc.as_ref().map(Hlc::encode).unwrap_or_default())
    .bind(&s.synced_hash)
    .bind(s.deleted as i64)
    .bind(deferred)
    .execute(db)
    .await
    .map_err(AppError::db)?;
    Ok(())
}

// ── The move to the successor of the vault ─────────────────────────────────
//
// The vault was made anew under another master key and the device moved to
// it (`veydan_sync_host::join::move_to_successor`, internal/cloud-recovery.md
// 14.3). The names of blobs and of the manifests of large files are keyed by
// the vault: each one a state remembers is put as the successor names it
// (`Moved::name`); a name the table does not have is of an object that was
// not carried (a collection had taken it) and stays as it is, a name of
// nothing there, as the carry leaves such a name in an op. The hashes of the
// local files do not depend on the vault and stay. What this device knows to
// be newer than the successor holds is published again, an edit and a
// deletion alike, the way `forget_pushed_after` asks for it.

/// The name in the successor, or the name as it was.
fn renamed(moved: &Moved<'_>, old: &str) -> String {
    match old.is_empty() {
        true => String::new(),
        false => moved.name(old).unwrap_or(old).to_string(),
    }
}

/// The states of the notes after the move: the head, its parents and the
/// remote side of a conflict named as the successor names them; a note
/// whose head is newer than what the successor has of it is pushed again.
pub(crate) async fn move_note_states(
    tx: &mut sqlx::SqliteConnection,
    moved: &Moved<'_>,
    entity: &str,
) -> CmdResult<()> {
    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT note_id, head_blob, head_parents, head_hlc, conflict_remote_blob FROM sync_note_state",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::db)?;
    for (id, head, parents, hlc, remote) in rows {
        let parents: Vec<String> = serde_json::from_str(&parents).unwrap_or_default();
        let parents: Vec<String> = parents.iter().map(|p| renamed(moved, p)).collect();
        let again = Hlc::decode(&hlc).is_some_and(|hlc| moved.behind(entity, &id, &hlc));
        let mut statement = String::from(
            "UPDATE sync_note_state SET head_blob = ?, head_parents = ?, conflict_remote_blob = ?",
        );
        if again {
            statement.push_str(", synced_hash = '', deleted = 0");
        }
        statement.push_str(" WHERE note_id = ?");
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .bind(renamed(moved, &head))
            .bind(serde_json::to_string(&parents).map_err(AppError::other)?)
            .bind(renamed(moved, &remote))
            .bind(&id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::db)?;
    }
    Ok(())
}

/// The states of the attachments after the move: the blob of a head of the
/// first form, the manifest of a head of the second (`lf:<id>`) and the
/// file kept remote (`deferred_ref`) named as the successor names them; an
/// attachment whose head is newer than what the successor has of it, under
/// either form, is pushed again.
pub(crate) async fn move_attachment_states(
    tx: &mut sqlx::SqliteConnection,
    moved: &Moved<'_>,
    entities: [&str; 2],
    lf_head: &str,
) -> CmdResult<()> {
    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT note_id, name, head_blob, head_hlc, deferred_ref FROM sync_attachment_state",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::db)?;
    for (note_id, name, head, hlc, deferred) in rows {
        let head = match head.strip_prefix(lf_head) {
            Some(manifest) => format!("{lf_head}{}", renamed(moved, manifest)),
            None => renamed(moved, &head),
        };
        let deferred = match serde_json::from_str::<LargeFileRef>(&deferred) {
            Ok(lf) => serde_json::to_string(&LargeFileRef {
                manifest_id: renamed(moved, &lf.manifest_id),
                file_id: renamed(moved, &lf.file_id),
                ..lf
            })
            .map_err(AppError::other)?,
            Err(_) => deferred,
        };
        let id = format!("{note_id}/{name}");
        let again = Hlc::decode(&hlc).is_some_and(|hlc| {
            entities
                .iter()
                .all(|entity| moved.behind(entity, &id, &hlc))
        });
        let mut statement =
            String::from("UPDATE sync_attachment_state SET head_blob = ?, deferred_ref = ?");
        if again {
            statement.push_str(", synced_hash = '', deleted = 0");
        }
        statement.push_str(" WHERE note_id = ? AND name = ?");
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .bind(&head)
            .bind(&deferred)
            .bind(&note_id)
            .bind(&name)
            .execute(&mut *tx)
            .await
            .map_err(AppError::db)?;
    }
    Ok(())
}

/// Notes with an unresolved sync conflict, for `sync_status`: (id, title).
pub(crate) fn conflicts(core: &Core) -> BoxFuture<'_, CmdResult<Vec<ConflictInfo>>> {
    Box::pin(async move {
        let rows = sqlx::query_as::<_, (String, String)>(
            "SELECT s.note_id, COALESCE(n.title, s.note_id) FROM sync_note_state s
             LEFT JOIN notes n ON n.id = s.note_id
             WHERE s.conflict = 1 AND s.deleted = 0",
        )
        .fetch_all(&core.db)
        .await
        .map_err(AppError::db)?;
        Ok(conflict_infos(rows))
    })
}

fn conflict_infos(rows: Vec<(String, String)>) -> Vec<ConflictInfo> {
    rows.into_iter()
        .map(|(note_id, title)| ConflictInfo { note_id, title })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use veydan_core::{db, Schema};
    use veydan_sync::Names;

    const LOCK: Schema = Schema {
        module: "lock",
        steps: veydan_lock::SCHEMA_STEPS,
    };

    fn hlc(wall_ms: u64) -> Hlc {
        Hlc {
            wall_ms,
            counter: 0,
            device_id: "dev-a".into(),
        }
    }

    fn name(c: char) -> String {
        c.to_string().repeat(64)
    }

    /// A device that moves to the successor of its vault keeps the states
    /// of its notes and attachments under the names the successor has
    /// (internal/cloud-recovery.md 14.3): nothing is taken again, and only
    /// what is newer than the successor holds is pushed again. A name the
    /// table does not have stays as it was.
    #[tokio::test]
    async fn the_states_of_the_notes_follow_the_device_to_the_successor() {
        let dir = tempfile::tempdir().unwrap();
        let schemas = [
            veydan_core::SCHEMA,
            LOCK,
            veydan_sync_host::SCHEMA,
            crate::SCHEMA,
        ];
        let pool = db::open(&dir.path().join(db::DB_FILE), &schemas)
            .await
            .unwrap();
        let (a, b, c, gone) = (name('a'), name('b'), name('c'), name('9'));
        let synced = |id: &str, head: &str, parents: Vec<String>, at: u64| NoteSyncState {
            note_id: id.into(),
            head_blob: head.into(),
            head_parents: parents,
            head_hlc: Some(hlc(at)),
            synced_hash: format!("hash of {id}"),
            ..NoteSyncState::default()
        };
        // n1 is in the successor as it is here; n2 was edited after the
        // carry read the log; n3 was deleted then; n4 waits on a conflict.
        save_note_state(&pool, &synced("n1", &a, vec![gone.clone()], 10))
            .await
            .unwrap();
        save_note_state(&pool, &synced("n2", &b, vec![a.clone()], 20))
            .await
            .unwrap();
        save_note_state(
            &pool,
            &NoteSyncState {
                deleted: true,
                ..synced("n3", "", vec![c.clone()], 30)
            },
        )
        .await
        .unwrap();
        save_note_state(
            &pool,
            &NoteSyncState {
                conflict: true,
                conflict_remote_blob: c.clone(),
                ..synced("n4", &a, vec![], 5)
            },
        )
        .await
        .unwrap();
        let lf = LargeFileRef {
            version: 2,
            manifest_id: name('d'),
            size: 7,
            file_id: name('e'),
        };
        let attachment =
            |note: &str, file: &str, head: &str, at: u64, deferred: Option<LargeFileRef>| {
                AttachmentSyncState {
                    note_id: note.into(),
                    name: file.into(),
                    head_blob: head.into(),
                    head_hlc: Some(hlc(at)),
                    synced_hash: format!("hash of {file}"),
                    deleted: false,
                    deferred,
                }
            };
        save_attachment_state(&pool, &attachment("n1", "one.png", &b, 10, None))
            .await
            .unwrap();
        save_attachment_state(
            &pool,
            &attachment(
                "n1",
                "big.mp4",
                &format!("lf:{}", name('d')),
                10,
                Some(lf.clone()),
            ),
        )
        .await
        .unwrap();
        save_attachment_state(&pool, &attachment("n2", "new.pdf", &c, 40, None))
            .await
            .unwrap();

        // The new names are of the successor: 64 hex of other digits.
        let renamed: BTreeMap<String, String> = ['a', 'b', 'c', 'd', 'e']
            .iter()
            .enumerate()
            .map(|(i, c)| (name(*c), format!("{:064x}", i + 1)))
            .collect();
        let names = Names {
            v: 1,
            names: renamed.clone(),
        };
        let to = |old: &str| renamed[old].clone();
        let mut latest = std::collections::HashMap::new();
        for (entity, id, at) in [("note", "n1", 10), ("note", "n2", 15), ("note", "n4", 5)] {
            latest.insert((entity.to_string(), id.to_string()), hlc(at));
        }
        latest.insert(
            ("note_attachment".to_string(), "n1/one.png".to_string()),
            hlc(10),
        );
        latest.insert(
            ("note_attachment_v2".to_string(), "n1/big.mp4".to_string()),
            hlc(10),
        );
        let moved = Moved {
            from: "old",
            to: "new",
            names: &names,
            latest: &latest,
        };
        let mut tx = pool.begin().await.unwrap();
        move_note_states(&mut tx, &moved, "note").await.unwrap();
        move_attachment_states(
            &mut tx,
            &moved,
            ["note_attachment", "note_attachment_v2"],
            "lf:",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let notes = load_note_states(&pool).await.unwrap();
        let n1 = &notes["n1"];
        assert_eq!(
            (
                n1.head_blob.clone(),
                n1.head_parents.clone(),
                n1.synced_hash.as_str()
            ),
            (to(&a), vec![gone], "hash of n1")
        );
        let n2 = &notes["n2"];
        assert_eq!(
            (
                n2.head_blob.clone(),
                n2.head_parents.clone(),
                n2.synced_hash.as_str()
            ),
            (to(&b), vec![to(&a)], ""),
            "pushed again"
        );
        let n3 = &notes["n3"];
        assert_eq!(
            (n3.deleted, n3.synced_hash.as_str(), n3.head_parents.clone()),
            (false, "", vec![to(&c)]),
            "its tombstone again"
        );
        let n4 = &notes["n4"];
        assert!(n4.conflict && n4.synced_hash == "hash of n4");
        assert_eq!(
            (n4.head_blob.clone(), n4.conflict_remote_blob.clone()),
            (to(&a), to(&c))
        );

        let files = load_attachment_states(&pool).await.unwrap();
        let one = &files[&("n1".to_string(), "one.png".to_string())];
        assert_eq!(
            (one.head_blob.clone(), one.synced_hash.as_str()),
            (to(&b), "hash of one.png")
        );
        let big = &files[&("n1".to_string(), "big.mp4".to_string())];
        assert_eq!(big.head_blob, format!("lf:{}", to(&lf.manifest_id)));
        let deferred = big.deferred.clone().unwrap();
        assert_eq!(
            (
                deferred.manifest_id,
                deferred.file_id,
                big.synced_hash.as_str()
            ),
            (to(&lf.manifest_id), to(&lf.file_id), "hash of big.mp4")
        );
        let new = &files[&("n2".to_string(), "new.pdf".to_string())];
        assert_eq!(
            (new.head_blob.clone(), new.synced_hash.as_str()),
            (to(&c), ""),
            "pushed again"
        );
    }
}
