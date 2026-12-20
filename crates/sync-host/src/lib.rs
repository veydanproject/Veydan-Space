// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The sync of a product: entities replicated through an E2E-encrypted vault
//! that lives in a plain folder, an S3 bucket or a WebDAV collection.
//!
//! - `registry` — what the modules sync and the order the product gives
//! - `rows`     — table rows as sync entities (LWW), for every registered table
//! - `join`     — binding to a vault; the vault's key row of the lock
//! - `config`   — settings + storage adapter factory
//! - `state`    — persistence of log positions and per-row state
//! - `gc`       — blob garbage collection
//! - `edits`    — a local edit starts a cycle soon; so does the app going to the background or coming back
//! - `switch`   — another account on the device: its vault of Veydan Cloud in place of the one before
//! - `commands` — the `sync_*` commands; the shell routes them
//!
//! The crate knows no table of a module: the modules register their
//! entities in the [`Registry`], the system entities — the key row of the
//! lock and the shared settings — are registered here. Nothing runs unless
//! `sync_enabled` is "1" and a vault was joined.

#[cfg(test)]
mod command_futures;
pub mod commands;
pub mod config;
mod cycle;
mod debug;
pub mod edits;
mod fs_hash;
pub mod devices;
pub mod gc;
pub mod join;
mod registry;
pub mod rows;
pub mod state;
pub mod switch;
mod system;

pub use config::{check_install_marker, SyncConfig};
pub use cycle::{
    blob_gone, blob_quarantined, collect, cycle, open_engine, prepare, push_error, push_own,
    reconcile_own_log, run_cycle, start, status, trigger_cycle, vault_active, Gathered, Pending, Ran,
    PushFailed, Saves, StorageDevice, SyncStatus,
};
pub use devices::{DeviceKey, PqSource, PqStanding};
pub use debug::{debug_on, trace, trace_skip, SyncDebugEntry, SyncDebugState};
pub use fs_hash::HashCache;
pub use registry::{
    AfterApply, AfterRow, Applied, BeforeUpsert, Collected, Commit, ConflictInfo, Conflicts, Cycle,
    Delete, Deletion, Forgot, Handler, Hooks, LeaseInfo, Leases, LinkSpec, Moved, OnDelete, Part,
    Plan, PublishNew, Ref, Registry, Sanitize, StatusParts, Step, Table, TableSpec, Twin, Upsert,
};
pub use rows::EVENT_CHANGED;
pub use system::{LABEL_ENTITY, SETTING_ENTITY, VAULT_KEY_ENTITY};

use serde::Serialize;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};
use veydan_core::Schema;
use veydan_sync::CancelFlag;

pub const EVENT_STATUS: &str = "sync://status";
pub const EVENT_PROGRESS: &str = "sync://progress";
pub const EVENT_DEBUG: &str = "sync://debug";
/// Why a cycle waits while the update the network asks for stands in place
/// of the app ([`SyncManager::stand_still`]).
pub const STILL_FOR_UPDATE: &str = "update_required";

/// The sync loop's own tables (unused while sync is disabled).
pub const SCHEMA: Schema = Schema {
    module: "sync",
    steps: &[
        concat!(
            // Last verified position in each peer device's log.
            "CREATE TABLE sync_peers (
            device_id TEXT PRIMARY KEY NOT NULL,
            seq       INTEGER NOT NULL DEFAULT 0,
            head_hash TEXT NOT NULL DEFAULT ''
        );",
            // Per-row sync position for table entities (profiles, proxies, ...).
            "CREATE TABLE sync_row_state (
            entity_type TEXT NOT NULL,
            entity_id   TEXT NOT NULL,
            head_hlc    TEXT NOT NULL DEFAULT '',
            synced_hash TEXT NOT NULL DEFAULT '',
            deleted     INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (entity_type, entity_id)
        );",
            // Unreferenced vault blobs and when they were first seen; deleted after a grace period.
            "CREATE TABLE sync_gc_candidates (
            blob       TEXT PRIMARY KEY NOT NULL,
            first_seen INTEGER NOT NULL
        );",
        ),
        // What the device last synced of each row with the vault it left last:
        // a join of that vault again tells an edit made here since (`join::leave`).
        "CREATE TABLE sync_left_row_state (
            vault_id    TEXT NOT NULL,
            entity_type TEXT NOT NULL,
            entity_id   TEXT NOT NULL,
            synced_hash TEXT NOT NULL DEFAULT '',
            deleted     INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (entity_type, entity_id)
        );",
    ],
};

/// The states the setups of the modules put in place, without the app: what
/// the hooks and handlers of a test reach.
pub trait States: Send + Sync {
    fn state(&self, ty: TypeId) -> Option<&(dyn Any + Send + Sync)>;
}

/// Where hooks and handlers find the states of the modules: the running app,
/// or the states a test made without it. Events go to the app only.
#[derive(Clone, Copy)]
pub enum Host<'a> {
    App(&'a AppHandle),
    States(&'a dyn States),
}

impl<'a> Host<'a> {
    pub fn state<T: Send + Sync + 'static>(&self) -> Option<&'a T> {
        match *self {
            Host::App(app) => app.try_state::<T>().map(|s| s.inner()),
            Host::States(states) => states.state(TypeId::of::<T>())?.downcast_ref(),
        }
    }

    pub fn app(&self) -> Option<&'a AppHandle> {
        match *self {
            Host::App(app) => Some(app),
            Host::States(_) => None,
        }
    }

    pub fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) {
        if let Host::App(app) = self {
            let _ = app.emit(event, payload);
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncProgress {
    pub phase: String,
    pub percent: u32,
    pub current: u32,
    pub total: u32,
    pub detail: String,
}

pub fn emit_progress(
    app: &AppHandle,
    phase: &str,
    percent: u32,
    current: u32,
    total: u32,
    detail: &str,
) {
    let _ = app.emit(
        EVENT_PROGRESS,
        SyncProgress {
            phase: phase.to_string(),
            percent: percent.min(100),
            current,
            total,
            detail: detail.to_string(),
        },
    );
}

pub fn progress_pct(lo: u32, hi: u32, current: u32, total: u32) -> u32 {
    if total == 0 || hi <= lo {
        return lo;
    }
    lo + (hi - lo).saturating_mul(current) / total
}

/// Guards against overlapping cycles (manual + scheduled). Holds what the
/// modules of the product registered.
pub struct SyncManager {
    running: AtomicBool,
    /// File hashes keyed by path, valid while mtime and size match.
    pub file_hashes: HashCache,
    /// Cancel flags of large-file transfers in flight, keyed by `note_id/name`.
    transfers: Mutex<HashMap<String, CancelFlag>>,
    debug: debug::Debug,
    /// Scheduler already reported "already running" for the current overlap.
    sched_skip: AtomicBool,
    /// The checks of the start (install marker, labels, registry) went through;
    /// a cycle before that would publish with a registry the data file has not
    /// been reconciled with (audit KA2-09).
    ready: AtomicBool,
    /// Why the cycles wait for the backend (the messenger behind `cloud`
    /// not up), as last told to the journal.
    waiting: Mutex<Option<String>>,
    /// A cycle was asked for while they waited: the scheduler runs it as
    /// soon as they no longer do, not an interval later.
    held: AtomicBool,
    /// The network asks this build to update and its screen stands in place
    /// of the app (`veydan_shell::required`): no cycle goes out, and the
    /// transfers in flight are cancelled.
    still: AtomicBool,
    /// Wakes a cycle that runs when the app comes to stand still
    /// ([`SyncManager::stood_still`]).
    stilled: tokio::sync::Notify,
    /// What the card of this device says, as the product tells it
    /// ([`SyncManager::set_pq_source`]); none writes no card.
    pq: std::sync::RwLock<Option<devices::Source>>,
    /// The person asked for the status of sync: the next list of devices
    /// reads the names and cards again on a storage that tells no times.
    devices_asked: AtomicBool,
    /// How the last cycle ended, for the pause of the scheduler
    /// (`cycle::due_by`).
    pace: cycle::Pace,
    registry: Registry,
}

impl SyncManager {
    pub fn new(registry: Registry) -> Self {
        Self {
            running: AtomicBool::new(false),
            file_hashes: HashCache::default(),
            transfers: Mutex::new(HashMap::new()),
            debug: debug::Debug::default(),
            sched_skip: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            waiting: Mutex::new(None),
            held: AtomicBool::new(false),
            still: AtomicBool::new(false),
            stilled: tokio::sync::Notify::new(),
            pq: std::sync::RwLock::new(None),
            devices_asked: AtomicBool::new(false),
            pace: cycle::Pace::default(),
            registry,
        }
    }

    /// How the card of this device learns the post-quantum standing of the
    /// account and the build (`devices`): set by the shell, which asks the
    /// seam of the messenger. A later call replaces it.
    pub fn set_pq_source(&self, source: std::sync::Arc<dyn PqSource>) {
        *self.pq.write().unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    /// The person asked for the status of sync (`sync_status`).
    pub fn ask_devices(&self) {
        self.devices_asked.store(true, Ordering::SeqCst);
    }

    pub(crate) fn take_devices_asked(&self) -> bool {
        self.devices_asked.swap(false, Ordering::SeqCst)
    }

    pub(crate) fn pq_source(&self) -> Option<devices::Source> {
        self.pq.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Stand still while the update the network asks for is in place of the
    /// app (`on`), or go on: a cycle asked for waits
    /// ([`STILL_FOR_UPDATE`]) and is held, a transfer in flight is
    /// cancelled.
    pub fn stand_still(&self, on: bool) {
        self.still.store(on, Ordering::SeqCst);
        if on {
            self.stilled.notify_waiters();
            let transfers = self.transfers.lock().unwrap_or_else(|e| e.into_inner());
            for flag in transfers.values() {
                flag.cancel();
            }
        }
    }

    /// [`SyncManager::stand_still`].
    pub fn stands_still(&self) -> bool {
        self.still.load(Ordering::SeqCst)
    }

    /// Resolves once the app stands still (at once if it does): what a
    /// running cycle races its pull against.
    pub(crate) async fn stood_still(&self) {
        let woken = self.stilled.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        if self.stands_still() {
            return;
        }
        woken.await;
    }

    /// The cycle stops here when the app stands still: a step boundary
    /// where nothing of the cycle is half written.
    pub(crate) fn halt(&self) -> veydan_core::CmdResult<()> {
        if self.stands_still() {
            return Err(veydan_core::AppError::other(STILL_FOR_UPDATE));
        }
        Ok(())
    }

    /// The start checks went through: cycles may run.
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    /// Called once the start checks of the data file passed.
    pub fn mark_ready(&self) {
        self.ready.store(true, Ordering::SeqCst);
    }

    /// Note why a cycle asked for now waits (`None`: it does not); a cycle
    /// that waits is held. Returns the line for the journal when the reason
    /// changed: each reason is told once, not on every tick.
    pub(crate) fn note_waiting(&self, why: Option<&str>) -> Option<String> {
        if why.is_some() {
            self.held.store(true, Ordering::SeqCst);
        }
        let mut told = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        if told.as_deref() == why {
            return None;
        }
        let line = match why {
            Some(why) => format!("waiting: {why}"),
            None => "no longer waiting".to_string(),
        };
        *told = why.map(str::to_string);
        Some(line)
    }

    /// A cycle was held while the cycles waited.
    pub(crate) fn is_held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// The held cycle runs.
    pub(crate) fn release_held(&self) {
        self.held.store(false, Ordering::SeqCst);
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// A cycle runs, or the slot is held by `pause`.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Register a transfer; the returned flag is what the UI can cancel.
    pub fn begin_transfer(&self, key: &str) -> CancelFlag {
        let flag = CancelFlag::default();
        self.transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), flag.clone());
        flag
    }

    pub fn end_transfer(&self, key: &str) {
        self.transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }

    /// Ask a running transfer to stop; returns whether one was in flight.
    pub fn cancel_transfer(&self, key: &str) -> bool {
        match self
            .transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
        {
            Some(flag) => {
                flag.cancel();
                true
            }
            None => false,
        }
    }

    /// Hold the cycle slot so a bulk data rewrite cannot interleave with a sync.
    /// Waits up to `max_wait` for a running cycle to finish.
    pub async fn pause(&self, max_wait: std::time::Duration) -> Option<RunningGuard<'_>> {
        let deadline = std::time::Instant::now() + max_wait;
        loop {
            if !self.running.swap(true, Ordering::SeqCst) {
                return Some(RunningGuard(&self.running));
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
}

pub struct RunningGuard<'a>(&'a AtomicBool);
impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}
