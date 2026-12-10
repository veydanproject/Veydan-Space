// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The old vault of a re-creation, for every device of the account
//! (internal/cloud-recovery.md 14.3, «Кто удаляет старое»; QA 2026-12-10
//! iOS, RE-2). The device that made the vault anew writes into it, before
//! the root names it, what a device needs to delete the old vault: where
//! it lies, its key, its day, the book of the carry (`old.bin`,
//! [`veydan_sync::old`]). Whatever happens to that device later — another
//! account signs in on it, its key is removed, the app is deleted, the
//! phone is lost — any device bound to the vault made anew takes the
//! course over on the day of the deletion: the same last tail, the same
//! check and the same escrow gate, then the deletion. Of the devices that
//! come to it at once one deletes (`old-claim.bin`); one cut off is taken
//! over once its claim is not renewed. The deletion done, the record says
//! when, and every device of the account says that the old copy is gone.

use super::*;
use veydan_sync::old::{Old, OLD_VERSION};

/// How long a claim of the deletion stands without being renewed: a pass
/// of the check and the deletion on a phone takes minutes; a device that
/// went silent for this long was cut off.
pub(super) const CLAIM_LEASE: u64 = 6 * 3600;

/// What this device knows of the old vault of the vault it is bound to:
/// [`Known`], for the status of a device that runs no course.
const KNOWN_KEY: &str = "cloud_vault_old";

/// The vault made anew whose course this device took over from its
/// `old.bin`: the vault it wraps is the vault of the binding, which the
/// look of the vault wraps, never the course (`rewrap_after_reset`).
pub(super) const TAKEN_KEY: &str = "cloud_vault_move_taken";

/// What [`KNOWN_KEY`] keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Known {
    /// The vault made anew.
    pub vault: String,
    /// The vault it was made from.
    pub old: String,
    pub delete_at: u64,
    /// When it was deleted; 0 while it waits.
    pub deleted_at: u64,
}

async fn note(db: &Pool<Sqlite>, vault: &str, old: &Old) {
    let known = Known { vault: vault.into(), old: old.vault_id.clone(), delete_at: old.delete_at, deleted_at: old.deleted_at };
    if settings::get_json::<Known>(db, KNOWN_KEY).await.as_ref() != Some(&known) {
        let _ = settings::set_json(db, KNOWN_KEY, &known).await;
    }
}

/// What the status says of the old vault of the vault this device is
/// bound to: waiting for its day, or deleted — told for [`KEEP_OLD`]
/// after the deletion. None for another vault.
pub(super) async fn known(db: &Pool<Sqlite>) -> Option<Known> {
    let known = settings::get_json::<Known>(db, KNOWN_KEY).await?;
    let bound = config::load_binding(db).await?;
    let fresh = known.deleted_at == 0 || vault::now() < known.deleted_at.saturating_add(KEEP_OLD.as_secs());
    (bound.vault_id == known.vault && fresh).then_some(known)
}

/// The course of this device was taken over from `old.bin`.
pub(super) async fn taken(db: &Pool<Sqlite>, c: &Course) -> bool {
    settings::get(db, TAKEN_KEY).await.as_deref() == Some(c.to_id.as_str())
}

/// The record the creator writes into `N` (`to`).
pub(super) fn record(c: &Course, key: &Vmk, at: u64, delete_at: u64, book: &Book) -> Old {
    Old {
        v: OLD_VERSION,
        vault_id: c.from_id.clone(),
        root: c.from_root.clone(),
        key: Some(key.to_base64()),
        at,
        delete_at,
        book: Some(book.clone()),
        deleting_at: 0,
        deleted_at: 0,
    }
}

/// What the record in `N` says of the old vault of this course.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    /// Another device of the account deleted it: the course was forgotten
    /// here, nothing of the storage touched.
    Gone,
    /// A device began to delete it after its check: what is left goes,
    /// with no check again of a vault cut short.
    Begun,
    /// It waits for its day.
    Waits,
}

/// Reads the record in `N` (`to`) for a pass of this course. After the
/// switch a record that is not there is written: by a pass of a build
/// that wrote none before the switch. The day it says is the day the
/// creator set right before the pointer, a moment before the day of its
/// own course.
pub(super) async fn look(g: &Ground<'_>, to: &Engine, c: &Course) -> Result<Look, Stop> {
    let db = g.db();
    let old = match to.read_old().await.map_err(of_storage)? {
        // `N` made from another vault, or of a later build: not this one's.
        Some(old) if old.vault_id != c.from_id || old.is_newer() => return Ok(Look::Waits),
        Some(old) if old.deleted() => {
            note(db, &c.to_id, &old).await;
            forget(g).await?;
            return Ok(Look::Gone);
        }
        Some(old) => old,
        None if c.stage == stage::SWITCHED => {
            let key = key_in_box(g.boxed, KEY_FROM).await?;
            let book = load_book(db).await?;
            let old = record(c, &key, c.switched_at, c.delete_at, &book);
            // A storage at its quota refuses it: the next pass writes it,
            // and nothing of this course waits for it.
            match to.write_old(&old).await {
                Ok(()) => {}
                Err(e) if full(&e) => return Ok(Look::Waits),
                Err(e) => return Err(of_storage(e)),
            }
            old
        }
        None => return Ok(Look::Waits),
    };
    note(db, &c.to_id, &old).await;
    Ok(match old.deleting_at > 0 {
        true => Look::Begun,
        false => Look::Waits,
    })
}

/// The check passed and this device begins to delete the old vault: the
/// record says so before anything goes, so that a device that takes the
/// deletion over after a cut goes on deleting.
pub(super) async fn begin(to: &Engine, c: &Course) -> Result<(), Stop> {
    let Some(old) = to.read_old().await.map_err(of_storage)? else {
        return Ok(());
    };
    if old.vault_id != c.from_id || old.is_newer() || old.deleted() || old.deleting_at > 0 {
        return Ok(());
    }
    match to.write_old(&Old { deleting_at: vault::now(), ..old }).await {
        Err(e) if !full(&e) => Err(of_storage(e)),
        // At the quota the deletion that frees the room goes on all the
        // same; a device that takes it over then checks again.
        _ => Ok(()),
    }
}

/// The storage refused a write at the quota of the account: the deletion
/// of the old vault, which frees the room, never waits for the record or
/// the claim (a second device that deletes too deletes nothing twice).
fn full(e: &SyncError) -> bool {
    matches!(e, SyncError::Quota { .. })
}

/// Takes the deletion of the old vault for this device, or renews the
/// claim it holds. `false`: another device deletes it now, and this one
/// stands aside until that one is done or cut off.
pub(super) async fn claim(g: &Ground<'_>, to: &Engine) -> Result<bool, Stop> {
    let device = config::device_id(g.db()).await?;
    match to.claim_old(&device, vault::now(), CLAIM_LEASE).await {
        Ok(ours) => Ok(ours),
        Err(e) if full(&e) => Ok(true),
        Err(e) => Err(of_storage(e)),
    }
}

/// The old vault is deleted: the record says when and holds no key any
/// more, and the claim goes.
pub(super) async fn tombstone(g: &Ground<'_>, to: &Engine, c: &Course) -> Result<(), Stop> {
    let now = vault::now();
    let old = match to.read_old().await.map_err(of_storage)? {
        Some(old) if old.vault_id == c.from_id => old.tombstone(now),
        _ => Old {
            v: OLD_VERSION,
            vault_id: c.from_id.clone(),
            root: c.from_root.clone(),
            key: None,
            at: c.switched_at,
            delete_at: c.delete_at,
            book: None,
            deleting_at: now,
            deleted_at: now,
        },
    };
    match to.write_old(&old).await {
        Ok(()) => {}
        // Still at the quota after the deletion: the devices of the account
        // find the old vault gone and say so at their own deletion.
        Err(e) if full(&e) => eprintln!("cloud: the deletion of the old vault is not told in the vault: {e}"),
        Err(e) => return Err(of_storage(e)),
    }
    note(g.db(), &c.to_id, &old).await;
    let device = config::device_id(g.db()).await?;
    if let Err(e) = to.drop_claim(&device).await {
        eprintln!("cloud: the claim of the deletion of the old vault stays until its lease ends: {e}");
    }
    Ok(())
}

/// A device with no course of its own, bound to a vault made anew, reads
/// what that vault says of the vault it was made from (for the status) and,
/// on the day of the deletion, takes the course over when no other device
/// deletes it now. `true`: a course was taken over and the passes go on
/// with it.
pub(crate) async fn take_over(g: &Ground<'_>) -> CmdResult<bool> {
    take_over_at(g, vault::now()).await
}

/// [`take_over`] as on the day `now` (a test comes to the day of the deletion so); the lease of a claim is counted by the clock of now.
pub(crate) async fn take_over_at(g: &Ground<'_>, now: u64) -> CmdResult<bool> {
    let _lane = LANE.lock().await;
    take(g, now).await.map_err(stop_error)
}

async fn take(g: &Ground<'_>, now: u64) -> Result<bool, Stop> {
    let db = g.db();
    if load(db).await?.is_some() || !config::on_cloud(db).await {
        return Ok(false);
    }
    let Some(binding) = config::load_binding(db).await else {
        return Ok(false);
    };
    // A vault at the root was never made anew by a course: none to read.
    let root = config::load_root(db).await;
    if root.is_empty() {
        return Ok(false);
    }
    let Some(npub) = signs_now(g).await? else {
        return Ok(false);
    };
    let raw = g.raw(&npub)?;
    let vmk = Vmk::from_base64(&binding.vmk_b64).map_err(|e| Stop::Error(AppError::other(e)))?;
    let device = config::device_id(db).await?;
    let to = Engine::with_key(rooted(&raw, &root)?, &vmk, &binding.vault_id, &device);
    let Some(old) = to.read_old().await.map_err(of_storage)? else {
        return Ok(false);
    };
    if old.is_newer() || old.vault_id == binding.vault_id {
        return Ok(false);
    }
    note(db, &binding.vault_id, &old).await;
    // A course of this device that ended `left` (it signed in with
    // another key, and came back) says no longer that the old vault stays:
    // the devices of the account delete it.
    if settings::get(db, ENDED_KEY).await.as_deref() == Some(ended::LEFT) {
        let _ = settings::delete(db, ENDED_KEY).await;
    }
    let Some(key) = old.key.as_deref().filter(|_| !old.deleted() && now >= old.delete_at) else {
        return Ok(false);
    };
    if let Some(claim) = to.read_claim().await.map_err(of_storage)? {
        if claim.device != device && vault::now() < claim.at.saturating_add(CLAIM_LEASE) {
            return Ok(false);
        }
    }
    let from = Vmk::from_base64(key).map_err(|e| Stop::Error(AppError::other(e)))?;
    let (_, manifest) = to.manifest().await.map_err(of_storage)?;
    let manifest = String::from_utf8(manifest).map_err(|e| Stop::Error(AppError::other(e)))?;
    let generation = vault::keys_of(g.sources).await.ok().and_then(|k| k.current.map(|k| k.generation)).unwrap_or(0);
    let moves = config::load_past(db).await.moves.get(&binding.vault_id).copied().unwrap_or(0);
    // A deletion begun by a device cut off goes on where it stood.
    let stage = match old.deleting_at > 0 {
        true => stage::DELETING,
        false => stage::SWITCHED,
    };
    let c = Course {
        stage: stage.into(),
        from_id: old.vault_id.clone(),
        from_root: old.root.clone(),
        catalogue: root,
        to_id: binding.vault_id.clone(),
        manifest,
        generation,
        ancestors: Vec::new(),
        moves: moves.saturating_sub(1),
        started_at: old.at,
        switched_at: old.at,
        delete_at: old.delete_at,
        tail_at: 0,
        done: 0,
        total: 0,
        paused: String::new(),
        npub,
    };
    // The keys and the book first: the row is the course.
    g.boxed.put(KEY_FROM, &Zeroizing::new(from.0)[..]).await.map_err(of_box)?;
    g.boxed.put(KEY_TO, &Zeroizing::new(vmk.0)[..]).await.map_err(of_box)?;
    seed(db, old.book.as_ref()).await?;
    settings::set(db, TAKEN_KEY, &c.to_id).await?;
    save(db, &c).await?;
    Ok(true)
}

/// The book of the carry as the creator left it at the switch: the tail
/// of this device carries what came since, and finds anything newer by
/// its name, which the keys of `N` make the same on every device.
async fn seed(db: &Pool<Sqlite>, book: Option<&Book>) -> CmdResult<()> {
    let mut tx = db.begin().await.map_err(AppError::db)?;
    for table in ["cloud_vault_move_names", "cloud_vault_move_logs"] {
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table}")))
            .execute(&mut *tx)
            .await
            .map_err(AppError::db)?;
    }
    if let Some(book) = book {
        for (old, name) in &book.names {
            sqlx::query("INSERT OR REPLACE INTO cloud_vault_move_names (old, kind, new) VALUES (?, ?, ?)")
                .bind(old)
                .bind(&name.kind)
                .bind(&name.new)
                .execute(&mut *tx)
                .await
                .map_err(AppError::db)?;
        }
        let devices = book.carried.keys().chain(book.left.iter()).collect::<std::collections::BTreeSet<_>>();
        for device in devices {
            sqlx::query("INSERT OR REPLACE INTO cloud_vault_move_logs (device, carried, left) VALUES (?, ?, ?)")
                .bind(device)
                .bind(i(book.carried.get(device).copied().unwrap_or(0)))
                .bind(i64::from(book.left.contains(device)))
                .execute(&mut *tx)
                .await
                .map_err(AppError::db)?;
        }
    }
    tx.commit().await.map_err(AppError::db)?;
    Ok(())
}

/// The status of a device that runs no course, of the vault it is bound
/// to (14.6): the old vault waits for its day, deleted by the devices of
/// the account; or it was deleted (`stage = deleted`, `delete_at` when).
pub(super) fn status(known: &Known, elsewhere: bool) -> MoveStatus {
    let deleted = known.deleted_at > 0;
    MoveStatus {
        stage: match deleted {
            true => DELETED.into(),
            false => stage::SWITCHED.into(),
        },
        step: None,
        done: 0,
        total: 0,
        paused: None,
        elsewhere,
        delete_at: Some(match deleted {
            true => known.deleted_at,
            false => known.delete_at,
        }),
        way_out: None,
        ended: None,
        why: None,
    }
}

/// `move.stage` of an old vault deleted, on every device of the account.
pub const DELETED: &str = "deleted";
