// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The sync vault of Veydan Cloud made anew (internal/cloud-recovery.md
//! 14.3, the steps 0–9 of «Шаги»; task 5а of internal/pq-plan.md): a new
//! vault `N` with a new master key under the passphrase v2, in the
//! catalogue `v2-<P>/` of the root of the account, the vault `O` of this
//! device carried into it record for record ([`veydan_sync::carry`]), the
//! root switched to it by one write, `O` kept seven days and then deleted.
//!
//! **The old vault is whole until the last step.** Nothing of `O` is
//! written or removed before step 9; until the switch `O` is the truth and
//! the catalogue a copy nobody reads; after it `N`, read whole and checked,
//! is the truth and `O` lies beside it untouched.
//!
//! The course is kept in the data file (the table `cloud_vault_move`, one
//! row, and the book of the carry in `cloud_vault_move_names` and
//! `cloud_vault_move_logs`); the master keys of `O` and of `N` in the box
//! `cloud` of the lock, which the course needs open. Every step may be cut
//! off anywhere: [`advance`] goes on from what the row says, and every
//! write of a step is one that finds its object when it is made again.
//!
//! | № | What it does | Dies right after it |
//! |---|---|---|
//! | 0 | [`start`]: the checks; nothing is written | nothing was done |
//! | 1 | the ids, the manifest and the key of `N`: the row and the box | the row is there, the server has nothing: [`advance`] goes on, [`cancel`] forgets |
//! | 2 | the manifest and the origin of `N` in the catalogue | a catalogue nobody points to: goes on or is removed |
//! | 3 | rounds of the carry | goes on from the book: a write that finds its object is the same write |
//! | 4 | `N` read from scratch and compared with `O` | the check is made again; not equal — no switch |
//! | 5 | a last round and its check, the table of names, the origin, one PUT of the pointer | the root is read again: it names `P` — switched; else the step again |
//! | 6–7 | the devices move to `N` in their cycles (`join::follow`) | a cycle again |
//! | 8 | a round from `O` into `N` (the tail) at every start and once a day | the round again |
//! | 9 | a last round and a check of `N`, then the objects of `O` go | the deletion goes on; what is left is garbage without a key |
//!
//! Only by the person's word ([`cloud_vault_move_start`]); a second device
//! that would start while a catalogue of another one is in the root is told
//! so and may cancel it ([`cancel`] with `elsewhere`).

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite};
use tauri::{AppHandle, Manager, Runtime};
use veydan_core::{settings, AppError, CmdResult, Core, Schema};
use veydan_shell::seams::{code, CloudError, LockBox, PqAccount, Signer, VaultHosts};
use veydan_shell::sync_config as config;
use veydan_sync::carry::{self, Book, Compare, Ledger, Name};
use veydan_sync::keys::MANIFEST_KEY;
use veydan_sync::origin::{self, Origin};
use veydan_sync::rooted::{catalogue_of, CATALOGUE_PREFIX};
use veydan_sync::{Engine, Manifest, Probe, Rooted, Storage, SyncError, Vmk};
use zeroize::Zeroizing;

use crate::api::{AccountState, CloudApi, Usage};
use crate::escrow::{EscrowStore, HttpEscrowStore};
use crate::vault::{self, Sources, VaultStatus};

#[path = "recreate_old.rs"]
mod old;
pub(crate) use old::{take_over, DELETED};
#[cfg(test)]
pub(crate) use old::take_over_at;

/// The tables of the course (module `cloud`).
pub const SCHEMA: Schema = Schema {
    module: "cloud",
    steps: &[concat!(
        // The one course of a re-creation this device runs, its stage and
        // where it stands.
        "CREATE TABLE cloud_vault_move (
            id          INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
            stage       TEXT NOT NULL,
            from_id     TEXT NOT NULL,
            from_root   TEXT NOT NULL DEFAULT '',
            catalogue   TEXT NOT NULL,
            to_id       TEXT NOT NULL,
            manifest    TEXT NOT NULL,
            generation  INTEGER NOT NULL,
            ancestors   TEXT NOT NULL DEFAULT '[]',
            moves       INTEGER NOT NULL DEFAULT 0,
            started_at  INTEGER NOT NULL,
            switched_at INTEGER NOT NULL DEFAULT 0,
            delete_at   INTEGER NOT NULL DEFAULT 0,
            tail_at     INTEGER NOT NULL DEFAULT 0,
            done        INTEGER NOT NULL DEFAULT 0,
            total       INTEGER NOT NULL DEFAULT 0,
            paused      TEXT NOT NULL DEFAULT ''
        );",
        // The book of the carry (`carry::Book`): a name under `O` → its
        // kind and its name under `N`.
        "CREATE TABLE cloud_vault_move_names (
            old  TEXT PRIMARY KEY NOT NULL,
            kind TEXT NOT NULL,
            new  TEXT NOT NULL
        );",
        // The file each device's log was carried up to, and whether the
        // device goes on with its log in `N` itself.
        "CREATE TABLE cloud_vault_move_logs (
            device  TEXT PRIMARY KEY NOT NULL,
            carried INTEGER NOT NULL DEFAULT 0,
            left    INTEGER NOT NULL DEFAULT 0
        );",
    ),
    // The manifest of the root before the switch: put back when the
    // catalogue the root was switched to was taken away (third review, D4).
    "ALTER TABLE cloud_vault_move ADD COLUMN root_before BLOB NOT NULL DEFAULT x'';",
    // The account that began the course (its public key, hex): a course
    // goes on only under it (fifteenth review, L2-1). Empty in a row of
    // before: such a course ends `left`.
    "ALTER TABLE cloud_vault_move ADD COLUMN npub TEXT NOT NULL DEFAULT '';"],
};

/// The words of a re-creation that does not start or does not go on.
pub mod words {
    /// The server does not count a catalogue in the right pool yet
    /// (`usage.layout` < 2, decision Р6).
    pub const SERVER_NOT_READY: &str = "vault_server_not_ready";
    /// The pools would not hold a second copy (decision Р5: each is used no
    /// more than half).
    pub const NO_ROOM: &str = "vault_no_room";
    /// The account is in `grace` or `suspended`: nothing can be written.
    pub const READ_ONLY: &str = "vault_read_only";
    /// The root holds a catalogue of another re-creation, one no pointer
    /// shows: it runs on another device (`cancel` with `elsewhere`).
    pub const ELSEWHERE: &str = "vault_move_elsewhere";
    /// A log of the vault stops at a file that does not open or does not
    /// go on from the one before: a carry would drop the rest.
    pub const LOG_BROKEN: &str = "vault_log_broken";
    /// The vault holds records of a kind no part of this app knows: start
    /// the re-creation in Space.
    pub const TYPES_UNKNOWN: &str = "vault_types_unknown";
    /// This device does not hold the secret of the account by the relays'
    /// answer of now.
    pub const NOT_HOLDER: &str = "vault_not_holder";
    /// Not on Veydan Cloud, or bound to no vault.
    pub const NOT_CLOUD: &str = "vault_not_cloud";
    /// A re-creation runs here already.
    pub const RUNNING: &str = "vault_move_running";
    /// The vault of this device was started anew in place of another
    /// (`anew`, 14.13), and that one still lies in the storage, waiting
    /// for its day: a re-creation now would close the way back to it for
    /// good (the start is taken back only while the root names the vault
    /// started anew). Made anew once the old vault has gone, once its day
    /// has come on the clock of the server whether it has gone or not
    /// (seven days after the root was pointed away from it: the device
    /// that made the start may be gone, and nothing else removes that
    /// vault), or after the start was taken back.
    pub const ANEW_PENDING: &str = "vault_move_anew_pending";
    /// No re-creation to cancel.
    pub const NONE: &str = "vault_move_none";
    /// The root names the new vault: the switch is made and the re-creation
    /// cannot be cancelled any more.
    pub const SWITCHED: &str = "vault_move_switched";
    /// Another device cancelled this re-creation (its catalogue is gone).
    pub const CANCELLED: &str = "vault_move_cancelled";
    /// The root no longer names the vault this re-creation started from:
    /// another one was switched to; this one is dropped, the device goes to
    /// that one in its cycle.
    pub const SUPERSEDED: &str = "vault_move_superseded";
}

/// Why a course waits (`move.paused` of the status, 14.6).
pub mod paused {
    pub const QUOTA: &str = "quota";
    pub const READ_ONLY: &str = "read_only";
    pub const OFFLINE: &str = "offline";
    /// The lock is closed: the key of the identity signs no request of the
    /// storage and the box gives no key of the course. Goes by itself once
    /// the lock opens.
    pub const LOCKED: &str = "locked";
    /// The device has no identity now (its key was deleted): nothing can
    /// be signed, so nothing is written or deleted, and the course is kept
    /// as it stands until the key of the account that began it is entered
    /// again — then it goes on. The key of another account ends it `left`
    /// (the owner's word, 2026-12-06; internal/pq-plan.md §11, row 117).
    pub const NO_IDENTITY: &str = "no_identity";
    /// The key of the identity of this device does not read (the storage
    /// of the messenger failed under the signer, `storage` of the seams):
    /// nothing is signed, so nothing is written or deleted. No network
    /// that is back mends it, so it is not `offline`; the course is kept
    /// and tried again at every pass (the second review of the branch,
    /// M4).
    pub const KEY_UNREADABLE: &str = "key_unreadable";
    pub const LOG_BROKEN: &str = "log_broken";
    /// The secret of the account changed during the course: the origin it
    /// would seal is of a generation gone. Way out before the switch:
    /// cancel, and start anew.
    pub const NOT_HOLDER: &str = "not_holder";
    /// A catalogue of another re-creation appeared in the root before the
    /// switch.
    pub const ELSEWHERE: &str = "elsewhere";
    /// Before the deletion of the old vault, the new one did not read as
    /// holding every row of it: nothing is deleted.
    pub const NOT_VERIFIED: &str = "not_verified";
    /// The account has an escrow of the twelve words that does not name
    /// the new vault yet: the old one stays until a device that keeps the
    /// Recovery Key has moved (fourth review, finding 5).
    pub const ESCROW_BEHIND: &str = "escrow_behind";
    /// On the day of the deletion a creator that keeps the Recovery Key
    /// could not write its escrow again, and the server said why: the
    /// storage is over its quota, the account is in its grace, this
    /// device is to be confirmed first, the escrow there does not read.
    /// Words issued anew mend none of that, so it is not `escrow_behind`
    /// and offers no reissue: the status carries the reason (`why`), the
    /// old vault stays and the next pass asks again (the third review of
    /// the branch, m2).
    pub const ESCROW_REFUSED: &str = "escrow_refused";
    /// Before the switch, the new vault did not read as the old one after
    /// [`NOT_CONVERGING_AFTER`] calls in a row (devices keep writing, or a
    /// row the carry cannot make the same): the course goes on trying,
    /// and the person may cancel it (seventh review, F9).
    pub const NOT_CONVERGING: &str = "not_converging";
    /// On the day of the deletion the root names the old vault again
    /// (whatever put its manifest back): it is the vault in use and nothing
    /// of it is deleted (eighth review, 9; ninth review, E). No other
    /// device runs a course for that.
    pub const OLD_IN_USE: &str = "old_in_use";
    /// After this device wrote the pointer, the root names a vault no key
    /// of this device opens (a reset of the secret it is not confirmed in
    /// yet): it may be made from the vault made anew, which then stays
    /// (ninth review, C; tenth review, 4). Way out: confirm this device.
    pub const SUCCESSOR_CLOSED: &str = "successor_closed";
    /// The box `cloud` holds no key of the course any more (a reset of the
    /// lock erased it): nothing can be carried or checked. Way out: cancel,
    /// which before the switch takes the catalogue away and after it
    /// forgets the course, the old vault left where it lies (fifteenth
    /// review, L2-2).
    pub const KEYS_LOST: &str = "keys_lost";
}

/// Why a course ended before its step 9 (`move.ended`, at `stage =
/// ended`): the old vault stays (seventh review, F1).
pub mod ended {
    /// The creator left the sync: it is bound to no vault, to a vault of
    /// no line of the course, or another account signs on this device now
    /// (fifteenth review, L2-1).
    pub const LEFT: &str = "left";
    /// The creator's sync is no longer on Veydan Cloud.
    pub const NOT_CLOUD: &str = "not_cloud";
    /// The vault made anew is gone from the storage: another device made
    /// it anew in turn and deleted it at its own step 9 (eighth review, 1).
    pub const SUPERSEDED: &str = "superseded";
}

/// The stages of the course (`move.stage`).
pub mod stage {
    /// Steps 1–2: the row and the keys are here, the catalogue is being made.
    pub const MADE: &str = "made";
    /// Steps 3–5: the carry, until the switch.
    pub const CARRYING: &str = "carrying";
    /// Steps 6–8: the root names the new vault; the old one lies beside it.
    pub const SWITCHED: &str = "switched";
    /// Step 9: the old vault is being deleted.
    pub const DELETING: &str = "deleting";
}

/// What a pass of the course does on this device right now (`move.step`,
/// 14.6): told while it runs, none between the passes and after the
/// switch. The screen says each in words, so that a pass of many minutes
/// never stands as a count that does not move (QA 2026-12-10, R4-2).
pub mod step {
    /// Step 0 of a start: the checks and the read of every log, before
    /// the course has its row (`move.stage = none`).
    pub const CHECKING: &str = "checking";
    /// Step 2: the catalogue of the new vault is made.
    pub const PREPARING: &str = "preparing";
    /// Step 3 and the last round of step 5: objects and log files are
    /// carried; `move.done` grows with every one.
    pub const COPYING: &str = "copying";
    /// Step 4 and the check of step 5: the new vault is read whole and
    /// compared with the old one.
    pub const VERIFYING: &str = "verifying";
    /// Step 5: the table of names, the origin and the one write of the root.
    pub const SWITCHING: &str = "switching";
}

/// The key of the box `cloud` that holds the master key of the old vault
/// until it is deleted (step 8: only the creator keeps it).
pub(crate) const KEY_FROM: &str = "vault_move_from";
/// The master key of the new vault, from step 1 until the device moved.
pub(crate) const KEY_TO: &str = "vault_move_to";
/// A catalogue of another device found in the root (`move.elsewhere`).
const ELSEWHERE_KEY: &str = "cloud_vault_move_elsewhere";
/// When the root was last listed for a catalogue of another device by a
/// look of a device that offers the re-encryption ([`look_elsewhere`]),
/// unix seconds.
const ELSEWHERE_LOOKED_KEY: &str = "cloud_vault_move_elsewhere_looked";
/// How often a look lists the root for such a catalogue: a listing of
/// `v2-` names every object of every catalogue (row 154 of §11).
const LOOK_ELSEWHERE_EVERY: u64 = 5 * 60;
/// The word of [`step`] a pass of this device is at ([`set_step`]).
const STEP_KEY: &str = "cloud_vault_move_step";
/// Why the course of this device ended before its step 9 ([`ended`]),
/// until a course starts or is cancelled.
const ENDED_KEY: &str = "cloud_vault_move_ended";
/// How many calls in a row ended before the switch with the new vault not
/// reading as the old one ([`paused::NOT_CONVERGING`]).
const TRIES_KEY: &str = "cloud_vault_move_tries";
/// What the check found wrong at the last pause `not_verified` or
/// `not_converging` (`move.why`).
const WHY_KEY: &str = "cloud_vault_move_why";
/// With `successor_closed`: this device holds the secret the relays name
/// now, so confirming it is no way out (eleventh review, 7).
const CLOSED_HOLDER_KEY: &str = "cloud_vault_move_closed_holder";
/// What the last check of step 9 found wrong (`not_verified`), kept until
/// a check passes: the passes between the daily tries tell it too
/// (fifteenth review, L2-3).
const UNVERIFIED_KEY: &str = "cloud_vault_move_unverified";
/// After so many calls in a row whose carry did not converge, the course
/// pauses [`paused::NOT_CONVERGING`] (seventh review, F9).
pub(crate) const NOT_CONVERGING_AFTER: u32 = 10;
/// `layout` of the last answer of `GET /vault/v1/usage`.
pub(crate) const LAYOUT_KEY: &str = "cloud_vault_layout";

/// How long the old vault is kept after the switch (decision Р7).
pub const KEEP_OLD: Duration = Duration::from_secs(7 * 24 * 3600);
/// How many rounds of the carry and their checks a call of [`advance`]
/// makes before the switch when devices keep writing into the old vault.
const ROUNDS: usize = 3;

/// Where a test stops the course, as a device that dies there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    /// Right after the step of this number.
    After(u8),
    /// Right after the n-th write into the new vault, before the book
    /// heard of it.
    Write(u64),
}

/// What the course stands on.
pub struct Ground<'a> {
    pub sources: &'a Sources<'a>,
    /// The box `cloud` of the lock.
    pub boxed: &'a dyn LockBox,
    /// The storage of the account whose public key (hex) is given, from
    /// its root: one that signs only as that account
    /// (`sync::storage_of_account`) — a request the identity of the device
    /// would sign as another account is refused there and never sent, at
    /// every try of it (internal/pq-plan.md §11, rows 116 and 132).
    pub open: &'a (dyn Fn(&str) -> CmdResult<Box<dyn Storage>> + Send + Sync),
    /// A test stops the course here; `None` in the app.
    pub halt: Option<&'a (dyn Fn(Halt) -> bool + Send + Sync)>,
    /// The client of Veydan Cloud, which tells whether the account has an
    /// escrow of the twelve words ([`escrow_exists`]); `None` only in a
    /// test of an account without one.
    pub escrow: Option<&'a dyn CloudApi>,
    /// The store of the escrows of the account whose public key (hex) is
    /// given, which signs only as that account: the storage host tells
    /// what the account holds ([`escrow_exists`]). `None` where the
    /// messenger has no way to the hosts, and in a test without one.
    pub store: Option<&'a StoreOf<'a>>,
    /// Writes the escrow of this device again now, as its daily refresh
    /// does (`escrow::refresh`); `None` in a test that has none.
    pub refresh: Option<&'a dyn Refresh>,
}

/// [`Ground::store`].
pub type StoreOf<'a> = dyn Fn(&str) -> Box<dyn crate::escrow::EscrowStore> + Send + Sync + 'a;

/// The refresh of the escrow of this device ([`Ground::refresh`]): a
/// creator that keeps the Recovery Key names the new vault at once
/// (sixth review, 7).
pub trait Refresh: Send + Sync {
    /// `force`: compare with the server whatever the device wrote last.
    fn refresh(&self, force: bool) -> veydan_core::BoxFuture<'_, Result<bool, CloudError>>;
}

/// [`Refresh`] of the app: `recovery::refresh_escrow`.
struct AppRefresh<R: Runtime>(AppHandle<R>);

impl<R: Runtime> Refresh for AppRefresh<R> {
    fn refresh(&self, force: bool) -> veydan_core::BoxFuture<'_, Result<bool, CloudError>> {
        Box::pin(crate::recovery::refresh_escrow_with(&self.0, force))
    }
}

impl Ground<'_> {
    fn db(&self) -> &Pool<Sqlite> {
        self.sources.db
    }

    fn halted(&self, at: Halt) -> Result<(), Stop> {
        match self.halt.is_some_and(|halt| halt(at)) {
            true => Err(Stop::Error(AppError::other(format!("halted at {at:?}")))),
            false => Ok(()),
        }
    }

    /// The storage of the account `npub`: of the course, or of the
    /// identity a start or a cancel found.
    fn raw(&self, npub: &str) -> Result<Arc<dyn Storage>, Stop> {
        (self.open)(npub).map(Arc::from).map_err(|e| Stop::Pause(paused::OFFLINE, e.to_string()))
    }
}

/// What the server answers that a start needs (`GET /vault/v1/usage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub layout: u32,
    pub state: AccountState,
    /// Each pool: used and its limit.
    pub pools: Vec<(String, u64, u64)>,
    /// The shared storage of the plan (`storage.total_bytes`): what the
    /// vault and the media of chats take together, and its limit. None
    /// when the plan has no shared storage or an older host does not tell.
    pub total: Option<(u64, u64)>,
    /// The time of the server, unix seconds (`as_of`); 0: not told, and
    /// nothing that waits for a day of the server is taken as come.
    pub as_of: u64,
}

impl Server {
    pub fn of(usage: &Usage) -> Server {
        Server {
            as_of: usage.as_of,
            layout: usage.layout,
            state: usage.state,
            pools: usage.pools.iter().map(|(name, p)| (name.clone(), p.used, p.limit)).collect(),
            total: usage.total.as_ref().and_then(|t| t.limit.map(|limit| (t.used, limit))),
        }
    }

    /// The wall a second copy of the vault does not fit behind: a pool
    /// (each holds its bytes twice until the old vault is deleted), then
    /// the shared storage of the plan, which the server counts every write
    /// against beside the pool — the two pools and the media together
    /// (spec/vstore.md §6, §9; row 149 of §11 of internal/pq-plan.md).
    fn no_room(&self) -> Option<String> {
        if let Some((pool, used, limit)) = self.pools.iter().find(|(_, used, limit)| used.saturating_mul(2) > *limit) {
            return Some(format!("the pool {pool} holds {used} of {limit} bytes: a second copy does not fit"));
        }
        let copy = self.pools.iter().fold(0u64, |sum, (_, used, _)| sum.saturating_add(*used));
        match self.total {
            Some((used, limit)) if used.saturating_add(copy) > limit => Some(format!(
                "the storage of the plan holds {used} of {limit} bytes: a second copy of {copy} bytes does not fit"
            )),
            _ => None,
        }
    }
}

/// `move` of the status (14.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveStatus {
    /// A word of [`stage`].
    pub stage: String,
    /// What a pass does here now: a word of [`step`]; none between the
    /// passes. With `stage = none` and no course here: `checking` while a
    /// start reads the vault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// Objects and log files carried, counted from the book of the carry
    /// as each is written (the count a cut pass left included), and about
    /// how many the old vault holds — listed before the first round copies
    /// anything, then what the last round found, never below `done`; 0
    /// while none is known. The second is no promise: devices keep writing
    /// into the old vault.
    pub done: u64,
    pub total: u64,
    /// A word of [`paused`]; none while it goes.
    pub paused: Option<String>,
    /// A catalogue of a re-creation of another device is in the root.
    pub elsewhere: bool,
    /// When the old vault is deleted, unix seconds; after the switch.
    pub delete_at: Option<u64>,
    /// What ends the pause when it does not end by itself: a word of
    /// [`way_out`] (fifth review, D); none otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub way_out: Option<String>,
    /// Why a course ended without its step 9, at `stage = ended`: a word
    /// of [`ended`] (seventh review, F1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    /// What the check found wrong, at `paused = not_verified` or
    /// `not_converging`: the rows and objects, the first ten (seventh
    /// review, F9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The words of `move.way_out`.
pub mod way_out {
    /// `escrow_behind` and the device that keeps the Recovery Key never
    /// moves: issue the Recovery Key anew on a device that has moved —
    /// its escrow names the new vault, and step 9 goes. No term.
    pub const RECOVERY_KEY_REISSUE: &str = "recovery_key_reissue";
    /// `not_converging`, and `not_holder` before the switch: cancel the
    /// course (`cloud_vault_move_cancel`); the old vault stays as it is
    /// (seventh review, F9; eleventh review, 7).
    pub const CANCEL: &str = "cancel";
    /// `successor_closed` on a device to be confirmed: confirm it (it hears
    /// of the secret of the account); the course then tells the vault the
    /// root names. A device that holds the secret and still opens it with
    /// no key has no way out but leaving the sync, which ends the course
    /// and keeps both vaults (eleventh review, 7).
    pub const CONFIRM_DEVICE: &str = "confirm_device";
}

/// The row of the course.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Course {
    stage: String,
    from_id: String,
    /// The catalogue `O` lives in; empty: the root.
    from_root: String,
    catalogue: String,
    to_id: String,
    /// The manifest of `N` as it is put (a frozen manifest, its key wrapped
    /// under the passphrase v2 of `N`).
    manifest: String,
    generation: u32,
    ancestors: Vec<String>,
    moves: u32,
    started_at: u64,
    switched_at: u64,
    delete_at: u64,
    tail_at: u64,
    done: u64,
    total: u64,
    paused: String,
    /// The account that began it (hex); empty in a row of before.
    npub: String,
}

type CourseRow =
    (String, String, String, String, String, String, i64, String, i64, i64, i64, i64, i64, i64, i64, String);

const SELECT: &str = "SELECT stage, from_id, from_root, catalogue, to_id, manifest, generation, ancestors, moves,
    started_at, switched_at, delete_at, tail_at, done, total, paused FROM cloud_vault_move WHERE id = 1";

fn u(v: i64) -> u64 {
    u64::try_from(v).unwrap_or_default()
}

fn i(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

async fn load(db: &Pool<Sqlite>) -> CmdResult<Option<Course>> {
    // One transaction: the account is read with the row it is of (a tuple
    // of sqlx holds no more than sixteen).
    let mut tx = db.begin().await.map_err(AppError::db)?;
    let row: Option<CourseRow> = sqlx::query_as(SELECT).fetch_optional(&mut *tx).await.map_err(AppError::db)?;
    let npub: Option<String> = sqlx::query_scalar("SELECT npub FROM cloud_vault_move WHERE id = 1")
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::db)?;
    tx.commit().await.map_err(AppError::db)?;
    Ok(row.map(|r| Course {
        stage: r.0,
        from_id: r.1,
        from_root: r.2,
        catalogue: r.3,
        to_id: r.4,
        manifest: r.5,
        generation: u32::try_from(r.6).unwrap_or_default(),
        ancestors: serde_json::from_str(&r.7).unwrap_or_default(),
        moves: u32::try_from(r.8).unwrap_or_default(),
        started_at: u(r.9),
        switched_at: u(r.10),
        delete_at: u(r.11),
        tail_at: u(r.12),
        done: u(r.13),
        total: u(r.14),
        paused: r.15,
        npub: npub.unwrap_or_default(),
    }))
}

/// Whether this device runs a re-creation.
pub(crate) async fn running(db: &Pool<Sqlite>) -> CmdResult<bool> {
    Ok(load(db).await?.is_some())
}

/// The pass of this device is at `word` of [`step`] now (`move.step`); the
/// screens hear of it at once. Kept in the data file, per device: the end
/// of the pass takes it away ([`clear_step`]), and so does the start of
/// the app — a pass cut off by a crash runs no more.
async fn set_step(db: &Pool<Sqlite>, word: &str) {
    if settings::get(db, STEP_KEY).await.as_deref() != Some(word) {
        let _ = settings::set(db, STEP_KEY, word).await;
        progressed();
    }
}

/// No pass runs here any more: [`set_step`] is over.
async fn clear_step(db: &Pool<Sqlite>) {
    if settings::get(db, STEP_KEY).await.is_some() {
        let _ = settings::delete(db, STEP_KEY).await;
        progressed();
    }
}

/// The course went on (a step began, an object was carried): the screens
/// are told what is known now, at most once a second (`vault::told`).
fn progressed() {
    vault::tell();
}

/// Objects and log files carried so far, as the book in the data file
/// says: every write of the carry is kept there before the next one
/// ([`DbLedger`]), so the count moves while a round runs and stands where
/// a pass that was cut left it. The ids of large files are names of the
/// book but no objects ([`carry::kind::FILE`]); a log counts the file it
/// was carried up to.
async fn carried_count(db: &Pool<Sqlite>) -> u64 {
    let objects: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cloud_vault_move_names WHERE kind <> ?")
        .bind(carry::kind::FILE)
        .fetch_one(db)
        .await
        .unwrap_or(0);
    let logs: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(carried), 0) FROM cloud_vault_move_logs")
        .fetch_one(db)
        .await
        .unwrap_or(0);
    u(objects).saturating_add(u(logs))
}

/// [`carried_count`] of the book in memory.
fn counted(book: &Book) -> u64 {
    let objects = book.names.values().filter(|n| n.kind != carry::kind::FILE).count() as u64;
    objects.saturating_add(book.carried.values().sum::<u64>())
}

async fn save(db: &Pool<Sqlite>, c: &Course) -> CmdResult<()> {
    sqlx::query(
        "INSERT INTO cloud_vault_move (id, stage, from_id, from_root, catalogue, to_id, manifest, generation, ancestors,
            moves, started_at, switched_at, delete_at, tail_at, done, total, paused, npub)
         VALUES (1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET stage = excluded.stage, switched_at = excluded.switched_at,
            delete_at = excluded.delete_at, tail_at = excluded.tail_at, done = excluded.done,
            total = excluded.total, paused = excluded.paused, generation = excluded.generation,
            manifest = excluded.manifest",
    )
    .bind(&c.stage)
    .bind(&c.from_id)
    .bind(&c.from_root)
    .bind(&c.catalogue)
    .bind(&c.to_id)
    .bind(&c.manifest)
    .bind(i64::from(c.generation))
    .bind(serde_json::to_string(&c.ancestors).map_err(AppError::other)?)
    .bind(i64::from(c.moves))
    .bind(i(c.started_at))
    .bind(i(c.switched_at))
    .bind(i(c.delete_at))
    .bind(i(c.tail_at))
    .bind(i(c.done))
    .bind(i(c.total))
    .bind(&c.paused)
    .bind(&c.npub)
    .execute(db)
    .await
    .map_err(AppError::db)?;
    Ok(())
}

/// The course is over or forgotten: the row, the book, the keys.
async fn forget(g: &Ground<'_>) -> CmdResult<()> {
    drop_course(g.db(), g.boxed).await
}

async fn drop_course(db: &Pool<Sqlite>, boxed: &dyn LockBox) -> CmdResult<()> {
    let mut tx = db.begin().await.map_err(AppError::db)?;
    for table in ["cloud_vault_move", "cloud_vault_move_names", "cloud_vault_move_logs"] {
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table}")))
            .execute(&mut *tx)
            .await
            .map_err(AppError::db)?;
    }
    tx.commit().await.map_err(AppError::db)?;
    for key in [TRIES_KEY, WHY_KEY, CLOSED_HOLDER_KEY, UNVERIFIED_KEY, old::TAKEN_KEY] {
        let _ = settings::delete(db, key).await;
    }
    // Removing needs no open lock.
    let _ = boxed.delete(KEY_FROM).await;
    let _ = boxed.delete(KEY_TO).await;
    Ok(())
}

async fn load_book(db: &Pool<Sqlite>) -> CmdResult<Book> {
    let mut book = Book::default();
    let names: Vec<(String, String, String)> = sqlx::query_as("SELECT old, kind, new FROM cloud_vault_move_names")
        .fetch_all(db)
        .await
        .map_err(AppError::db)?;
    for (old, kind, new) in names {
        book.names.insert(old, Name { kind, new });
    }
    let logs: Vec<(String, i64, i64)> = sqlx::query_as("SELECT device, carried, left FROM cloud_vault_move_logs")
        .fetch_all(db)
        .await
        .map_err(AppError::db)?;
    for (device, carried, left) in logs {
        if carried > 0 {
            book.carried.insert(device.clone(), u(carried));
        }
        if left != 0 {
            book.left.insert(device);
        }
    }
    Ok(book)
}

/// The ledger of the carry in the data file. A test may stop it after a
/// write, before the book hears of it.
struct DbLedger<'a> {
    db: &'a Pool<Sqlite>,
    halt: Option<&'a (dyn Fn(Halt) -> bool + Send + Sync)>,
    writes: u64,
}

impl DbLedger<'_> {
    fn heard(&mut self) -> veydan_sync::Result<()> {
        self.writes += 1;
        match self.halt.is_some_and(|halt| halt(Halt::Write(self.writes))) {
            true => Err(SyncError::Disk(format!("halted after write {}", self.writes))),
            false => Ok(()),
        }
    }
}

fn db_error(e: sqlx::Error) -> SyncError {
    SyncError::Disk(format!("the data file: {e}"))
}

type LedgerFuture<'a> = Pin<Box<dyn Future<Output = veydan_sync::Result<()>> + Send + 'a>>;

impl Ledger for DbLedger<'_> {
    fn name<'l0, 'l1, 'l2, 'at>(&'l0 mut self, old: &'l1 str, name: &'l2 Name) -> LedgerFuture<'at>
    where
        'l0: 'at,
        'l1: 'at,
        'l2: 'at,
        Self: 'at,
    {
        Box::pin(async move {
            self.heard()?;
            sqlx::query("INSERT OR REPLACE INTO cloud_vault_move_names (old, kind, new) VALUES (?, ?, ?)")
                .bind(old)
                .bind(&name.kind)
                .bind(&name.new)
                .execute(self.db)
                .await
                .map_err(db_error)?;
            Ok(())
        })
    }

    fn carried<'l0, 'l1, 'at>(&'l0 mut self, device: &'l1 str, seq: u64) -> LedgerFuture<'at>
    where
        'l0: 'at,
        'l1: 'at,
        Self: 'at,
    {
        Box::pin(async move {
            self.heard()?;
            sqlx::query(
                "INSERT INTO cloud_vault_move_logs (device, carried) VALUES (?, ?)
                 ON CONFLICT(device) DO UPDATE SET carried = excluded.carried",
            )
            .bind(device)
            .bind(i(seq))
            .execute(self.db)
            .await
            .map_err(db_error)?;
            Ok(())
        })
    }

    fn left<'l0, 'l1, 'at>(&'l0 mut self, device: &'l1 str) -> LedgerFuture<'at>
    where
        'l0: 'at,
        'l1: 'at,
        Self: 'at,
    {
        Box::pin(async move {
            sqlx::query(
                "INSERT INTO cloud_vault_move_logs (device, left) VALUES (?, 1)
                 ON CONFLICT(device) DO UPDATE SET left = 1",
            )
            .bind(device)
            .execute(self.db)
            .await
            .map_err(db_error)?;
            Ok(())
        })
    }
}

/// The storage of the course refused to sign as another account in the
/// middle of a step: no word of [`paused`] — [`advance`] asks at once
/// whose course it is ([`still_ours`]) and ends or pauses it by that.
const OTHER_ACCOUNT: &str = "other_account";

/// Why a step did not go on: a pause the status shows (with what was
/// said), or an error.
pub(crate) enum Stop {
    Pause(&'static str, String),
    Error(AppError),
}

impl From<AppError> for Stop {
    fn from(e: AppError) -> Self {
        Stop::Error(e)
    }
}

/// A failure of the storage: the walls of the plan and the network are
/// pauses, anything else an error.
pub(crate) fn of_storage(e: SyncError) -> Stop {
    match &e {
        // The signer of the storage refused before anything was sent: the
        // lock is closed, the key of the identity is gone, or the identity
        // is another account now (rows 116, 117 and 151 of §11).
        _ if crate::sync::says(&e, code::LOCKED) => Stop::Pause(paused::LOCKED, e.to_string()),
        _ if crate::sync::says(&e, code::NO_IDENTITY) => Stop::Pause(paused::NO_IDENTITY, e.to_string()),
        _ if crate::sync::says(&e, crate::sync::OTHER_ACCOUNT) => Stop::Pause(OTHER_ACCOUNT, e.to_string()),
        // The signer could not read its key: a pause with a word of its
        // own, kept in the row — an error alone would leave the status
        // saying nothing (M4 of the second review).
        _ if crate::sync::says(&e, code::STORAGE) => Stop::Pause(paused::KEY_UNREADABLE, e.to_string()),
        SyncError::Quota { .. } => Stop::Pause(paused::QUOTA, e.to_string()),
        SyncError::Storage(m) if m.contains("read_only") => Stop::Pause(paused::READ_ONLY, e.to_string()),
        // This device's own disk: the ledger in its data file, and the
        // halts of the ledger in the tests (fourteenth review, 3).
        SyncError::Disk(m) => Stop::Error(AppError::Db(m.clone())),
        SyncError::Storage(_) | SyncError::Auth(_) => Stop::Pause(paused::OFFLINE, e.to_string()),
        _ => Stop::Error(AppError::other(e)),
    }
}

/// A failure of the box: closed is a pause.
pub(crate) fn of_box(e: CloudError) -> Stop {
    match e.is(code::LOCKED) {
        true => Stop::Pause(paused::LOCKED, e.to_string()),
        false => Stop::Error(AppError::other(e)),
    }
}

/// A refusal of the signer or of the keys of the account, asked outside
/// a request of the storage: each has its pause, anything else waits as
/// `offline` (the messenger is not up yet).
pub(crate) fn of_signer(e: CloudError) -> Stop {
    let word = match () {
        _ if e.is(code::LOCKED) => paused::LOCKED,
        _ if e.is(code::NO_IDENTITY) => paused::NO_IDENTITY,
        _ if e.is(code::STORAGE) => paused::KEY_UNREADABLE,
        _ => paused::OFFLINE,
    };
    Stop::Pause(word, e.to_string())
}

/// A failure of a look of the vault (`vault::settle`) inside a step: what
/// the signer refused keeps its word — the lock closed, no identity,
/// another account's key (asked again at once, [`advance`]) — whether the
/// look says it by its code or the storage said it first
/// (`vault::storage_error` keeps the text); the rest waits as `offline`
/// (the second review of the branch, m6).
fn of_look(e: CloudError) -> Stop {
    let says = |word: &str| e.is(word) || e.message.strip_prefix(word).is_some_and(|rest| rest.starts_with(": "));
    let word = match () {
        _ if says(code::LOCKED) => paused::LOCKED,
        _ if says(code::NO_IDENTITY) => paused::NO_IDENTITY,
        _ if says(crate::sync::OTHER_ACCOUNT) => OTHER_ACCOUNT,
        // The key of the identity did not read: no network that is back
        // mends it (M4 of the second review; the third, m7).
        _ if says(vault::KEY_UNREADABLE) => paused::KEY_UNREADABLE,
        _ => paused::OFFLINE,
    };
    Stop::Pause(word, e.to_string())
}

/// A doubt of [`vault::made_from`] in the words of the course (m6).
pub(crate) fn of_doubt(doubt: vault::Doubt) -> Stop {
    match doubt {
        vault::Doubt::Keys(e) => of_signer(e),
        // A failure of the storage that is no pause of its own is a doubt
        // still: the course waits and asks again.
        vault::Doubt::Storage(e) => {
            let why = e.to_string();
            match of_storage(e) {
                Stop::Error(e) if !local(&e) => Stop::Pause(paused::OFFLINE, why),
                stop => stop,
            }
        }
        vault::Doubt::Newer => Stop::Pause(paused::OFFLINE, "the vault the root names is of a later build".into()),
    }
}

pub(crate) fn refused(code: &str, message: impl Into<String>) -> AppError {
    AppError::other(CloudError::new(code, message.into()))
}

/// The manifest of the root, as a vault id: the vault there or the
/// catalogue the pointer names.
pub(crate) async fn root_names(raw: &dyn Storage) -> Result<Option<String>, Stop> {
    match Engine::probe(raw).await.map_err(of_storage)? {
        Probe::Vault(manifest) => Ok(Some(manifest.vault_id)),
        _ => Ok(None),
    }
}

/// The flag of a course met on another device (`move.elsewhere` with no
/// course here), looked at again by the look of the vault: once no
/// catalogue of another device is left in the root (cancelled there, or
/// this device moved on), it goes, and the status no longer shows a course
/// that does not run (thirteenth review, A). Only while the flag stands
/// and this device runs no course: the manifests of the catalogues the
/// flag names are asked for, one request each and no listing of the root
/// (row 154 of §11 of internal/pq-plan.md); a request that fails keeps the
/// flag.
pub(crate) async fn elsewhere_flagged(db: &Pool<Sqlite>) -> bool {
    settings::get(db, ELSEWHERE_KEY).await.is_some()
}

/// The flag was of the storage of another account ([`vault::forget_other_account`]).
pub(crate) async fn forget_elsewhere(db: &Pool<Sqlite>) {
    if settings::get(db, ELSEWHERE_KEY).await.is_some() {
        let _ = settings::delete(db, ELSEWHERE_KEY).await;
    }
}

/// See [`elsewhere_flagged`]: the flag looked at again against the root.
pub(crate) async fn recheck_elsewhere(db: &Pool<Sqlite>, raw: &dyn Storage) {
    if settings::get(db, ELSEWHERE_KEY).await.is_none() || load(db).await.ok().flatten().is_some() {
        return;
    }
    let Some(binding) = config::load_binding(db).await else {
        return;
    };
    let from_root = config::load_root(db).await;
    let place = if from_root.is_empty() { binding.vault_id } else { from_root };
    if let Ok(others) = flagged_there(db, raw, &[place.as_str()], &own_line(db, None).await).await {
        if others.is_empty() {
            let _ = settings::delete(db, ELSEWHERE_KEY).await;
        }
    }
}

/// Whether another device re-encrypts the vault, looked for by the look of
/// a device that offers the re-encryption itself: its status said nothing
/// of a course elsewhere and still offered the button while the computer
/// carried the vault — only a start or the step of the switch listed the
/// root (QA 2026-12-10, R4-4). Found, the flag is raised: the status says
/// `elsewhere` and offers no button, and the look asks for the manifest of
/// that catalogue alone from then on ([`recheck_elsewhere`]).
///
/// Only where the last look offered the re-encryption (`remedy =
/// recreate`), no course runs here and the flag is down, and no oftener
/// than [`LOOK_ELSEWHERE_EVERY`]: the listing of `v2-` names every object
/// of every catalogue (row 154 of §11). A root that does not answer leaves
/// what was known.
pub(crate) async fn look_elsewhere(db: &Pool<Sqlite>, offered: bool, raw: impl FnOnce() -> Option<Box<dyn Storage>>) {
    if !offered || settings::get(db, ELSEWHERE_KEY).await.is_some() || load(db).await.ok().flatten().is_some() {
        return;
    }
    let now = vault::now();
    let last = settings::get(db, ELSEWHERE_LOOKED_KEY).await.and_then(|at| at.parse::<u64>().ok()).unwrap_or(0);
    if now < last.saturating_add(LOOK_ELSEWHERE_EVERY) && last <= now {
        return;
    }
    let (Some(binding), Some(raw)) = (config::load_binding(db).await, raw()) else {
        return;
    };
    let from_root = config::load_root(db).await;
    let place = if from_root.is_empty() { binding.vault_id } else { from_root };
    let _ = settings::set(db, ELSEWHERE_LOOKED_KEY, &now.to_string()).await;
    // The line as a start reads it: a vault this one was started anew in
    // place of is no course of another device.
    let raw: Arc<dyn Storage> = Arc::from(raw);
    let Ok(line) = line_now(db, &raw, None).await else {
        return;
    };
    if let Ok(others) = catalogues(raw.as_ref(), &[place.as_str()], &line).await {
        if !others.is_empty() {
            let _ = settings::set(db, ELSEWHERE_KEY, &others.join(",")).await;
        }
    }
}

/// The catalogues the flag names ([`ELSEWHERE_KEY`]: those a start or the
/// step of the switch found).
async fn flagged(db: &Pool<Sqlite>) -> Vec<String> {
    let kept = settings::get(db, ELSEWHERE_KEY).await.unwrap_or_default();
    kept.split(',').filter(|id| !id.is_empty()).map(str::to_string).collect()
}

/// Which of the catalogues the flag names still hold a vault of another
/// device's re-creation, as [`catalogues`] tells one: a request for each
/// manifest and no listing of the root, whose answer names every object
/// of every catalogue (row 154 of §11). A catalogue that came since is not
/// looked for here: a start and the step of the switch list the root.
async fn flagged_there(
    db: &Pool<Sqlite>,
    raw: &dyn Storage,
    except: &[&str],
    line: &[String],
) -> Result<Vec<String>, Stop> {
    let mut out = Vec::new();
    for id in flagged(db).await {
        if except.contains(&id.as_str()) || out.contains(&id) {
            continue;
        }
        let key = format!("{}/{MANIFEST_KEY}", catalogue_of(&id));
        match raw.get(&key).await.map_err(of_storage)? {
            None => {}
            Some(bytes) if of_line(&bytes, line) => {}
            Some(_) => out.push(id),
        }
    }
    Ok(out)
}

/// Whether the manifest of a catalogue is of a vault of `line`.
fn of_line(manifest: &[u8], line: &[String]) -> bool {
    Manifest::from_json(manifest).ok().is_some_and(|m| line.contains(&m.vault_id))
}

/// The vaults this device knows as its own line: every vault it was bound
/// to, those it knows to have a successor, the ancestors the sealed origin
/// it accepted names, the vault a start anew replaced by the one it is
/// bound to (as the origin it accepted says, and as its own course of a
/// start says), and the vaults before the course it runs.
async fn own_line(db: &Pool<Sqlite>, c: Option<&Course>) -> Vec<String> {
    let past = config::load_past(db).await;
    let mut out = past.bound;
    out.extend(past.superseded);
    out.extend(vault::accepted_ancestors(db).await);
    // The vault a start anew replaced, which waits for its day beside the
    // vault this device is bound to (`anew`, 14.13): the catalogue it
    // lives in is no re-creation of another device.
    out.extend(crate::anew::replaced_line(db).await);
    if let Some(c) = c {
        out.push(c.from_id.clone());
        out.extend(c.ancestors.iter().cloned());
    }
    out
}

/// [`own_line`], with what the origin of the vault this device is bound to
/// says now of a vault it was started anew in place of: read from the
/// storage, so that a device that has not looked at its vault yet (a join
/// a moment ago) knows the catalogue of that vault for its own line too.
/// An origin that does not answer is a failure of the storage, and nothing
/// is judged; one that does not open says nothing.
async fn line_now(db: &Pool<Sqlite>, raw: &Arc<dyn Storage>, c: Option<&Course>) -> Result<Vec<String>, Stop> {
    let mut line = own_line(db, c).await;
    line.extend(replaced_now(db, raw).await?.map(|replaced| replaced.vault_id));
    Ok(line)
}

/// What the origin of the vault this device is bound to says now of a
/// vault it was started anew in place of ([`line_now`]). Taken as it is
/// read: the seal of an origin is not made over this field
/// (`Origin::claim`), so no seal vouches for it. The origin opens with the
/// key of the vault alone, and both uses lean to the careful side: the
/// vault named is not taken for a re-creation of another device, and a
/// re-creation is refused while it lies there — until its day, which the
/// storage dates ([`old_day`]) and the field can neither put off nor
/// bring nearer.
async fn replaced_now(db: &Pool<Sqlite>, raw: &Arc<dyn Storage>) -> Result<Option<origin::Replaced>, Stop> {
    Ok(origin_now(db, raw).await?.and_then(|origin| origin.replaced))
}

/// The origin of the vault this device is bound to, as it reads now. One
/// that does not answer is a failure of the storage; one that does not
/// open says nothing.
async fn origin_now(db: &Pool<Sqlite>, raw: &Arc<dyn Storage>) -> Result<Option<origin::Origin>, Stop> {
    let Some(binding) = config::load_binding(db).await else {
        return Ok(None);
    };
    let Ok(vmk) = Vmk::from_base64(&binding.vmk_b64) else {
        return Ok(None);
    };
    let there = rooted(raw, &config::load_root(db).await)?;
    match Engine::origin_in(there.as_ref(), &vmk, &binding.vault_id).await {
        Ok(origin) => Ok(origin),
        Err(e @ (SyncError::Storage(_) | SyncError::Auth(_) | SyncError::Disk(_))) => Err(of_storage(e)),
        Err(_) => Ok(None),
    }
}

/// Whether the vault `replaced` names still lies where it lay
/// ([`crate::anew::lies`]): an object of its devices, its origin, its
/// manifest. Never the place of the vault of this device itself. The mark
/// of a late device alone is no vault, nor the card of a device: one
/// written while the vault was being removed outlived it, says nothing any
/// more, and is taken away here.
pub(crate) async fn old_lies(db: &Pool<Sqlite>, raw: &Arc<dyn Storage>, replaced: &origin::Replaced) -> Result<bool, Stop> {
    if replaced.root == config::load_root(db).await {
        return Ok(false);
    }
    let there = rooted(raw, &replaced.root)?;
    let (lies, marks) = crate::anew::lies(there.as_ref(), replaced.root.is_empty()).await.map_err(of_storage)?;
    if !lies {
        for mark in marks {
            if let Err(e) = there.delete(&mark).await {
                eprintln!("cloud: a mark left where a vault was removed stays ({mark}): {e}");
            }
        }
    }
    Ok(lies)
}

/// The day of the vault `replaced` names, on the clock of the server:
/// seven days after the root was pointed away from it. From then on the
/// vault started anew is made anew also while that vault still lies in
/// the storage — the device that made the start may be gone, and only it
/// removes the vault. Counted from when the storage says the root was
/// written (the switch: nothing writes the root of a vault started anew
/// after it but a re-creation or an undo), so that a clock of the device
/// that made the start which ran ahead keeps nothing waiting for longer,
/// and one that ran behind closes the way back no earlier. A storage that
/// tells no time: from what the origin says. Neither: the day is not
/// known, and has not come.
pub(crate) async fn old_day(raw: &dyn Storage, replaced: &origin::Replaced) -> Result<Option<u64>, Stop> {
    let written = match raw.list_dated(MANIFEST_KEY).await.map_err(of_storage)? {
        Some(dated) => dated.into_iter().find(|(key, _)| key == MANIFEST_KEY).map(|(_, at)| at).filter(|at| *at > 0),
        None => None,
    };
    Ok(written.or(Some(replaced.at).filter(|at| *at > 0)).map(|at| at.saturating_add(KEEP_OLD.as_secs())))
}

/// A test makes a vault anew as a build of before does, which does not
/// know [`words::ANEW_PENDING`].
#[cfg(test)]
pub(crate) static BUILD_BEFORE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The catalogues of the root that hold a vault, but `except` and those
/// whose vault is of `line`: a catalogue of a vault before this one that
/// waits for step 9 of a course of another device is no re-creation of
/// another device and is never taken away by a cancel (third review, D6).
pub(crate) async fn catalogues(raw: &dyn Storage, except: &[&str], line: &[String]) -> Result<Vec<String>, Stop> {
    let mut out = Vec::new();
    for key in raw.list(CATALOGUE_PREFIX).await.map_err(of_storage)? {
        let Some(rest) = key.strip_prefix(CATALOGUE_PREFIX) else {
            continue;
        };
        let Some(id) = rest.strip_suffix(&format!("/{MANIFEST_KEY}")) else {
            continue;
        };
        if id.contains('/') || except.contains(&id) || out.iter().any(|c| c == id) {
            continue;
        }
        let manifest = raw.get(&key).await.map_err(of_storage)?;
        if manifest.is_some_and(|bytes| of_line(&bytes, line)) {
            continue;
        }
        out.push(id.to_string());
    }
    Ok(out)
}

/// Takes away a catalogue of another device's re-creation that the root did
/// not name when it was read: its manifest first, then the root is read
/// again — a creator may have switched to it in between, and then the
/// manifest goes back and nothing else is touched (third review, D4).
async fn take_away(raw: &dyn Storage, id: &str) -> Result<(), Stop> {
    let key = format!("{}/{MANIFEST_KEY}", catalogue_of(id));
    let manifest = raw.get(&key).await.map_err(of_storage)?;
    raw.delete(&key).await.map_err(of_storage)?;
    if root_names(raw).await?.as_deref() == Some(id) {
        if let Some(manifest) = manifest {
            raw.put(&key, &manifest).await.map_err(of_storage)?;
        }
        return Ok(());
    }
    remove_catalogue(raw, id).await
}

/// Removes every object of the catalogue `id` — never one the root names:
/// that is the vault in use, whatever a course believes of it (seventh
/// review, F2).
pub(crate) async fn remove_catalogue(raw: &dyn Storage, id: &str) -> Result<(), Stop> {
    if root_names(raw).await?.as_deref() == Some(id) {
        return Err(Stop::Pause(paused::ELSEWHERE, "the root names this catalogue: it is not removed".into()));
    }
    let prefix = format!("{}/", catalogue_of(id));
    for key in raw.list(&prefix).await.map_err(of_storage)? {
        raw.delete(&key).await.map_err(of_storage)?;
    }
    Ok(())
}

pub(crate) fn rooted(raw: &Arc<dyn Storage>, root: &str) -> Result<Box<dyn Storage>, Stop> {
    match root.is_empty() {
        true => Ok(Box::new(Shared(raw.clone()))),
        false => {
            let folder = Rooted::new(raw.clone(), &catalogue_of(root)).map_err(|e| Stop::Error(AppError::other(e)))?;
            Ok(Box::new(folder))
        }
    }
}

/// The vault this device is bound to, where it lives.
async fn bound_engine(g: &Ground<'_>, raw: &Arc<dyn Storage>) -> Result<Engine, Stop> {
    let db = g.db();
    let binding = config::load_binding(db)
        .await
        .ok_or_else(|| Stop::Pause(paused::OFFLINE, "this device is bound to no vault".into()))?;
    let vmk = Vmk::from_base64(&binding.vmk_b64).map_err(|e| Stop::Error(AppError::other(e)))?;
    let device = config::device_id(db).await?;
    Ok(Engine::with_key(rooted(raw, &config::load_root(db).await)?, &vmk, &binding.vault_id, &device))
}

/// Writes `lifts` — those of the origin the devices are bound to now —
/// into each origin `behind` it, the greater of each address, so that a
/// sighting told there counts one above them (the fifth review of
/// pq/recreate-fixes, n1).
///
/// Best effort: a write that fails is told in the log and the pass goes
/// on. It is no condition of step 9 — the judgement of that pass lays the
/// lifts over every sign by itself — and it grows `origin.bin` of the old
/// vault, which a storage at its quota refuses: a pass that stopped here
/// would never delete the very vault whose going frees the room (the
/// sixth review, 2). The next pass writes it again.
async fn write_lifts_back(lifts: &BTreeMap<String, u32>, behind: Vec<(&Engine, Origin)>) {
    for (engine, mut origin) in behind {
        let was = (origin.escrow_over.clone(), origin.escrow_over_lifted.clone());
        for (address, count) in lifts {
            origin.lift_escrow_over(address, *count);
        }
        origin.prune_escrow_over_lifts(|address| lifts.contains_key(address));
        if was == (origin.escrow_over.clone(), origin.escrow_over_lifted.clone()) {
            continue;
        }
        if let Err(e) = engine.write_origin(&origin).await {
            eprintln!("cloud: the lifts of an escrow written over did not reach the origin of a vault behind: {e}");
        }
    }
}

/// [`write_lifts_back`] in a pass after the switch that is not one of
/// step 9, which does it as it judges ([`escrow_moved`]): the lifts of
/// the origin of `bound`, else of `to`, into those behind it. The
/// person's word and the words issued anew are lifts written days before
/// the old vault goes, and until they stand in its origin a sighting told
/// there joins a count they lifted already and is lost; with this the
/// window is one pass (the sixth review, 3). Best effort all through: an
/// origin that does not read now is read by the next pass.
async fn lifts_back(from: &Engine, to: &Engine, bound: Option<&Engine>) {
    let mut lifts = None;
    let mut behind = Vec::new();
    for engine in [Some(from), Some(to), bound].into_iter().flatten() {
        match engine.read_origin().await {
            Ok(Some(origin)) if std::ptr::eq(engine, from) => behind.push((engine, origin)),
            Ok(Some(origin)) => behind.extend(lifts.replace((engine, origin))),
            Ok(None) => {}
            Err(e) => {
                eprintln!("cloud: the origins of the vaults were not read for the lifts of an escrow written over: {e}");
                return;
            }
        }
    }
    if let Some((_, origin)) = lifts {
        write_lifts_back(&origin.escrow_over_lifted, behind).await;
    }
}

/// One storage under two engines.
struct Shared(Arc<dyn Storage>);

#[async_trait::async_trait]
impl Storage for Shared {
    async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
        self.0.list(prefix).await
    }
    async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
        self.0.get(key).await
    }
    async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
        self.0.put(key, data).await
    }
    async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
        self.0.delete(key).await
    }
    async fn exists(&self, key: &str) -> veydan_sync::Result<bool> {
        self.0.exists(key).await
    }
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> veydan_sync::Result<bool> {
        self.0.put_if_absent(key, data).await
    }
}

async fn key_in_box(boxed: &dyn LockBox, key: &str) -> Result<Vmk, Stop> {
    // Gone for good (a reset of the lock erased the box): a pause with a
    // way out, not a failure every hour (fifteenth review, L2-2).
    let bytes = boxed.get(key).await.map_err(of_box)?.ok_or_else(|| {
        Stop::Pause(paused::KEYS_LOST, format!("the box of the module holds no key {key} of the re-creation"))
    })?;
    let raw: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| Stop::Error(AppError::other("a key of the re-creation in the box is not 32 bytes")))?;
    Ok(Vmk(raw))
}

/// The two engines of a course: `O` where it lives, `N` in its catalogue.
async fn engines(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &Course) -> Result<(Engine, Engine), Stop> {
    let device = config::device_id(g.db()).await?;
    let from = Engine::with_key(rooted(raw, &c.from_root)?, &key_in_box(g.boxed, KEY_FROM).await?, &c.from_id, &device);
    let to = Engine::with_key(rooted(raw, &c.catalogue)?, &key_in_box(g.boxed, KEY_TO).await?, &c.to_id, &device);
    Ok((from, to))
}

/// The origin of `N`, sealed by the holder: `moved` from `O`, the vaults
/// before `O` after it, the counter one more than `O`'s; `at` and
/// `carried` once the carry is over (they are outside the seal).
async fn sealed_origin(g: &Ground<'_>, c: &Course, at: u64, carried: &Book, revision: u32) -> Result<Origin, Stop> {
    sealed_origin_with(g, c, at, carried, &[], (revision, c.generation)).await
}

/// [`sealed_origin`], with the words `exposed` an origin before it said;
/// `seal` is the revision of the seal and the lowest generation the vault
/// lived under (third review, C1 and C2).
async fn sealed_origin_with(
    g: &Ground<'_>,
    c: &Course,
    at: u64,
    carried: &Book,
    exposed: &[origin::Exposed],
    seal: (u32, u32),
) -> Result<Origin, Stop> {
    let keys = vault::keys_of(g.sources).await.map_err(|e| Stop::Error(AppError::other(e)))?;
    let key = match keys.current.as_ref().filter(|k| k.generation == c.generation) {
        Some(key) => key,
        None => {
            return Err(Stop::Pause(
                paused::NOT_HOLDER,
                "the secret of the account changed during the re-creation".into(),
            ))
        }
    };
    let phrases = vault::Phrases::of(g.sources.signer, &keys).await.map_err(|e| Stop::Error(AppError::other(e)))?;
    let npub = phrases.npub.ok_or_else(|| Stop::Error(AppError::other("no key of the account")))?;
    let mut origin = Origin::new(origin::kind::MOVED, at, c.generation);
    let mut ancestors = vec![c.from_id.clone()];
    ancestors.extend(c.ancestors.iter().cloned());
    origin.from = Some(origin::From { vault_id: c.from_id.clone(), ancestors, carried: carried.carried.clone() });
    origin.moves = c.moves + 1;
    (origin.revision, origin.lived) = (seal.0, seal.1.min(c.generation));
    for word in exposed {
        origin.expose(&word.why, word.at);
    }
    vault::seal(&mut origin, &c.to_id, key, &npub).map_err(|e| Stop::Error(AppError::other(e)))?;
    Ok(origin)
}

/// What the origin of `O` says of an escrow written over by an older
/// build, taken into the origin of `N` before the escrow is asked about
/// at step 9: a device that has not moved yet tells the origin of the
/// vault it is bound to, which is `O` when `O` itself was made anew. Only
/// the signs that stand in `O` come over: its lifts count what was told
/// there, and `N` has counted on its own since the switch
/// ([`Origin::carry_escrow_over_signs`]; the fourth review, m3).
async fn carry_signs(from: &Engine, to: &Engine) -> Result<(), Stop> {
    let Some(before) = from.read_origin().await.map_err(of_storage)? else {
        return Ok(());
    };
    if !before.escrow_over_stands() {
        return Ok(());
    }
    let Some(mut now) = to.read_origin().await.map_err(of_storage)? else {
        return Ok(());
    };
    let was = now.escrow_over.clone();
    now.carry_escrow_over_signs(&before);
    if was != now.escrow_over {
        to.write_origin(&now).await.map_err(of_storage)?;
    }
    Ok(())
}

/// One lane for the course: a start, a call of [`advance`] and a cancel
/// never run side by side.
pub(crate) static LANE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Step 0 and step 1 (14.3): the checks, then the ids, the manifest and the
/// key of the new vault, kept here; the server is not written. Then the
/// course goes on ([`advance`]). `known` says whether a part of this app
/// owns a kind of record: a vault with records of a kind none owns is not
/// carried here (the references in them are checked by their owner).
pub async fn start(
    g: &Ground<'_>,
    server: &Server,
    known: &(dyn Fn(&str) -> bool + Send + Sync),
) -> CmdResult<MoveStatus> {
    begin_course(g, server, known).await?;
    advance(g).await
}

/// [`start`] up to its course: steps 0 and 1, the refusal of a start that
/// does not begin, and nothing of the carry. The command answers here and
/// leaves the course to go on in the background ([`cloud_vault_move_start`]):
/// it waited for the whole carry before, its button dimmed for as long
/// (QA 2026-12-10, R4-2). `move.step` is `checking` meanwhile.
pub async fn begin_course(
    g: &Ground<'_>,
    server: &Server,
    known: &(dyn Fn(&str) -> bool + Send + Sync),
) -> CmdResult<()> {
    let _lane = LANE.lock().await;
    let begun = begin(g, server, known).await;
    clear_step(g.db()).await;
    let refusal = match begun {
        Ok(()) => {
            let _ = settings::delete(g.db(), ENDED_KEY).await;
            None
        }
        Err(Stop::Error(e)) => Some(e),
        Err(Stop::Pause(word, why)) => Some(refused(&format!("vault_{word}"), why)),
    };
    match refusal {
        // The screen says it in words; the log of the device (logcat on a
        // phone) keeps the word and the reason.
        Some(e) => {
            say(format!("cloud: the re-encryption of the vault did not start: {e}"));
            Err(e)
        }
        None => Ok(()),
    }
}

/// A line of the log of the device: stderr, which a phone hands to the log
/// of the system (`veydan_shell::phone_log`: logcat, tag `veydan`). The
/// tests read what was said.
fn say(line: String) {
    #[cfg(test)]
    SAID.lock().unwrap_or_else(|e| e.into_inner()).push(line.clone());
    eprintln!("{line}");
}

#[cfg(test)]
pub(crate) static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The kinds of the vault `vault` this device knows of that no part of this
/// app owns (`known`), noted by the cycles of sync and by the last start
/// (`state::KINDS_UNKNOWN_KEY`): a start refuses them before it reads a log.
pub(crate) async fn kinds_unknown(
    db: &Pool<Sqlite>,
    vault: &str,
    known: &(dyn Fn(&str) -> bool + Sync),
) -> Vec<String> {
    let mut kinds = veydan_sync_host::state::kinds_unknown(db, vault).await;
    kinds.retain(|kind| !known(kind));
    kinds
}

async fn begin(g: &Ground<'_>, server: &Server, known: &(dyn Fn(&str) -> bool + Send + Sync)) -> Result<(), Stop> {
    let db = g.db();
    vault::forget_other_account(db, g.sources.signer).await;
    if load(db).await?.is_some() {
        return Err(refused(words::RUNNING, "a re-creation of the vault runs on this device").into());
    }
    // The status says the vault is being checked while this runs: the read
    // of every log takes a minute and more.
    set_step(db, step::CHECKING).await;
    let binding =
        config::load_binding(db).await.ok_or_else(|| refused(words::NOT_CLOUD, "this device is bound to no vault"))?;
    // Kinds this device already knows the vault keeps and no part of this
    // app owns: refused at once, not after the read of every log below (a
    // minute and more on a phone). Nothing done here mends it, whatever
    // else would refuse too.
    let noted = kinds_unknown(db, &binding.vault_id, known).await;
    if !noted.is_empty() {
        return Err(refused(
            words::TYPES_UNKNOWN,
            format!("records of the kinds {} are not known here (noted before)", noted.join(", ")),
        )
        .into());
    }
    let from_root = config::load_root(db).await;
    // The holder of the secret, by the relays' answer of now.
    let keys = vault::keys_of(g.sources).await.map_err(|e| Stop::Error(AppError::other(e)))?;
    let key = match keys.current.as_ref() {
        Some(key) if vault::is_holder_now(g.sources, key.generation).await => key,
        _ => {
            return Err(refused(
                words::NOT_HOLDER,
                "the relays do not answer now that this device holds the secret of the account",
            )
            .into())
        }
    };
    if server.layout < 2 {
        return Err(refused(words::SERVER_NOT_READY, "the server does not count a vault made anew yet").into());
    }
    if matches!(server.state, AccountState::Grace | AccountState::Suspended) {
        return Err(refused(words::READ_ONLY, "the account takes no writes now").into());
    }
    if let Some(why) = server.no_room() {
        return Err(refused(words::NO_ROOM, why).into());
    }
    // The account that begins the course: its storage signs only as it.
    let npub = g.sources.signer.pubkey().await.map_err(|e| Stop::Error(AppError::other(e)))?;
    let raw = g.raw(&npub)?;
    // The root names the vault of this device, or the catalogue it is in.
    let place = if from_root.is_empty() { binding.vault_id.as_str() } else { from_root.as_str() };
    if root_names(raw.as_ref()).await?.as_deref() != Some(place) {
        return Err(AppError::other(SyncError::VaultMismatch).into());
    }
    // Started anew in place of a vault that still waits for its day: not
    // made anew under it. Once the day has come on the clock of the server
    // it is, whether that vault has gone or not.
    #[cfg(test)]
    let asked = !BUILD_BEFORE.load(std::sync::atomic::Ordering::SeqCst);
    #[cfg(not(test))]
    let asked = true;
    // Of the vault started anew itself: one made from it (`moved`) names
    // the vault replaced too, and the way back was closed when it was made.
    let started = origin_now(db, &raw).await?.filter(|origin| asked && origin.kind != origin::kind::MOVED);
    if let Some(replaced) = started.and_then(|origin| origin.replaced) {
        let waits = old_lies(db, &raw, &replaced).await?
            && !old_day(raw.as_ref(), &replaced).await?.is_some_and(|day| server.as_of >= day);
        if waits {
            return Err(refused(
                words::ANEW_PENDING,
                "the vault this one was started anew in place of still lies in the storage: made anew once it has gone, or once its day has come",
            )
            .into());
        }
    }
    let others = catalogues(raw.as_ref(), &[place], &line_now(db, &raw, None).await?).await?;
    if !others.is_empty() {
        let _ = settings::set(db, ELSEWHERE_KEY, &others.join(",")).await;
        return Err(refused(words::ELSEWHERE, "a re-creation of the vault runs on another device").into());
    }
    let _ = settings::delete(db, ELSEWHERE_KEY).await;
    let vmk = Vmk::from_base64(&binding.vmk_b64).map_err(|e| Stop::Error(AppError::other(e)))?;
    let device = config::device_id(db).await?;
    let from = Engine::with_key(rooted(&raw, &from_root)?, &vmk, &binding.vault_id, &device);
    from.verify_manifest().await.map_err(of_storage)?;
    let read = from.read_every_log().await.map_err(of_storage)?;
    // The kinds no part of this app owns are noted, whole when every log
    // read to its end: the status offers no start they refuse, and the
    // next start refuses them before this read.
    let foreign: std::collections::BTreeSet<&str> =
        read.ops.iter().map(|op| op.entity_type.as_str()).filter(|kind| !known(kind)).collect();
    let whole = read.broken.is_empty();
    if let Err(e) =
        veydan_sync_host::state::note_kinds(db, &binding.vault_id, foreign.iter().copied(), known, whole).await
    {
        eprintln!("cloud: the kinds of the vault were not noted: {e}");
    }
    if let Some((device, why)) = read.broken.first() {
        return Err(refused(words::LOG_BROKEN, format!("the log of {device} is broken: {why}")).into());
    }
    if !foreign.is_empty() {
        let kinds: Vec<&str> = foreign.into_iter().collect();
        return Err(refused(words::TYPES_UNKNOWN, format!("records of the kinds {} are not known here", kinds.join(", ")))
            .into());
    }
    let phrases = vault::Phrases::of(g.sources.signer, &keys).await.map_err(|e| Stop::Error(AppError::other(e)))?;
    let (ancestors, moves) =
        vault::lineage(db, &from, &keys, phrases.npub.as_ref()).await.map_err(|e| Stop::Error(AppError::other(e)))?;

    // Step 1.
    let (catalogue, to_id) = (Manifest::new_vault_id(), Manifest::new_vault_id());
    let passphrase = phrases
        .v2(key, &to_id)
        .ok_or_else(|| Stop::Error(AppError::other("no passphrase for the id of a new vault")))?;
    let id = to_id.clone();
    let (manifest, new_vmk) = tokio::task::spawn_blocking(move || Manifest::create_with_id(&id, &passphrase))
        .await
        .map_err(AppError::other)?
        .map_err(|e| Stop::Error(AppError::other(e)))?;
    g.boxed.put(KEY_FROM, &Zeroizing::new(vmk.0)[..]).await.map_err(of_box)?;
    g.boxed.put(KEY_TO, &Zeroizing::new(new_vmk.0)[..]).await.map_err(of_box)?;
    let json =
        String::from_utf8(manifest.to_json().map_err(|e| Stop::Error(AppError::other(e)))?).map_err(AppError::other)?;
    let course = Course {
        stage: stage::MADE.into(),
        from_id: binding.vault_id,
        from_root,
        catalogue,
        to_id,
        manifest: json,
        generation: key.generation,
        ancestors,
        moves,
        started_at: vault::now(),
        switched_at: 0,
        delete_at: 0,
        tail_at: 0,
        done: 0,
        total: 0,
        paused: String::new(),
        npub,
    };
    save(db, &course).await?;
    g.halted(Halt::After(1))
}

/// Goes on with the course from where its row stands, as far as it can
/// now: to the switch, through a round of the tail, or through the
/// deletion when its day has come. A wall of the plan, the network, a
/// closed lock or a broken log is a pause the status shows; nothing is
/// lost by it. `None` when there is no course.
pub async fn advance(g: &Ground<'_>) -> CmdResult<MoveStatus> {
    let _lane = LANE.lock().await;
    let db = g.db();
    let Some(mut c) = load(db).await? else {
        return Err(refused(words::NONE, "no re-creation of the vault runs on this device"));
    };
    let mut result = steps(g, &mut c).await;
    // The pass is over, however it ended: no step runs here now.
    clear_step(db).await;
    if let Err(Stop::Pause(word, why)) = &result {
        if *word == OTHER_ACCOUNT {
            // The identity was replaced in the middle of the step, and the
            // storage refused to sign as it: whose course this is now is
            // asked at once — another account ends it `left`, no identity
            // pauses it, the account of the course back again waits for
            // the next call.
            result = match still_ours(g, &c).await {
                Ok(false) => Ok(()),
                Ok(true) => Err(Stop::Pause(paused::OFFLINE, why.clone())),
                Err(stop) => Err(stop),
            };
        }
    }
    match result {
        Ok(()) => {
            let _ = settings::delete(db, WHY_KEY).await;
            // The pass went on: the word of a pause before is gone.
            if let Some(kept) = load(db).await?.filter(|kept| !kept.paused.is_empty()) {
                save(db, &Course { paused: String::new(), ..kept }).await?;
            }
        }
        Err(Stop::Pause(word, why)) => {
            eprintln!("cloud: the re-creation of the vault waits ({word}): {why}");
            let told = [paused::NOT_VERIFIED, paused::NOT_CONVERGING, paused::ESCROW_REFUSED];
            let _ = match told.contains(&word) {
                true => settings::set(db, WHY_KEY, &why).await,
                false => settings::delete(db, WHY_KEY).await,
            };
            if word == paused::NOT_VERIFIED {
                let _ = settings::set(db, UNVERIFIED_KEY, &why).await;
            }
            if load(db).await?.is_some() {
                c.paused = word.to_string();
                save(db, &c).await?;
            }
        }
        Err(Stop::Error(e)) => return Err(e),
    }
    Ok(status_of(db, load(db).await?.as_ref(), false).await.unwrap_or_else(|| MoveStatus {
        stage: "done".into(),
        step: None,
        done: c.done,
        total: c.total,
        paused: None,
        elsewhere: false,
        delete_at: None,
        way_out: None,
        ended: None,
        why: None,
    }))
}

async fn steps(g: &Ground<'_>, c: &mut Course) -> Result<(), Stop> {
    let db = g.db();
    if end_if_left(db, g.boxed).await? || !still_ours(g, c).await? {
        return Ok(());
    }
    let raw = g.raw(&c.npub)?;
    // The word of the pause before goes with the first thing this pass
    // saves, or when the pass ends well ([`advance`]): a pass that stops
    // on an error before anything went on leaves it where it stood — an
    // `escrow_behind` is not wiped by a data file that did not read (M4
    // of the second review).
    c.paused.clear();
    if c.stage == stage::MADE {
        set_step(db, step::PREPARING).await;
        make_catalogue(g, &raw, c).await?;
        c.stage = stage::CARRYING.into();
        save(db, c).await?;
        g.halted(Halt::After(2))?;
    }
    if c.stage == stage::CARRYING && made_from_ours(g, &raw, c).await? {
        switched(db, c).await?;
    }
    if c.stage == stage::CARRYING {
        // A switch whose answer was lost: the root names the new vault.
        if root_names(raw.as_ref()).await?.as_deref() == Some(c.catalogue.as_str()) {
            confirm_switch(g, &raw, c).await?;
        } else if !carry_and_switch(g, &raw, c).await? {
            return Ok(());
        }
    }
    if c.stage == stage::SWITCHED {
        if !own_manifest_there(&raw, c).await? {
            // Gone while the root names it is a moment of another device
            // (a cancel takes the manifest and puts it back), never a vault
            // made anew in turn and deleted (ninth review, A).
            // A root that does not read is the pause offline, as at the
            // deletion (fourteenth review, 2).
            if root_read(raw.as_ref()).await?.as_deref() == Some(c.catalogue.as_str()) {
                // Lost for good it would pause for ever: the creator puts
                // back the manifest it keeps, unless one came meanwhile
                // (tenth review, 6).
                rooted(&raw, &c.catalogue)?
                    .put_if_absent(MANIFEST_KEY, c.manifest.as_bytes())
                    .await
                    .map_err(of_storage)?;
                return Err(Stop::Pause(
                    paused::OFFLINE,
                    "the manifest of the vault made anew is not there while the root names it".into(),
                ));
            }
            return superseded(g).await;
        }
        let (from, to) = engines(g, &raw, c).await?;
        // What any device of `N` needs to delete the old vault, should
        // this one be gone by its day (`old.bin`, RE-2). Another device of
        // the account deleted it on its day: the course is over here too.
        // One began to delete it and was cut off: what is left goes at the
        // next pass, with no check of a vault cut short.
        match old::look(g, &to, c).await? {
            old::Look::Gone => return Ok(()),
            old::Look::Begun => {
                if old::claim(g, &to).await? {
                    c.stage = stage::DELETING.into();
                    save(db, c).await?;
                }
                return Ok(());
            }
            old::Look::Waits => {}
        }
        rewrap_after_reset(g, &to, c).await?;
        let now = vault::now();
        // The creator reached `N` or a vault beyond it: `N` is among the
        // vaults it was bound to (seventh review, F1), or among those it
        // moved on from.
        let past = config::load_past(db).await;
        let beyond = past.superseded.contains(&c.to_id);
        let moved_here = beyond || past.bound.contains(&c.to_id);
        // Step 9 waits for the escrow of the twelve words to name the new
        // vault, when the account has one: a restore by an escrow that
        // names the old one needs it (fourth review, finding 5). Asked
        // before the tail, which it costs nothing to skip. A creator
        // beyond `N` asks the vault it is bound to: its escrow names that
        // one, whose origin says so (eighth review, 1 a).
        // Past the day of the deletion the root is read first, at every
        // call, and kept: a root that names the old vault again is told
        // every hour and wins over any other wait (eleventh review, 6;
        // twelfth review, 5), while the tail still carries what is written
        // into the old vault meanwhile (thirteenth review, D).
        let past_day = now >= c.delete_at && moved_here;
        let old_in_use = past_day && old_named(raw.as_ref(), c).await?;
        if past_day && !old_in_use {
            let bound = match beyond {
                true => Some(bound_engine(g, &raw).await?),
                false => None,
            };
            carry_signs(&from, &to).await?;
            escrow_moved(g, c, Some(&from), &to, bound.as_ref()).await?;
            // On the day one device of the account carries the last tail,
            // checks and deletes (RE-2): another one that holds the claim
            // now does it, and this one stands aside until it is done or
            // cut off.
            if !old::claim(g, &to).await? {
                return Ok(());
            }
        } else {
            // Not a pass of step 9: the lifts go back into the origins
            // behind all the same, at every pass after the switch.
            let bound = match beyond {
                true => bound_engine(g, &raw).await.ok(),
                false => None,
            };
            lifts_back(&from, &to, bound.as_ref()).await;
        }
        // The tail once a day, and on the day of the deletion; after that
        // day once a day again, not every hour (fourth review, finding 6).
        let due = now >= c.tail_at.saturating_add(DAY) || (now >= c.delete_at && c.tail_at < c.delete_at);
        if !due {
            return match old_in_use {
                true => Err(old_in_use_pause()),
                false => Ok(()),
            };
        }
        let mut book = load_book(db).await?;
        tail(g, &from, &to, &mut book, c).await?;
        g.halted(Halt::After(8))?;
        if old_in_use {
            return Err(old_in_use_pause());
        }
        if vault::now() < c.delete_at || !moved_here {
            return Ok(());
        }
        root_ours(g, &raw, c).await?;
        // Step 9: the new vault holds every row of the old one, and the
        // objects its rows name, before anything of the old one goes. The
        // rows of a device left that never came back are carried first
        // into a log of their own (fourth review, finding 6).
        let mut wrong = carry::verify(&from, &to, &book, Compare::NotOlder).await.map_err(of_storage)?;
        // A row of a device left that names an object never carried is
        // refused by the carry: not verified, nothing deleted.
        let carried = |e: SyncError| match e {
            SyncError::Format(why) => Stop::Pause(paused::NOT_VERIFIED, why),
            e => of_storage(e),
        };
        if !wrong.is_empty() && carry::carry_left(&from, &to, &book).await.map_err(carried)?.is_some() {
            wrong = carry::verify(&from, &to, &book, Compare::NotOlder).await.map_err(of_storage)?;
        }
        if !wrong.is_empty() {
            return Err(Stop::Pause(paused::NOT_VERIFIED, reasons(&wrong)));
        }
        let _ = settings::delete(db, UNVERIFIED_KEY).await;
        old::begin(&to, c).await?;
        c.stage = stage::DELETING.into();
        save(db, c).await?;
    }
    if c.stage == stage::DELETING {
        // The escrow is read again right before anything goes: the tail
        // and the check since the question of this pass may have taken
        // long, and a pass that begins here (the app was closed after the
        // check) asked nothing yet. Behind again: back to the tail, as a
        // root that names the old vault (the second review, nits).
        // The origin of `N` is read with its key in the box; with the
        // keys of the course gone (a reset of the lock, which the
        // deletion itself does not need) by the binding of this device,
        // which is bound to `N` or to a vault beyond it.
        let to = match key_in_box(g.boxed, KEY_TO).await {
            Ok(key) => {
                let device = config::device_id(db).await?;
                Some(Engine::with_key(rooted(&raw, &c.catalogue)?, &key, &c.to_id, &device))
            }
            Err(Stop::Pause(word, _)) if word == paused::KEYS_LOST => None,
            Err(stop) => return Err(stop),
        };
        let bound = match to.is_none() || config::load_past(db).await.superseded.contains(&c.to_id) {
            true => Some(bound_engine(g, &raw).await?),
            false => None,
        };
        // And the origin of `O`, while its key is in the box: a pass that
        // begins here carried no sign over from it (the fourth review, m1).
        let from = match key_in_box(g.boxed, KEY_FROM).await {
            Ok(key) => {
                let device = config::device_id(db).await?;
                Some(Engine::with_key(rooted(&raw, &c.from_root)?, &key, &c.from_id, &device))
            }
            Err(Stop::Pause(word, _)) if word == paused::KEYS_LOST => None,
            Err(stop) => return Err(stop),
        };
        // Deleted by another device meanwhile, or deleted by another now.
        if let Some(to) = to.as_ref() {
            if old::look(g, to, c).await? == old::Look::Gone {
                return Ok(());
            }
        }
        let asked = match (to.as_ref(), bound.as_ref()) {
            (Some(to), bound) => escrow_moved(g, c, from.as_ref(), to, bound).await,
            (None, Some(bound)) => escrow_moved(g, c, from.as_ref(), bound, None).await,
            (None, None) => Ok(()),
        };
        // A wait that may last days goes back to the tail; one for an
        // answer of the server or for the lock stays where it is, and the
        // next pass asks again (the third review, m1).
        if let Err(Stop::Pause(word, why)) = asked {
            if word == paused::ESCROW_BEHIND || word == paused::ESCROW_REFUSED {
                c.stage = stage::SWITCHED.into();
                save(db, c).await?;
            }
            return Err(Stop::Pause(word, why));
        }
        asked?;
        // Another device deletes it now: this one stands aside (RE-2).
        if let Some(to) = to.as_ref() {
            if !old::claim(g, to).await? {
                return Ok(());
            }
        }
        // The root names the old vault: back to the tail, so that what was
        // written into it meanwhile is carried and checked again before
        // anything of it goes (tenth review, 5).
        // Any other failure stops the call with the course kept: a root
        // that does not read is no leave to forget the course, whose row
        // and keys are the only way back to the old vault (eleventh
        // review, 1).
        match delete_old(g, &raw, c).await {
            Ok(()) => {}
            Err(Stop::Pause(word, why)) if word == paused::OLD_IN_USE => {
                c.stage = stage::SWITCHED.into();
                save(db, c).await?;
                return Err(Stop::Pause(word, why));
            }
            // A failure of the storage is a pause the status tells, the
            // course kept (twelfth review, 6); one of this device's own
            // data file stays an error (thirteenth review, E).
            Err(Stop::Error(e)) if !local(&e) => {
                return Err(Stop::Pause(paused::OFFLINE, format!("the old vault was not deleted: {e}")))
            }
            Err(e) => return Err(e),
        }
        // Every device of the account says the old vault is gone; a write
        // that fails is a pause, and the next pass deletes again (nothing)
        // and writes it.
        if let Some(to) = to.as_ref() {
            match old::tombstone(g, to, c).await {
                Ok(()) => {}
                Err(Stop::Error(e)) if !local(&e) => {
                    return Err(Stop::Pause(paused::OFFLINE, format!("the deletion of the old vault was not told: {e}")))
                }
                Err(e) => return Err(e),
            }
        }
        g.halted(Halt::After(9))?;
        forget(g).await?;
    }
    Ok(())
}

/// Ends the course of a creator that left the sync or Veydan Cloud: the
/// row and the keys go, the old vault stays, and the status keeps why
/// (seventh review, F1). `true`: ended.
async fn end_if_left(db: &Pool<Sqlite>, boxed: &dyn LockBox) -> CmdResult<bool> {
    let why = match (config::on_cloud(db).await, config::load_binding(db).await) {
        (false, _) => ended::NOT_CLOUD,
        (true, None) => ended::LEFT,
        (true, Some(_)) => return Ok(false),
    };
    if load(db).await?.is_none() {
        return Ok(false);
    }
    end_course(db, boxed, why).await?;
    Ok(true)
}

/// The row and the keys go, the storage is not touched, and the status
/// keeps why ([`ended`]).
async fn end_course(db: &Pool<Sqlite>, boxed: &dyn LockBox, why: &str) -> CmdResult<()> {
    drop_course(db, boxed).await?;
    settings::set(db, ENDED_KEY, why).await?;
    Ok(())
}

/// The identity of the device now: its public key, none when it has no
/// identity. A closed lock or a messenger that does not answer is a pause.
async fn signs_now(g: &Ground<'_>) -> Result<Option<String>, Stop> {
    match g.sources.signer.pubkey().await {
        Ok(npub) => Ok(Some(npub)),
        Err(e) if e.is(code::NO_IDENTITY) => Ok(None),
        Err(e) => Err(of_signer(e)),
    }
}

/// Whether the vault `bound` this device is bound to lies beyond `N` in
/// the line of the course: the device moved on from `N` (it knows `N` to
/// have a successor), it came to `bound` by a move — a vault made anew
/// more times than `N`, as the move noted — and the origin it accepted of
/// `bound`, once it accepted one, names `N` among the vaults before it. A
/// vault the device joined or made after it left the sync is none of that,
/// though `N` stays among the vaults it knows to have a successor for
/// good (`VaultPast` is never cleared; internal/pq-plan.md §11, row 116).
async fn beyond(db: &Pool<Sqlite>, past: &config::VaultPast, bound: &str, c: &Course) -> bool {
    past.superseded.contains(&c.to_id)
        && past.moves.get(bound).is_some_and(|moves| *moves > c.moves.saturating_add(1))
        && vault::accepted_names(db, bound, &c.to_id).await != Some(false)
}

/// Whether the course is still of this device's account and of the vault
/// it is bound to (fifteenth review, L2-1). The storage of the course
/// signs only as the account that began it (`Ground::open`), so under
/// another account nothing of it could go on; and bound to a vault of no
/// line of the course (the device left and joined or made another), every
/// read and write of a step would be of a vault the course knows nothing
/// of. So the course ends `left` and touches nothing; both vaults stay.
/// The line of the course is `O`, `N`, and a vault beyond `N` the device
/// moved to ([`beyond`]).
///
/// No identity on the device is no other account: nothing can be signed,
/// the course pauses [`paused::NO_IDENTITY`] and goes on when the key of
/// its account is back (row 117 of §11, the owner's word). A messenger
/// that does not answer and a closed lock are pauses too. `false`: ended.
async fn still_ours(g: &Ground<'_>, c: &Course) -> Result<bool, Stop> {
    let db = g.db();
    let npub = signs_now(g).await?;
    let past = config::load_past(db).await;
    let bound = match config::load_binding(db).await {
        Some(b) if b.vault_id == c.from_id || b.vault_id == c.to_id => true,
        Some(b) => beyond(db, &past, &b.vault_id, c).await,
        None => false,
    };
    if bound && !c.npub.is_empty() {
        match npub {
            Some(npub) if npub == c.npub => return Ok(true),
            Some(_) => {}
            None => {
                return Err(Stop::Pause(
                    paused::NO_IDENTITY,
                    "this device has no identity: the course waits for the key of its account".into(),
                ))
            }
        }
    }
    end_course(db, g.boxed, ended::LEFT).await?;
    Ok(false)
}

/// The account of Veydan Cloud was deleted on this device: its storage is
/// gone with it, and so is any course of it (`left`, nothing touched;
/// fifteenth review, L2-1).
pub(crate) async fn account_left(db: &Pool<Sqlite>, boxed: &dyn LockBox) -> CmdResult<()> {
    let _lane = LANE.lock().await;
    if load(db).await?.is_some() {
        end_course(db, boxed, ended::LEFT).await?;
    }
    Ok(())
}

/// [`end_if_left`] in the lane of the course: a step that runs is not
/// raced (eighth review, 5).
async fn end_if_left_in_lane(db: &Pool<Sqlite>, boxed: &dyn LockBox) -> CmdResult<bool> {
    let _lane = LANE.lock().await;
    end_if_left(db, boxed).await
}

/// The person dismisses the word of a course that ended
/// (`cloud_vault_move_cancel` with no course): no storage is needed, so
/// it goes off Veydan Cloud too (eighth review, 8). `true`: there was one.
pub(crate) async fn dismiss_ended(db: &Pool<Sqlite>) -> CmdResult<bool> {
    let _lane = LANE.lock().await;
    if load(db).await?.is_some() || settings::get(db, ENDED_KEY).await.is_none() {
        return Ok(false);
    }
    settings::delete(db, ENDED_KEY).await?;
    Ok(true)
}

/// The answer of a dismissal (`cloud_vault_move_cancel` with no course):
/// the look made after it, or, when the look failed where the dismissal
/// did not, the answer of the last look with its course read now (ninth
/// review, H).
pub(crate) async fn dismissed_status(
    db: &Pool<Sqlite>,
    looked: Result<VaultStatus, CloudError>,
) -> Result<VaultStatus, CloudError> {
    match looked {
        Ok(status) => Ok(status),
        Err(e) => vault::known_status(db).await.ok_or(e),
    }
}

/// A call whose carry did not converge before the switch: counted, and
/// after [`NOT_CONVERGING_AFTER`] in a row a pause with what the check
/// found, which the next call clears as it tries again (seventh review,
/// F9). `false`: not switched.
async fn not_converging(db: &Pool<Sqlite>, wrong: &[String]) -> Result<bool, Stop> {
    let tries = settings::get(db, TRIES_KEY).await.and_then(|t| t.parse::<u32>().ok()).unwrap_or(0).saturating_add(1);
    settings::set(db, TRIES_KEY, &tries.to_string()).await?;
    match tries >= NOT_CONVERGING_AFTER {
        true => Err(Stop::Pause(paused::NOT_CONVERGING, reasons(wrong))),
        false => Ok(false),
    }
}

/// What the check found wrong, the first ten, for `move.why`.
fn reasons(wrong: &[String]) -> String {
    const SHOWN: usize = 10;
    let mut out = wrong.iter().take(SHOWN).cloned().collect::<Vec<_>>().join("; ");
    if wrong.len() > SHOWN {
        out.push_str(&format!("; {} more", wrong.len() - SHOWN));
    }
    out
}

/// Step 2: the manifest of `N` and its origin in the catalogue. The
/// manifest is put only where there is none; one that is there is ours or
/// another vault's, which ends the course.
async fn make_catalogue(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &Course) -> Result<(), Stop> {
    let storage = rooted(raw, &c.catalogue)?;
    let json = c.manifest.as_bytes();
    if !storage.put_if_absent(MANIFEST_KEY, json).await.map_err(of_storage)? && !own_manifest_there(raw, c).await? {
        return Err(AppError::other("the catalogue of the re-creation holds another vault").into());
    }
    let (from, to) = engines(g, raw, c).await?;
    let mut origin = sealed_origin(g, c, 0, &Book::default(), 0).await?;
    // A vault started anew in place of another says so in every vault
    // made from it (`anew`, 14.13): the vault it replaced stays of the
    // line of its devices, and a device bound to that one is told.
    origin.replaced = from.read_origin().await.map_err(of_storage)?.and_then(|before| before.replaced);
    to.write_origin(&origin).await.map_err(of_storage)?;
    Ok(())
}

/// One round of the carry with its ledger; progress kept in the row. The
/// book in the data file hears of every write as it is made, and the
/// status counts from it ([`carried_count`]); each write wakes the screens
/// ([`progressed`]). `after`: past the switch, a round that only adds
/// ([`carry::tail`]).
async fn round(
    g: &Ground<'_>,
    from: &Engine,
    to: &Engine,
    book: &mut Book,
    c: &mut Course,
    after: bool,
) -> Result<carry::Round, Stop> {
    if !after {
        set_step(g.db(), step::COPYING).await;
    }
    let mut ledger = DbLedger { db: g.db(), halt: g.halt, writes: 0 };
    // About how many the old vault holds, told before the first round
    // copies anything: that round carries nearly everything (an hour for
    // a vault of a few GB) and learns its own total only at its end, so
    // the count said nothing of how long to wait (row 228 of §11 of
    // internal/pq-plan.md). From the listings alone; a listing that fails
    // leaves the total unknown, and the round says why.
    if !after && c.total == 0 {
        if let Ok(about) = carry::estimate(from, book).await {
            c.total = about.max(c.done);
            save(g.db(), c).await?;
            progressed();
        }
    }
    // The log files carried before this round: a round counts only those
    // past them (`carry::Round::total`).
    let logs_before: u64 = book.carried.values().sum();
    let round = match after {
        false => carry::round(from, to, book, &mut ledger, &mut |_| progressed()).await,
        true => carry::tail(from, to, book, &mut ledger, &mut |_| progressed()).await,
    }
    .map_err(of_storage)?;
    if let Some((device, why)) = round.broken.first() {
        return Err(Stop::Pause(paused::LOG_BROKEN, format!("the log of {device} is broken: {why}")));
    }
    c.done = counted(book);
    // What the old vault held as this round listed it: every object (those
    // carried before and those looked at again among them, each once) and
    // every log file. An object counted twice made the total grow with
    // every round (QA 2026-12-10, R4-2: «252 of 380»).
    c.total = c.total.max(round.total.saturating_add(logs_before)).max(c.done);
    save(g.db(), c).await?;
    Ok(round)
}

/// Steps 3–5. Rounds and their checks until `N` reads as `O` does under
/// the new names, then a last round, its check, the checks of the root
/// and the one write of the switch. `false`: not switched in this call
/// (devices keep writing, another catalogue appeared); the course stays.
async fn carry_and_switch(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &mut Course) -> Result<bool, Stop> {
    let db = g.db();
    let (from, to) = engines(g, raw, c).await?;
    // A catalogue another device cancelled: nothing is carried into it
    // again, what is left of it goes and the course with it.
    if !own_manifest_there(raw, c).await? {
        return cancelled_elsewhere(g, raw, c).await;
    }
    let mut book = load_book(db).await?;
    let mut wrong = Vec::new();
    for _ in 0..ROUNDS {
        round(g, &from, &to, &mut book, c, false).await?;
        g.halted(Halt::After(3))?;
        set_step(db, step::VERIFYING).await;
        wrong = carry::verify(&from, &to, &book, Compare::Same).await.map_err(of_storage)?;
        g.halted(Halt::After(4))?;
        if wrong.is_empty() {
            break;
        }
    }
    if !wrong.is_empty() {
        return not_converging(db, &wrong).await;
    }

    // Step 5: the last round, its check at once, then the root.
    round(g, &from, &to, &mut book, c, false).await?;
    set_step(db, step::VERIFYING).await;
    let wrong = carry::verify(&from, &to, &book, Compare::Same).await.map_err(of_storage)?;
    if !wrong.is_empty() {
        return not_converging(db, &wrong).await;
    }
    let _ = settings::delete(db, TRIES_KEY).await;
    set_step(db, step::SWITCHING).await;
    let place = if c.from_root.is_empty() { c.from_id.as_str() } else { c.from_root.as_str() };
    match root_names(raw.as_ref()).await?.as_deref() {
        Some(named) if named == c.catalogue => return confirm_switch(g, raw, c).await,
        Some(named) if named == place => {}
        _ if made_from_ours(g, raw, c).await? => {
            switched(db, c).await?;
            return Ok(true);
        }
        _ => {
            // Another re-creation was switched to: this one is stale.
            remove_catalogue(raw.as_ref(), &c.catalogue).await?;
            forget(g).await?;
            return Err(refused(
                words::SUPERSEDED,
                "the vault was made anew by another device: this device goes to that one",
            )
            .into());
        }
    }
    if !own_manifest_there(raw, c).await? {
        return cancelled_elsewhere(g, raw, c).await;
    }
    let (except, line) = ([place, c.catalogue.as_str()], line_now(db, raw, Some(c)).await?);
    // While a catalogue this course met before is still there, the course
    // waits on a request for its manifest; the root is listed — every
    // object of every catalogue — once none of them is left, to find one
    // that came since (row 154 of §11).
    let mut others = flagged_there(db, raw.as_ref(), &except, &line).await?;
    if others.is_empty() {
        others = catalogues(raw.as_ref(), &except, &line).await?;
    }
    if !others.is_empty() {
        let _ = settings::set(db, ELSEWHERE_KEY, &others.join(",")).await;
        return Err(Stop::Pause(paused::ELSEWHERE, "a re-creation of the vault runs on another device".into()));
    }
    // No other course is left: the flag of the pause before goes
    // (fifteenth review, L2-4).
    let _ = settings::delete(db, ELSEWHERE_KEY).await;
    // What a device that moves needs, before the root shows the vault.
    let earlier = from.read_names().await.map_err(of_storage)?;
    to.write_names(&book.table(earlier.as_ref())).await.map_err(of_storage)?;
    let mut origin = sealed_origin(g, c, vault::now(), &book, 1).await?;
    // What the origin of `O` says of an escrow written over by an older
    // build goes on in `N` — the signs and their lifts are outside the
    // seal: a vault made anew from a vault made anew starts with them, or
    // the creator of the re-creation before would read none and delete
    // its old vault (the third review of the branch, M1).
    if let Some(before) = from.read_origin().await.map_err(of_storage)? {
        origin.carry_escrow_over(&before);
        origin.replaced = before.replaced;
    }
    to.write_origin(&origin).await.map_err(of_storage)?;
    // What any device of `N` needs to delete `O` on its day, should this
    // one be gone by then (RE-2): before the root shows `N`.
    let now = vault::now();
    let key = key_in_box(g.boxed, KEY_FROM).await?;
    to.write_old(&old::record(c, &key, now, now.saturating_add(KEEP_OLD.as_secs()), &book))
        .await
        .map_err(of_storage)?;

    // The one write: the manifest of the root becomes a pointer, a manifest
    // of version 1 whose key is wrapped under a passphrase thrown away.
    let catalogue = c.catalogue.clone();
    let (pointer, _) = tokio::task::spawn_blocking(move || {
        let mut thrown = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut thrown[..]).map_err(|e| SyncError::Crypto(e.to_string()))?;
        let passphrase = Zeroizing::new(crate::nip98::hex(&thrown[..]));
        Manifest::create_with_id(&catalogue, &passphrase)
    })
    .await
    .map_err(AppError::other)?
    .map_err(|e| Stop::Error(AppError::other(e)))?;
    let bytes = pointer.to_json().map_err(|e| Stop::Error(AppError::other(e)))?;
    let before = raw.get(MANIFEST_KEY).await.map_err(of_storage)?.unwrap_or_default();
    keep_root_before(db, &before).await?;
    raw.put(MANIFEST_KEY, &bytes).await.map_err(of_storage)?;
    g.halted(Halt::After(5))?;
    match root_names(raw.as_ref()).await?.as_deref() {
        Some(named) if named == c.catalogue => confirm_switch(g, raw, c).await,
        _ => Err(Stop::Pause(paused::ELSEWHERE, "the root was written by another device at the same moment".into())),
    }
}

/// Keeps the manifest of the root as it was before the switch.
async fn keep_root_before(db: &Pool<Sqlite>, bytes: &[u8]) -> CmdResult<()> {
    sqlx::query("UPDATE cloud_vault_move SET root_before = ? WHERE id = 1")
        .bind(bytes)
        .execute(db)
        .await
        .map_err(AppError::db)?;
    Ok(())
}

async fn root_before(db: &Pool<Sqlite>) -> CmdResult<Vec<u8>> {
    let kept: Option<(Vec<u8>,)> = sqlx::query_as("SELECT root_before FROM cloud_vault_move WHERE id = 1")
        .fetch_optional(db)
        .await
        .map_err(AppError::db)?;
    Ok(kept.map(|(bytes,)| bytes).unwrap_or_default())
}

/// The root names the catalogue of the course: switched, when the manifest
/// of the catalogue is there. A device that cancelled «another device's»
/// re-creation may have taken the catalogue away after reading the root
/// before the switch: then the manifest of the root before the switch goes
/// back and the course waits (`elsewhere`); its next step finds its
/// catalogue gone and ends (third review, D4).
async fn confirm_switch(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &mut Course) -> Result<bool, Stop> {
    if own_manifest_there(raw, c).await? {
        switched(g.db(), c).await?;
        return Ok(true);
    }
    let before = root_before(g.db()).await?;
    if !before.is_empty() {
        raw.put(MANIFEST_KEY, &before).await.map_err(of_storage)?;
    }
    Err(Stop::Pause(
        paused::ELSEWHERE,
        "the catalogue the root was switched to was taken away by another device: the root names the vault before again"
            .into(),
    ))
}

/// The catalogue of the course still holds its vault: a manifest of
/// `c.to_id`. Its bytes are not compared — a holder wraps it again after a
/// reset of the secret (seventh review, F2); taken away is a manifest gone
/// or of another vault. One that does not parse (cut short, still being
/// written) is a pause, never a catalogue taken away (eighth review, 4).
async fn own_manifest_there(raw: &Arc<dyn Storage>, c: &Course) -> Result<bool, Stop> {
    let Some(bytes) = rooted(raw, &c.catalogue)?.get(MANIFEST_KEY).await.map_err(of_storage)? else {
        return Ok(false);
    };
    match Manifest::from_json(&bytes) {
        Ok(m) => Ok(m.vault_id == c.to_id),
        Err(e) => Err(Stop::Pause(paused::OFFLINE, format!("the manifest of the vault made anew does not read whole: {e}"))),
    }
}

/// The root names a vault made from the vault of this course: the switch
/// of this device went through with its answer lost, a device moved to `N`
/// and made it anew from there (eighth review, 3). `N` is then the old
/// vault of that course for its seven days: this course stands switched
/// and never takes it away. A doubt of the storage is a pause.
///
/// After this device wrote the pointer (`root_before` kept), a vault it
/// cannot tell is a doubt, not «not made from `N`» (ninth review, C; tenth
/// review, 3): no key of this device opens it (a reset of the secret it
/// is not confirmed in yet) — the pause `successor_closed`; its manifest
/// is not there or does not parse, its origin is not there or stands under
/// no seal this device checks, the root names no vault — the pause
/// `offline`. «No» is only a vault
/// whose sealed origin, checked, does not name `N`, or any vault when this
/// device never wrote the pointer.
async fn made_from_ours(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &Course) -> Result<bool, Stop> {
    let wrote_pointer = !root_before(g.db()).await?.is_empty();
    let Some(named) = root_names(raw.as_ref()).await? else {
        // A root that names nothing after this device wrote the pointer
        // is a doubt too (eleventh review, 5).
        return match wrote_pointer {
            true => Err(Stop::Pause(paused::OFFLINE, "the root names no vault".into())),
            false => Ok(false),
        };
    };
    if named == c.catalogue || named == c.from_id || named == c.from_root {
        return Ok(false);
    }
    let storage = rooted(raw, &named)?;
    let Some(bytes) = storage.get(MANIFEST_KEY).await.map_err(of_storage)? else {
        return match wrote_pointer {
            true => Err(Stop::Pause(paused::OFFLINE, "the vault the root names has no manifest".into())),
            false => Ok(false),
        };
    };
    let Ok(manifest) = Manifest::from_json(&bytes) else {
        return match wrote_pointer {
            true => Err(Stop::Pause(paused::OFFLINE, "the manifest of the vault the root names does not read whole".into())),
            false => Ok(false),
        };
    };
    match vault::made_from(g.sources, storage.as_ref(), &manifest, &c.to_id).await {
        Ok(vault::MadeFrom::Yes) => Ok(true),
        Ok(vault::MadeFrom::Closed) if wrote_pointer => {
            // Confirming lifts it only on a device that does not hold the
            // secret the relays name now (eleventh review, 7).
            let keys = vault::keys_of(g.sources).await.map_err(|e| Stop::Error(AppError::other(e)))?;
            let holder = match keys.current.as_ref() {
                Some(key) => vault::is_holder_now(g.sources, key.generation).await,
                None => false,
            };
            let _ = match holder {
                true => settings::set(g.db(), CLOSED_HOLDER_KEY, "1").await,
                false => settings::delete(g.db(), CLOSED_HOLDER_KEY).await,
            };
            Err(Stop::Pause(
                paused::SUCCESSOR_CLOSED,
                "no key of this device opens the vault the root names: it may be made from the vault made anew".into(),
            ))
        }
        Ok(vault::MadeFrom::Unsealed) if wrote_pointer => Err(Stop::Pause(
            paused::OFFLINE,
            "the origin of the vault the root names is not there or does not stand".into(),
        )),
        Ok(vault::MadeFrom::No | vault::MadeFrom::Closed | vault::MadeFrom::Unsealed) => Ok(false),
        Err(doubt) => Err(of_doubt(doubt)),
    }
}

/// The vault made anew is gone from the storage (eighth review, 1 b): it
/// was made anew in turn and deleted at that course's step 9. Nothing of
/// this course can go on — no tail into it, no check against it — so the
/// course ends with [`ended::SUPERSEDED`]; the old vault stays.
async fn superseded(g: &Ground<'_>) -> Result<(), Stop> {
    forget(g).await?;
    settings::set(g.db(), ENDED_KEY, ended::SUPERSEDED).await?;
    Ok(())
}

/// Cancelled on another device: what this one wrote since goes too.
async fn cancelled_elsewhere(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &Course) -> Result<bool, Stop> {
    remove_catalogue(raw.as_ref(), &c.catalogue).await?;
    forget(g).await?;
    Err(refused(words::CANCELLED, "the re-creation was cancelled on another device").into())
}

/// The secret of the account was reset after the switch (third review,
/// D5): `N` is wrapped under a generation no device has a key of any
/// longer, and a device that has not moved cannot open it. The creator
/// holds the key of `N` in its box: as the holder the relays name now, it
/// seals the origin of `N` under the new generation — what it says made
/// of this course, the words the origin there said kept — and wraps the
/// manifest of `N` anew, the origin first. Not the holder: nothing, the
/// next step asks again.
async fn rewrap_after_reset(g: &Ground<'_>, to: &Engine, c: &mut Course) -> Result<(), Stop> {
    // A course taken over from `old.bin`: `N` is the vault of the binding,
    // which the look of the vault wraps.
    if old::taken(g.db(), c).await {
        return Ok(());
    }
    let keys = vault::keys_of(g.sources).await.map_err(|e| Stop::Error(AppError::other(e)))?;
    let Some(key) = keys.current.as_ref().filter(|k| k.generation != c.generation) else {
        return Ok(());
    };
    if !vault::is_holder_now(g.sources, key.generation).await {
        return Ok(());
    }
    let there = to.read_origin().await.map_err(of_storage)?;
    let (at, carried, exposed, seal) = match &there {
        Some(o) => (
            o.at,
            Book { carried: o.from.as_ref().map(|f| f.carried.clone()).unwrap_or_default(), ..Book::default() },
            o.exposed.clone(),
            (o.revision + 1, if o.lived > 0 { o.lived } else { c.generation }),
        ),
        None => (vault::now(), Book::default(), Vec::new(), (2, c.generation)),
    };
    let mut next = c.clone();
    next.generation = key.generation;
    let mut origin = sealed_origin_with(g, &next, at, &carried, &exposed, seal).await?;
    // The signs of an escrow written over and their lifts stay, and the
    // vault it was started anew in place of.
    if let Some(there) = &there {
        origin.carry_escrow_over(there);
        origin.replaced = there.replaced.clone();
    }
    let phrases = vault::Phrases::of(g.sources.signer, &keys).await.map_err(|e| Stop::Error(AppError::other(e)))?;
    let passphrase = phrases
        .v2(key, &c.to_id)
        .ok_or_else(|| Stop::Error(AppError::other("no passphrase for the vault made anew")))?;
    to.write_origin(&origin).await.map_err(of_storage)?;
    to.rewrap_manifest(&key_in_box(g.boxed, KEY_TO).await?, &passphrase).await.map_err(of_storage)?;
    let (manifest, _) = to.manifest().await.map_err(of_storage)?;
    next.manifest =
        String::from_utf8(manifest.to_json().map_err(|e| Stop::Error(AppError::other(e)))?).map_err(AppError::other)?;
    *c = next;
    save(g.db(), c).await?;
    Ok(())
}

async fn switched(db: &Pool<Sqlite>, c: &mut Course) -> CmdResult<()> {
    let now = vault::now();
    c.stage = stage::SWITCHED.into();
    c.switched_at = now;
    c.delete_at = now + KEEP_OLD.as_secs();
    c.paused.clear();
    save(db, c).await
}

/// Step 8: a round from the old vault into the new one — the tails of the
/// logs written by cycles that ran at the switch, and their objects — and
/// the table of names with them.
async fn tail(g: &Ground<'_>, from: &Engine, to: &Engine, book: &mut Book, c: &mut Course) -> Result<(), Stop> {
    let before = book.names.len();
    round(g, from, to, book, c, true).await?;
    if book.names.len() != before {
        let earlier = from.read_names().await.map_err(of_storage)?;
        let mut table = book.table(earlier.as_ref());
        // A device that took the course over started from the book of the
        // switch: what the table there says beyond it stays.
        if let Some(there) = to.read_names().await.map_err(of_storage)? {
            for (old, new) in there.names {
                table.names.entry(old).or_insert(new);
            }
        }
        to.write_names(&table).await.map_err(of_storage)?;
    }
    c.tail_at = vault::now();
    save(g.db(), c).await?;
    Ok(())
}

/// A refresh of the escrow that got no answer to its question: the
/// network, or a server that is busy or broken now — a `5xx` of the
/// storage by its word too (`502 storage`, `503 no_table`, `503 busy`,
/// `spec/vstore.md` §11). The pause `offline`, tried again at the next
/// pass; any other failure is a refusal.
const NO_ANSWER: [&str; 7] =
    [code::TRANSPORT, "internal", "rate_limited", "unavailable", "storage", "no_table", "busy"];

/// What the origins of the vault made anew (and of the one a creator
/// beyond it is bound to) say of the escrow of the twelve words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    /// An escrow named a vault after `O`, and none was read as written
    /// over since.
    Yes,
    /// None named one yet.
    No,
    /// A device of the vault read the escrow as written over by an older
    /// build, which names a vault before (`Origin::escrow_over`).
    Over,
}

fn old_build_pause(vault: Option<&str>) -> Stop {
    let names = match vault {
        Some(vault) => format!(" (it names the vault {vault})"),
        None => String::new(),
    };
    Stop::Pause(
        paused::ESCROW_BEHIND,
        format!(
            "a device with the same twelve words, of an older build, writes an escrow that names a vault before this one{names}: \
             update the app there, issue the words anew, or say that the device is gone"
        ),
    )
}

/// Whether step 9 may go as far as the escrow is concerned: the origin of
/// `N` says an escrow named it, or the account has no escrow. Else the
/// pause [`paused::ESCROW_BEHIND`]. The time in the origin is another
/// device's clock: only a device that moved puts it into `N`, so that it
/// is there is enough (fifth review, C). A creator that keeps the
/// Recovery Key writes its escrow now and looks at its vault, which puts
/// the time into `N` (sixth review, 7).
///
/// The word in the origin is said once, and the escrow is written again
/// by every device with the same words — by one of an older build too,
/// which did not move and names `O` at every daily check of its own
/// (internal/pq-plan.md §11, row 133). The server refuses such a write
/// over an escrow of version 2 (`spec/vstore.md` §8); for what it does
/// not refuse (an escrow of version 1, a host not updated yet) there is a
/// second line:
///
/// - a creator that keeps the Recovery Key reads the escrow at the server
///   at every pass of step 9 and again right before anything of `O` goes,
///   and deletes only in a pass where that read went through: the
///   network and a server that does not answer ([`NO_ANSWER`]) pause
///   `offline`, a closed lock `locked` (the second review of the branch,
///   m5). A write the server refused — over the quota, in the grace, the
///   device to be confirmed — is the pause `escrow_refused` with its
///   reason, unless the look of that very pass saw the escrow that
///   stands and it names the vault made anew already
///   (`vault::escrow_standing`): then there was nothing to write, and
///   step 9 goes on — else an account over its quota because the vault is
///   kept twice could never let the old one go (the third review, m2);
/// - an escrow of the format of before that names a vault before this
///   device's, read by this device (`vault::escrow_overwritten`) or by
///   any device of the vault, which says so in the origin
///   (`Origin::escrow_over`): the old vault stays, `escrow_behind`, until
///   a lift is written beside the sign — by the device that issues the
///   words anew (the older build does not know the new ones), or on the
///   person's word that that device is updated or gone
///   (`cloud_vault_old_build_gone`). No time lifts it: an app opened once
///   a week writes once a week; and a sign missing from an origin is not
///   lifted (`vault::settle_over`). The status tells `escrow_old_build`.
///
/// A creator without the Recovery Key cannot read the escrow and goes by
/// the origin.
async fn escrow_moved(
    g: &Ground<'_>,
    c: &Course,
    from: Option<&Engine>,
    to: &Engine,
    bound: Option<&Engine>,
) -> Result<(), Stop> {
    // The origin of `N`, or of the vault a creator beyond it is bound to:
    // either says an escrow named a vault after `O` (ninth review, B).
    //
    // A sign of an escrow written over is looked for in every origin of
    // the line this device can read — of `O` (`from`: a device that has
    // not moved tells it there; the fourth review, m1), of `N`, of the
    // vault of the binding — each by its own lifts, and in what this
    // device read there before: the origin is put back by every device
    // with no condition, and a sign another's write took away is not
    // lifted (the third review, M2). Over them all go the lifts of one
    // origin alone, the one the devices are bound to now (`bound`, else
    // `N`): there the person's word and the words issued anew are
    // written, and the lifts of another origin count the sightings told
    // in it, not these (the fourth review, m3).
    //
    // The lifts of that origin are written back into the others, the
    // greater of each address: an origin left behind counted on with its
    // own lifts, and a sighting told there after the word joined a sign
    // the origin of the binding had lifted already, or began again at a
    // count it had lifted — it stood for nothing, and the old vault went
    // (the fifth review, n1). With the lift there, the next sighting
    // counts one above it, in every origin of the line. That write is
    // best effort ([`write_lifts_back`]): what is judged here has the
    // lifts over every sign already.
    let named = || async {
        let mut said = Named::No;
        let mut signs = Origin::new(origin::kind::MOVED, 0, 0);
        let mut lifts = None;
        let mut behind = Vec::new();
        for engine in from.into_iter().chain(std::iter::once(to)).chain(bound) {
            let Some(origin) = engine.read_origin().await.map_err(of_storage)? else {
                continue;
            };
            signs.carry_escrow_over_signs(&origin);
            if std::ptr::eq(engine, to) || bound.is_some_and(|bound| std::ptr::eq(engine, bound)) {
                if origin.escrow.is_some() {
                    said = Named::Yes;
                }
                behind.extend(lifts.replace((engine, origin)));
            } else {
                behind.push((engine, origin));
            }
        }
        let lifts = lifts.map(|(_, origin)| origin.escrow_over_lifted).unwrap_or_default();
        write_lifts_back(&lifts, behind).await;
        for (address, count) in vault::signs_known(g.db()).await {
            signs.escrow_over_again(&address, count);
        }
        for (address, count) in lifts {
            signs.lift_escrow_over(&address, count);
        }
        Ok::<Named, Stop>(if signs.escrow_over_stands() { Named::Over } else { said })
    };
    // A box that does not say whether this device keeps the words is no
    // leave to go by the origin alone: closed, the pause `locked`; else a
    // doubt, `escrow_behind` (as `escrow_exists`, sixth review, 6).
    let kept = match g.refresh {
        Some(refresh) => match crate::escrow::load_rk(g.boxed).await {
            Ok(rk) => rk.map(|rk| (refresh, rk)),
            Err(e) if e.is(code::LOCKED) => return Err(Stop::Pause(paused::LOCKED, e.to_string())),
            Err(e) => {
                return Err(Stop::Pause(
                    paused::ESCROW_BEHIND,
                    format!("the box of this device did not say whether it keeps the twelve words: {e}"),
                ))
            }
        },
        None => None,
    };
    if let Some((refresh, rk)) = kept {
        // On the day of the deletion the write is compared with the
        // server (F13): the escrow may be gone from it, or written over
        // by another device (row 133 of §11). No answer pauses `offline`;
        // a refusal is the pause `escrow_behind` with its way out
        // (seventh review, F4) — whatever the origin said before: nothing
        // of `O` goes in a pass that did not read the escrow.
        // The words in force on this device, as its box keeps them: what
        // was read under other words says nothing of these.
        let address = crate::escrow::address_of_key(&rk).ok();
        // Only the look of this pass says what stands at the server.
        vault::ask_escrow_standing(g.db()).await;
        match refresh.refresh(true).await {
            Ok(_) => {}
            Err(e) if e.is(code::LOCKED) => return Err(Stop::Pause(paused::LOCKED, e.to_string())),
            Err(e) if NO_ANSWER.iter().any(|word| e.is(word)) => {
                return Err(Stop::Pause(paused::OFFLINE, e.to_string()))
            }
            // A refusal: the escrow was not written again. When the look
            // of this pass saw the one that stands, and it names the
            // vault made anew (or the one this device is bound to beyond
            // it), nothing was left to write, and the pass goes on to
            // what the origin says. Else the old vault stays, with the
            // reason told.
            Err(e) => {
                let stands = match address.as_deref() {
                    Some(address) => vault::escrow_standing(g.db(), address).await,
                    None => None,
                };
                let here = match bound.is_some() {
                    true => config::load_binding(g.db()).await.map(|b| b.vault_id),
                    false => None,
                };
                if !stands.is_some_and(|vault| vault == c.to_id || Some(vault) == here) {
                    return Err(Stop::Pause(
                        paused::ESCROW_REFUSED,
                        format!("the escrow of the twelve words was not written again: {e}"),
                    ));
                }
            }
        }
        if let Some(address) = address.as_deref() {
            vault::note_words(g.db(), Some(address)).await;
        }
        if let Some(over) = vault::escrow_overwritten(g.db(), address.as_deref()).await {
            return Err(old_build_pause(Some(&over.vault_id)));
        }
        if named().await? == Named::Yes {
            return Ok(());
        }
        // The look puts the time of the escrow into the origin, and
        // writes the lifts this device owes it.
        let looked = {
            let _look = vault::LANE.lock().await;
            vault::settle(g.sources, || (g.open)(&c.npub)).await
        };
        looked.map_err(of_look)?;
        match named().await? {
            Named::Yes => return Ok(()),
            Named::Over => return Err(old_build_pause(None)),
            Named::No => {}
        }
    } else {
        match named().await? {
            Named::Yes => return Ok(()),
            Named::Over => return Err(old_build_pause(None)),
            Named::No => {}
        }
    }
    let exists = match g.escrow {
        Some(api) => {
            let store = g.store.map(|store| store(&c.npub));
            escrow_exists(api, store.as_deref(), g.boxed).await.map_err(|e| match e.is(crate::sync::OTHER_ACCOUNT) {
                true => Stop::Pause(OTHER_ACCOUNT, e.to_string()),
                false => Stop::Pause(paused::OFFLINE, e.to_string()),
            })?
        }
        None => false,
    };
    match exists {
        false => Ok(()),
        true => Err(Stop::Pause(
            paused::ESCROW_BEHIND,
            "the escrow of the twelve words does not name the new vault yet".into(),
        )),
    }
}

/// Whether the account has an escrow of the twelve words, as far as this
/// device can tell; a doubt is «yes» (14.3, fifth review, A).
/// `recovery.configured` of `GET /account` is the config of the trusted
/// people, not the escrow. So: the Recovery Key or the state of an escrow
/// in the box of this device; what the storage host says the account
/// holds ([`EscrowStore::held`], `spec/vstore.md` §6) — any record is
/// «yes», and none is «no» when the host speaks for every host of its
/// bucket (`across_hosts`: the lists of the bucket are whole, §8);
/// trusted people, whose shares are of the Recovery Key. A host that
/// does not tell (vstore before 0.4.2), one that speaks for its own rows
/// alone and names none, and a device without a way to the hosts go by
/// the count as before: the line `escrow` of the breakdown of `GET
/// /vault/v1/usage` (no line of zero is given, and it is an hour behind),
/// a host that never counted the account being a doubt. A box that does
/// not answer is a doubt too (sixth review, 6): the pause `escrow_behind`
/// with its way out, not `offline` for good.
pub(crate) async fn escrow_exists(
    api: &dyn CloudApi,
    store: Option<&dyn EscrowStore>,
    boxed: &dyn LockBox,
) -> Result<bool, CloudError> {
    let rk = crate::escrow::load_rk(boxed).await;
    if !matches!(rk, Ok(None)) || !matches!(crate::escrow::load_state(boxed).await, Ok(None)) {
        return Ok(true);
    }
    let held = match store {
        Some(store) => store.held().await?,
        None => None,
    };
    let whole = match held {
        Some(held) if !held.ids.is_empty() => return Ok(true),
        Some(held) => held.across_hosts,
        None => false,
    };
    if !whole {
        let usage = api.usage().await?;
        if usage.reconciled_at.is_none() || usage.breakdown.iter().any(|line| line.prefix == "escrow" && line.objects > 0)
        {
            return Ok(true);
        }
    }
    Ok(api.account().await?.recovery.is_some_and(|r| r.configured))
}

/// Step 9: the objects of the old vault. At the root: its logs, blobs and
/// large files, its origin and its table of names — never the pointer,
/// the escrow or a catalogue. In a catalogue: the catalogue.
/// The root names the old vault again, whatever put its manifest back: it
/// is the vault in use, nothing of it goes (eighth review, 9), and the
/// pause has a word of its own (ninth review, E).
async fn old_not_named(raw: &dyn Storage, c: &Course) -> Result<(), Stop> {
    match old_named(raw, c).await? {
        true => Err(old_in_use_pause()),
        false => Ok(()),
    }
}

/// Whether the root names the old vault again. A root that does not read
/// is the pause `offline`, the course kept (thirteenth review, D).
async fn old_named(raw: &dyn Storage, c: &Course) -> Result<bool, Stop> {
    let place = if c.from_root.is_empty() { c.from_id.as_str() } else { c.from_root.as_str() };
    Ok(root_read(raw).await?.as_deref() == Some(place))
}

/// [`root_names`] where a root that does not read or does not parse is the
/// pause offline, the course kept, never a bare failure (thirteenth review,
/// D; fourteenth review, 2).
pub(crate) async fn root_read(raw: &dyn Storage) -> Result<Option<String>, Stop> {
    match root_names(raw).await {
        Err(Stop::Error(e)) if !local(&e) => {
            Err(Stop::Pause(paused::OFFLINE, format!("the root does not read: {e}")))
        }
        named => named,
    }
}

fn old_in_use_pause() -> Stop {
    Stop::Pause(paused::OLD_IN_USE, "the root names the old vault: it is not deleted".into())
}

/// A failure of this device's own data file, or a halt of the tests: an
/// error, never a pause of the storage (thirteenth review, E). Told by the
/// kind of the error, which [`of_storage`] gives the ledger's failures,
/// never by its words: a storage that answers with them is still a storage
/// (fourteenth review, 3).
pub(crate) fn local(e: &AppError) -> bool {
    matches!(e, AppError::Db(_) | AppError::Io(_))
}

/// Step 9 goes only on a root that names the vault made anew, or a vault
/// made from it: never because the root names something else or nothing —
/// another account's vault, one made after a leave, a root wiped
/// (fifteenth review, L2-1). The root that names the old vault is
/// `old_in_use`; any other is the pause `offline`, nothing deleted.
async fn root_ours(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &Course) -> Result<(), Stop> {
    old_not_named(raw.as_ref(), c).await?;
    if root_read(raw.as_ref()).await?.as_deref() == Some(c.catalogue.as_str()) || made_from_ours(g, raw, c).await? {
        return Ok(());
    }
    Err(Stop::Pause(
        paused::OFFLINE,
        "the root names neither the vault made anew nor one made from it: nothing of the old vault is deleted".into(),
    ))
}

async fn delete_old(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &Course) -> Result<(), Stop> {
    root_ours(g, raw, c).await?;
    remove_old(raw.as_ref(), &c.from_root).await
}

/// The objects of a vault that is no longer the vault of the account,
/// which lived in the catalogue `from_root` or, with none, at the root:
/// what step 9 removes, and what a start anew removes of the vault it
/// replaced on its day (`anew`). The caller has read the root.
pub(crate) async fn remove_old(raw: &dyn Storage, from_root: &str) -> Result<(), Stop> {
    if !from_root.is_empty() {
        return remove_catalogue(raw, from_root).await;
    }
    for prefix in ["devices/", "blobs/", "large-files/"] {
        for key in raw.list(prefix).await.map_err(of_storage)? {
            raw.delete(&key).await.map_err(of_storage)?;
        }
    }
    for key in [origin::ORIGIN_KEY, veydan_sync::names::NAMES_KEY] {
        raw.delete(key).await.map_err(of_storage)?;
    }
    Ok(())
}

/// Cancels the course of this device before its switch: the catalogue
/// goes, then the row and the keys; the old vault was never touched.
/// `elsewhere`, with no course here: the catalogue of another device's
/// re-creation goes (the person's word «cancel that one and start here»),
/// never the one the root points to or this device's own.
pub async fn cancel(g: &Ground<'_>, elsewhere: bool) -> CmdResult<()> {
    let _lane = LANE.lock().await;
    let db = g.db();
    let _ = settings::delete(db, ENDED_KEY).await;
    vault::forget_other_account(db, g.sources.signer).await;
    let course = load(db).await?;
    if let Some(c) = &course {
        // Of another account or vault: it ends `left`, nothing of the
        // storage is touched (fifteenth review, L2-1).
        if !still_ours(g, c).await.map_err(stop_error)? {
            return Ok(());
        }
        // The keys are lost after the switch: the course is forgotten, the
        // old vault left where it lies (fifteenth review, L2-2).
        if c.paused == paused::KEYS_LOST && (c.stage == stage::SWITCHED || c.stage == stage::DELETING) {
            return forget(g).await;
        }
    }
    // The storage of the account of the course; with no course, of the
    // identity of now.
    let npub = match course {
        Some(c) => c.npub,
        None => signs_now(g).await.map_err(stop_error)?.ok_or_else(|| {
            refused(&format!("vault_{}", paused::NO_IDENTITY), "this device has no identity")
        })?,
    };
    let raw = g.raw(&npub).map_err(stop_error)?;
    match load(db).await? {
        Some(mut c) if c.stage == stage::MADE || c.stage == stage::CARRYING => {
            if root_names(raw.as_ref()).await.map_err(stop_error)?.as_deref() == Some(c.catalogue.as_str())
                || made_from_ours(g, &raw, &c).await.map_err(stop_error)?
            {
                switched(db, &mut c).await?;
                return Err(refused(words::SWITCHED, "the vault is switched already"));
            }
            remove_catalogue(raw.as_ref(), &c.catalogue).await.map_err(stop_error)?;
            forget(g).await
        }
        Some(_) => Err(refused(words::SWITCHED, "the vault is switched already")),
        None if elsewhere => {
            let named = root_names(raw.as_ref()).await.map_err(stop_error)?.unwrap_or_default();
            let own = config::load_root(db).await;
            // As a start asks: the root is the one of the vault this device
            // is bound to. The binding and the line it knows outlive a
            // change of the identity, and under another account they would
            // be read against the root of that account — whose catalogues
            // are none of this device's to take away (row 116 of §11).
            let place = match (own.is_empty(), config::load_binding(db).await) {
                (_, None) => return Err(refused(words::NOT_CLOUD, "this device is bound to no vault")),
                (true, Some(binding)) => binding.vault_id,
                (false, Some(_)) => own.clone(),
            };
            if named != place {
                return Err(AppError::other(SyncError::VaultMismatch));
            }
            // The line is read now, the origin of the vault of this device
            // with it: nothing of a vault it stands in the place of is
            // taken away, whether this device has looked at its vault or
            // not (`anew`, 14.13).
            let line = line_now(db, &raw, None).await.map_err(stop_error)?;
            for other in catalogues(raw.as_ref(), &[named.as_str(), own.as_str()], &line).await.map_err(stop_error)? {
                take_away(raw.as_ref(), &other).await.map_err(stop_error)?;
            }
            let _ = settings::delete(db, ELSEWHERE_KEY).await;
            Ok(())
        }
        None => Err(refused(words::NONE, "no re-creation of the vault runs on this device")),
    }
}

fn stop_error(stop: Stop) -> AppError {
    match stop {
        Stop::Error(e) => e,
        Stop::Pause(word, why) => refused(&format!("vault_{word}"), why),
    }
}

/// `of_old`: with no course here, what the vault this device is bound to says
/// of the vault it was made from ([`old::known`]) — not in the answer of a
/// pass, which tells the course of this device alone.
async fn status_of(db: &Pool<Sqlite>, c: Option<&Course>, of_old: bool) -> Option<MoveStatus> {
    let elsewhere = settings::get(db, ELSEWHERE_KEY).await.is_some();
    let ended = settings::get(db, ENDED_KEY).await;
    let unverified = settings::get(db, UNVERIFIED_KEY).await;
    // What a pass does here now; told only while the course is before its
    // switch, or a start checks the vault (no course yet).
    let step = settings::get(db, STEP_KEY).await;
    // The old vault of the vault this device is bound to, as the devices of
    // the account delete it on its day (RE-2).
    let known = match (c, of_old) {
        (None, true) => old::known(db).await,
        _ => None,
    };
    // Counted from the book as the carry writes, not from the row, which a
    // round writes only at its end: a pass cut off in its first round
    // showed «0 of 0» for as long as the next one ran (QA 2026-12-10, R4-2).
    let done = match c {
        Some(c) => carried_count(db).await.max(c.done),
        None => 0,
    };
    match c {
        Some(c) => Some(MoveStatus {
            stage: c.stage.clone(),
            step: step.filter(|_| c.stage == stage::MADE || c.stage == stage::CARRYING),
            done,
            // None known yet: 0, not the count itself, which a screen would
            // show as «N of about N» (row 228 of §11).
            total: if c.total == 0 { 0 } else { c.total.max(done) },
            // `not_verified` stays told until a check passes, also by the
            // passes between the daily tries (fifteenth review, L2-3).
            paused: match (c.paused.is_empty(), &unverified) {
                (false, _) => Some(c.paused.clone()),
                (true, Some(_)) if c.stage == stage::SWITCHED => Some(paused::NOT_VERIFIED.to_string()),
                (true, _) => None,
            },
            elsewhere: elsewhere || c.paused == paused::ELSEWHERE,
            delete_at: (c.delete_at > 0).then_some(c.delete_at),
            way_out: match c.paused.as_str() {
                paused::ESCROW_BEHIND => Some(way_out::RECOVERY_KEY_REISSUE.to_string()),
                paused::NOT_CONVERGING => Some(way_out::CANCEL.to_string()),
                // Not to a device that holds the secret the relays name
                // now: nothing is left to confirm (eleventh review, 7).
                paused::SUCCESSOR_CLOSED => match settings::get(db, CLOSED_HOLDER_KEY).await {
                    Some(_) => None,
                    None => Some(way_out::CONFIRM_DEVICE.to_string()),
                },
                // Before the switch a cancel is taken (eleventh review, 7).
                paused::NOT_HOLDER if c.stage == stage::MADE || c.stage == stage::CARRYING => {
                    Some(way_out::CANCEL.to_string())
                }
                paused::KEYS_LOST => Some(way_out::CANCEL.to_string()),
                _ => None,
            },
            ended: None,
            why: match c.paused.as_str() {
                paused::NOT_CONVERGING | paused::ESCROW_REFUSED => settings::get(db, WHY_KEY).await,
                paused::NOT_VERIFIED => unverified,
                "" if c.stage == stage::SWITCHED => unverified,
                _ => None,
            },
        }),
        // A start reads the vault: no course yet, and no button.
        None if step.as_deref() == Some(step::CHECKING) => Some(MoveStatus {
            stage: "none".into(),
            step,
            done: 0,
            total: 0,
            paused: None,
            elsewhere,
            delete_at: None,
            way_out: None,
            ended: None,
            why: None,
        }),
        None if ended.is_some() => Some(MoveStatus {
            stage: "ended".into(),
            step: None,
            done: 0,
            total: 0,
            paused: None,
            elsewhere,
            delete_at: None,
            way_out: None,
            ended,
            why: None,
        }),
        None if of_old && known.is_some() => known.as_ref().map(|known| old::status(known, elsewhere)),
        None if elsewhere => {
            Some(MoveStatus {
                stage: "none".into(),
                step: None,
                done: 0,
                total: 0,
                paused: None,
                elsewhere: true,
                delete_at: None,
                way_out: None,
                ended: None,
                why: None,
            })
        }
        None => None,
    }
}

/// The fields of the status the course gives (14.6): `move`, `old_left`,
/// `server_ready`.
pub(crate) async fn fill(db: &Pool<Sqlite>, status: &mut VaultStatus) {
    let course = load(db).await.ok().flatten();
    status.old_left = match course.as_ref() {
        Some(c) => c.stage == stage::SWITCHED || c.stage == stage::DELETING,
        None => old::known(db).await.is_some_and(|known| known.deleted_at == 0),
    };
    status.course = status_of(db, course.as_ref(), true).await;
    status.server_ready =
        settings::get(db, LAYOUT_KEY).await.and_then(|l| l.parse::<u32>().ok()).is_some_and(|l| l >= 2);
}

// ── In the app ──────────────────────────────────────────────────────────────

/// The course over the seams of the app.
pub(crate) async fn with_ground<R: Runtime, T>(
    app: &AppHandle<R>,
    run: impl for<'g> FnOnce(&'g Ground<'g>) -> Pin<Box<dyn Future<Output = CmdResult<T>> + Send + 'g>>,
) -> CmdResult<T> {
    let core = app.try_state::<Core>().ok_or_else(|| AppError::other("the data file is not open"))?;
    let signer = veydan_shell::seam::<dyn Signer, _, _>(app)
        .ok_or_else(|| refused(code::MESSENGER_STOPPED, "the messenger has not started yet"))?;
    let pq = veydan_shell::seam::<dyn PqAccount, _, _>(app);
    let sources = Sources { db: &core.db, signer: signer.as_ref(), pq: pq.as_deref() };
    if !config::on_cloud(&core.db).await {
        return Err(refused(words::NOT_CLOUD, "the vault is not on Veydan Cloud"));
    }
    let cfg = config::load_config(&core.db).await;
    // Signed only as the account the course names: the identity may be
    // replaced between two tries of one request (rows 116 and 132 of §11).
    let signs = signer.clone();
    let open = move |npub: &str| crate::sync::storage_of_account(&cfg, Some(signs.clone()), npub);
    let boxed = crate::account::boxed(app);
    let api = crate::client(app);
    let refresh = AppRefresh(app.clone());
    // The store of the escrows signs as the account of the course alone,
    // as its storage does.
    let hosts = veydan_shell::seam::<dyn VaultHosts, _, _>(app);
    let signs = signer.clone();
    let store = hosts.map(|hosts| {
        move |npub: &str| -> Box<dyn EscrowStore> {
            Box::new(HttpEscrowStore::of_account(hosts.clone(), signs.clone(), npub))
        }
    });
    let ground = Ground {
        sources: &sources,
        boxed: boxed.as_ref(),
        open: &open,
        halt: None,
        escrow: Some(api.as_ref()),
        store: store.as_ref().map(|store| store as &StoreOf<'_>),
        refresh: Some(&refresh),
    };
    run(&ground).await
}

/// After a step that changes the binding or the root, the cycle of sync
/// runs soon: the creator moves to the new vault the way every device does.
pub(crate) fn sync_soon(app: &AppHandle) {
    if app.try_state::<veydan_sync_host::SyncManager>().is_some() {
        veydan_sync_host::trigger_cycle(app, "vault-move");
    }
}

/// `cloud_vault_move_start`: the person's word to make the vault anew
/// (14.3, 14.8). The checks of step 0 answer in [`words`]; once begun (step
/// 1), the command answers with the status and the course goes on in the
/// background: the status (`move`, its `step` and `done`) tells where it
/// stands, and the screens hear it as it goes (`vault::EVENT_VAULT`).
#[tauri::command]
pub async fn cloud_vault_move_start(app: AppHandle) -> Result<VaultStatus, CloudError> {
    Box::pin(async move {
        let api = crate::client(&app);
        let usage = api.usage().await?;
        if let Some(core) = app.try_state::<Core>() {
            let _ = settings::set(&core.db, LAYOUT_KEY, &usage.layout.to_string()).await;
        }
        let server = Server::of(&usage);
        let known: Vec<String> = match app.try_state::<veydan_sync_host::SyncManager>() {
            Some(sync) => sync.registry().entities().into_iter().map(str::to_string).collect(),
            None => Vec::new(),
        };
        let is_known = move |entity: &str| known.iter().any(|k| k == entity);
        let begun = with_ground(&app, |g| Box::pin(async move { begin_course(g, &server, &is_known).await })).await;
        begun.map_err(to_cloud)?;
        // The carry is the background's: the passes of [`drive`], which
        // tell the screens as they go.
        drive_later(app.clone());
        match app.try_state::<Core>() {
            Some(core) => match vault::known_status(&core.db).await {
                Some(status) => Ok(status),
                None => vault::settle_app(&app).await,
            },
            None => vault::settle_app(&app).await,
        }
    })
    .await
}

/// `cloud_vault_move_cancel`: cancels the re-creation of this device before
/// its switch (the catalogue goes; the old vault was never touched), or,
/// with `elsewhere`, the one another device left in the root.
#[tauri::command]
pub async fn cloud_vault_move_cancel(app: AppHandle, elsewhere: Option<bool>) -> Result<VaultStatus, CloudError> {
    Box::pin(async move {
        let elsewhere = elsewhere.unwrap_or(false);
        // The word of a course that ended goes without the storage: off
        // Veydan Cloud the ground is refused (eighth review, 8).
        if let (false, Some(core)) = (elsewhere, app.try_state::<Core>()) {
            if dismiss_ended(&core.db).await.map_err(to_cloud)? {
                return dismissed_status(&core.db, vault::settle_app(&app).await).await;
            }
        }
        with_ground(&app, |g| Box::pin(async move { cancel(g, elsewhere).await })).await.map_err(to_cloud)?;
        vault::settle_app(&app).await
    })
    .await
}

/// `cloud_vault_old_build_gone`: the person's word that the device of
/// the older build — the one whose escrow of the twelve words names a
/// vault before this one (`escrow_old_build` of the status) — is updated
/// or gone. The sign goes from this device and, at the look that follows,
/// from the origin of the vault, and the course of a re-creation is asked
/// again: the old vault is deleted once nothing else holds it. An escrow
/// of the format of before read after that raises the sign again.
#[tauri::command]
pub async fn cloud_vault_old_build_gone(app: AppHandle) -> Result<VaultStatus, CloudError> {
    Box::pin(async move {
        let core = app
            .try_state::<Core>()
            .ok_or_else(|| CloudError::new(code::STORAGE, "the data file is not open"))?;
        // The word is of what this device knows, and is written now or
        // not taken ([`vault::say_old_build_gone`]).
        let status = vault::say_old_build_gone(&core.db, || vault::settle_app(&app)).await;
        drive_later(app.clone());
        status
    })
    .await
}

/// An error of the course in the words of the seams: a word of [`words`]
/// keeps its code.
fn to_cloud(e: AppError) -> CloudError {
    let text = e.to_string();
    match text.split_once(": ") {
        Some((word, rest)) if word.starts_with("vault_") && !word.contains(' ') => CloudError::new(word, rest),
        _ => crate::restore::app_error(e),
    }
}

/// How often the course goes on, and how often the tail of a switched one
/// runs.
const RETRY: Duration = Duration::from_secs(3600);
const DAY: u64 = 24 * 3600;

/// The pass after one that left a course waiting for the network: its card
/// says it goes on once the connection is back (`cloud_vault_paused_offline`),
/// and the hour of [`RETRY`] kept a carry cut off by the network standing
/// that long (the QA of rc.3, 2026-12-11).
const OFFLINE_RETRY: Duration = Duration::from_secs(60);

/// How long [`watch`] sleeps until its next pass: a minute while a course
/// here, a re-creation or a start anew, waits for the network; the hour
/// otherwise.
pub(crate) async fn next_pass(db: &Pool<Sqlite>) -> Duration {
    let here = load(db).await.ok().flatten().is_some_and(|c| c.paused == paused::OFFLINE);
    if here || crate::anew::waits_for_network(db).await {
        OFFLINE_RETRY
    } else {
        RETRY
    }
}

fn drive_later(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        drive(&app).await;
    });
}

/// A cycle of sync and a call of the course now: the secret or the
/// standing of the device changed (`PqAccount::changes`, fourth review).
pub(crate) fn drive_now(app: AppHandle) {
    sync_soon(&app);
    drive_later(app);
}

/// One call of [`advance`] over the app, when there is a course. `false`:
/// the course could not be asked (the messenger has not started yet).
async fn drive(app: &AppHandle) -> bool {
    // A vault started anew goes on by the same passes (`anew`, 14.13).
    crate::anew::drive(app).await;
    let Some(core) = app.try_state::<Core>() else {
        return true;
    };
    if load(&core.db).await.ok().flatten().is_none() {
        // The old vault of a re-creation another device made: told, and
        // deleted on its day when its maker is gone (RE-2).
        match with_ground(app, |g| Box::pin(take_over(g))).await {
            Ok(true) => {}
            Ok(false) => return true,
            Err(e) => {
                if !e.to_string().contains(words::NOT_CLOUD) {
                    eprintln!("cloud: the old vault of the vault made anew was not read: {e}");
                }
                return true;
            }
        }
    }
    let boxed = crate::account::boxed(app);
    if let Ok(true) = end_if_left_in_lane(&core.db, boxed.as_ref()).await {
        let _ = vault::settle_app(app).await;
        return true;
    }
    match with_ground(app, |g| Box::pin(advance(g))).await {
        Ok(_) => {
            sync_soon(app);
            let _ = vault::settle_app(app).await;
            true
        }
        Err(e) => {
            eprintln!("cloud: the re-creation of the vault did not go on: {e}");
            false
        }
    }
}

/// [`drive`] after an event of the lock, tried again while the messenger
/// comes up behind a lock that has just opened. `again`: once more after a
/// pass that asked the course — the messenger hears a reset of the lock
/// too and drops the identity only then.
fn drive_trying(app: AppHandle, again: bool) {
    tauri::async_runtime::spawn(async move {
        for attempt in 0..LOCK_TRIES {
            if drive(&app).await && !(again && attempt == 0) {
                return;
            }
            if attempt + 1 < LOCK_TRIES {
                tokio::time::sleep(LOCK_PAUSE).await;
            }
        }
    });
}

const LOCK_TRIES: u32 = 3;
const LOCK_PAUSE: Duration = Duration::from_secs(20);

/// The course goes on at every start of the app and every hour: after the
/// switch the course itself counts the day of its tail and the day of the
/// deletion, and wraps the vault made anew under a new generation of the
/// secret within the hour (third review, D5). Called in the setup of the
/// module.
pub fn watch(app: AppHandle) {
    // A binding that changed (a leave, a join, another vault made) is told
    // to the course at once, not an hour later: a course of a vault this
    // device no longer syncs ends `left` (fifteenth review, L2-1). The
    // signer that changed comes the same way, through the messenger's
    // word of a change (`PqAccount::changes`, `drive_now`).
    let on_binding = app.clone();
    config::on_binding_changed(Arc::new(move || drive_later(on_binding.clone())));
    // The lock: a course paused `locked` goes on when it opens, and a
    // reset of the lock drops the identity with no word of the messenger
    // (`drop_identity`) — the course is asked whose it is at once and
    // waits for the key as `no_identity` (rows 116 and 117 of §11).
    if let Some(lock) = app.try_state::<veydan_lock::Lock>() {
        use tokio::sync::broadcast::error::RecvError;
        let mut events = lock.subscribe();
        let on_lock = app.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(veydan_lock::Event::Locked) => {}
                    Ok(veydan_lock::Event::Unlocked | veydan_lock::Event::Changed) => {
                        drive_trying(on_lock.clone(), false)
                    }
                    // Events lost on the way may have held a reset.
                    Ok(veydan_lock::Event::Reset) | Err(RecvError::Lagged(_)) => drive_trying(on_lock.clone(), true),
                    Err(RecvError::Closed) => return,
                }
            }
        });
    }
    tauri::async_runtime::spawn(async move {
        // A pass cut off when the app went down runs no more: its step is
        // not told.
        if let Some(core) = app.try_state::<Core>() {
            clear_step(&core.db).await;
        }
        // The messenger and the lock come up first.
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            drive(&app).await;
            let pause = match app.try_state::<Core>() {
                Some(core) => next_pass(&core.db).await,
                None => RETRY,
            };
            tokio::time::sleep(pause).await;
        }
    });
}

#[cfg(test)]
#[path = "recreate_tests.rs"]
pub(crate) mod tests;
