// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The lock of the app and the key of the vault it guards.
//!
//! One random key — the vault key — encrypts what is kept behind the lock:
//! the fields of passwords and the values of the secret boxes. The only row
//! of `password_vault` holds the key wrapped by the PIN or password of the
//! lock (by a built-in secret while there is none) and, optionally, by a
//! recovery code, and next to the wrap the parameters of the lock: hash, kind,
//! hint. The row is synced, so devices that share a sync vault share the
//! lock; nothing of the lock is kept anywhere else.
//!
//! The crate knows neither Tauri nor the core. It is handed the pool of the
//! data file, gives its schema steps to whoever opens the file, and tells
//! what happens through a stream of [`Event`]s.

mod attempts;
mod crypto;
mod error;
mod legacy;
mod recovery;
mod secrets;
mod session;
mod state;
mod vault;

pub use attempts::Clock;
pub use crypto::SecretKey;
pub use error::{Error, Result};
pub use secrets::{BoxFailure, SecretBox, ERR_KEY_CHANGED, ERR_REPLACED_WAITS};
pub use vault::{
    decrypt_field, encrypt_field, key_id, key_id_in, key_row_is, recovery_wrap, store_lock_meta,
    synced_lock, LockMeta, SyncedLock, DEFAULT_SECRET, ERR_JOIN_OWN_LOCK, ERR_NOTHING_WAITS,
    ERR_NOT_CONFIRMED, ERR_NOT_MISMATCH, ERR_NO_VAULT, GIVE_UP_WORD, ROW_ID,
};

use argon2::password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier};
use argon2::Argon2;
use attempts::{Attempts, Scope};
use serde::Serialize;
use session::Session;
use sqlx::{Pool, Sqlite, SqliteConnection};
use state::VaultState;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use tokio::sync::broadcast;

/// The schema of the lock's tables, step by step: `steps[i]` takes the
/// schema from version i to i+1. Whoever opens the data file names them
/// under the module `lock`.
pub const SCHEMA_STEPS: &[&str] = &[
    // `recovery_*` is the second wrap of the vault key, under the recovery
    // code. The lock hash travels with the wrap it matches, so peers never see
    // one without the other.
    "CREATE TABLE password_vault (
            id                   TEXT PRIMARY KEY NOT NULL,
            vault_id             TEXT NOT NULL,
            crypto_version       INTEGER NOT NULL DEFAULT 1,
            kdf_algorithm        TEXT NOT NULL DEFAULT 'argon2id',
            kdf_salt             TEXT NOT NULL,
            kdf_memory           INTEGER NOT NULL,
            kdf_iterations       INTEGER NOT NULL,
            kdf_parallelism      INTEGER NOT NULL,
            wrapped_key          TEXT NOT NULL,
            created_at           TEXT NOT NULL,
            updated_at           TEXT NOT NULL,
            recovery_salt        TEXT,
            recovery_wrapped_key TEXT,
            lock_hash            TEXT,
            lock_kind            TEXT,
            lock_hint            TEXT
        )",
    // The values of the secret boxes, under the vault key. Local to the device.
    "CREATE TABLE lock_secrets (
            box   TEXT NOT NULL,
            key   TEXT NOT NULL,
            value TEXT NOT NULL,
            PRIMARY KEY (box, key)
        )",
    // What the second wrap is made from: 1 a code of 24 chars, 2 the
    // Recovery Key of 12 words (platform-spec 8.1). Synced with the wrap; a
    // row from a client without the column keeps the default.
    "ALTER TABLE password_vault ADD COLUMN recovery_version INTEGER NOT NULL DEFAULT 1",
    // The lock's own bookkeeping on this device: the generation of the
    // replaced keys (`vault_replaced_gen`). Local, never synced, no setting
    // of the app.
    "CREATE TABLE lock_state (
            key   TEXT PRIMARY KEY NOT NULL,
            value INTEGER NOT NULL
        )",
    // Who holds the recovery of the row: 0 the lock itself (or nobody says:
    // every row made before the column), 1 the Recovery Key of the account
    // — the lock then issues no words of its own (platform-spec 8.1).
    // Synced with the row; a row from a client without the column keeps
    // the value this device has.
    "ALTER TABLE password_vault ADD COLUMN recovery_holder INTEGER NOT NULL DEFAULT 0",
];

/// A table as sync carries it: the entity type, the table and its key, the
/// columns of the payload.
pub struct SyncTable {
    pub entity: &'static str,
    pub table: &'static str,
    pub pk: &'static str,
    pub columns: &'static [&'static str],
}

/// The key row as a sync entity. Part of the frozen vault format: the
/// columns are those 4.0.7 publishes and reads, plus `recovery_version`
/// and `recovery_holder` (platform-spec 8.1, 9.5: a column with a default
/// may be added).
pub const SYNC_TABLE: SyncTable = SyncTable {
    entity: "password_vault",
    table: "password_vault",
    pk: "id",
    columns: &[
        "vault_id",
        "crypto_version",
        "kdf_algorithm",
        "kdf_salt",
        "kdf_memory",
        "kdf_iterations",
        "kdf_parallelism",
        "wrapped_key",
        "recovery_salt",
        "recovery_wrapped_key",
        "recovery_version",
        "recovery_holder",
        "lock_hash",
        "lock_kind",
        "lock_hint",
        "created_at",
        "updated_at",
    ],
};

const KIND_PIN: &str = "pin";
const KIND_PASSWORD: &str = "password";
const MIN_SECRET_LEN: usize = 4;
/// Minutes of inactivity before the lock closes, until the shell says otherwise.
pub const DEFAULT_TIMEOUT_MIN: u32 = 5;

/// The secret given is not the lock's (`unlock`, `verify`): the text of
/// `Error::Other` the commands had before, kept for the screens. Callers
/// ask [`Error::is_wrong_secret`] rather than compare the text.
pub const ERR_WRONG: &str = "Wrong password";
/// `current` of [`Lock::set`] is not the secret in force; see [`ERR_WRONG`].
pub const ERR_CURRENT: &str = "Current password is incorrect";
const ERR_NOT_TAKEN_OVER: &str =
    "The lock of an earlier version could not be read; restart the app";
/// `recover` on a row whose second wrap is the Recovery Key: that key is
/// kept, so the path is [`Lock::recover_keep`] (platform-spec 8.1).
pub const ERR_RECOVERY_V2: &str = "recovery key v2: use recover_keep";
/// `recovery_regenerate` on a row of version 2: a new Recovery Key goes
/// through the reissue flow of the module `cloud`, or the escrow and the
/// shares would silently die (cloud-recovery.md §3).
pub const ERR_REGENERATE_V2: &str = "recovery key v2: reissue it with recovery_prepare_v2 and recovery_store_v2";

/// The second wrap is made from a 24-char code.
pub const RECOVERY_VERSION_CODE: u8 = recovery::VERSION_CODE;
/// The second wrap is made from the Recovery Key of 12 words.
pub const RECOVERY_VERSION_WORDS: u8 = recovery::VERSION_WORDS;
/// The entropy of a Recovery Key.
pub const RK_LEN: usize = recovery::RK_LEN;

/// What the caller of [`Lock::reset`] removes in its transaction: its own
/// rows under the old key. They go together with the key or not at all.
pub type ResetFuture<'c> = KeyFuture<'c, ()>;

/// The work a module does on the lock's behalf over a connection the lock
/// lends it for `'c`.
pub type KeyFuture<'c, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'c>>;

/// What a module keeps encrypted under the vault key in tables of its own,
/// beside the secret boxes the lock keeps itself. The lock asks it before a
/// key is given up and when what an older key encrypted moves to the open
/// one; it never reads those tables.
#[derive(Clone, Copy)]
pub struct KeyUser {
    /// Whether anything is kept under the key with this vault id.
    pub holds: for<'c> fn(&'c mut SqliteConnection, &'c str) -> KeyFuture<'c, bool>,
    /// Encrypt with `to` what is kept under `from`, in the lock's
    /// transaction. False when something could not be read and stays under
    /// the old key: the lock keeps that key for a later attempt.
    pub rekey: for<'c> fn(&'c mut SqliteConnection, Rekey<'c>) -> KeyFuture<'c, bool>,
}

/// An older key and the key in use, each with its vault id.
#[derive(Clone, Copy)]
pub struct Rekey<'a> {
    pub from: &'a SecretKey,
    pub from_id: &'a str,
    pub to: &'a SecretKey,
    pub to_id: &'a str,
}

/// What happened to the lock. The shell turns these into events of the UI;
/// modules subscribe to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The session closed: by the user, by the timeout, or because a synced
    /// row changed the lock.
    Locked,
    /// The session opened, or the lock was set, changed or taken off.
    Unlocked,
    /// The key row or what is under the key changed: a synced row arrived,
    /// or replaced keys opened.
    Changed,
    /// The key was replaced by a new one: what the old one encrypted, the
    /// secret boxes among it, is gone — but for what a reset in a mismatch
    /// carried to the new key ([`Lock::reset`]).
    Reset,
}

/// The lock as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LockStatus {
    pub enabled: bool,
    pub locked: bool,
    pub timeout_min: u32,
    /// `none` | `ok` | `mismatch`
    pub vault: String,
    /// `pin` | `password`
    pub kind: String,
    pub hint: Option<String>,
    pub has_recovery: bool,
    /// What the second wrap is made from: `1` a code of 24 chars, `2` the
    /// Recovery Key of 12 words; `None` without a second wrap. The screen of
    /// the lock labels its field by it (platform-spec 8.1).
    pub recovery_version: Option<u8>,
    /// The recovery of the lock is held by the Recovery Key of the account
    /// (`recovery_holder` of the key row, platform-spec 8.1): the account
    /// has one set of words, the Cloud's, and the lock issues none of its
    /// own — [`Lock::set`] hands out no words, [`Lock::recovery_regenerate`]
    /// is refused with [`Error::RecoveryHeld`]. With `has_recovery` false
    /// the second wrap is not written yet: the module `cloud` of a device
    /// that holds the key writes it, and until then no words open the
    /// lock. False in a product whose account has no such key.
    pub recovery_held: bool,
    /// This device keeps something nothing open now reads and a key of it
    /// may still open ([`Lock::secrets_unread`]): a replaced key waits for
    /// its secret with a value of the boxes or an entry of a module under
    /// it, or the lock does not open the key of the row (`vault`:
    /// `mismatch`) and the boxes hold values. A reset would delete it
    /// unread and is refused ([`Error::SecretsUnread`]), so the screen does
    /// not offer one. False behind an ordinarily closed lock with no
    /// replaced key: the lock's own secret reads everything then.
    pub secrets_unread: bool,
    /// The vault holds something a newer app wrote and this build does not
    /// read: the key row, the list of replaced keys or one of them, a
    /// value of the boxes. A reset and giving up what waits are refused
    /// with [`Error::RowUnsupported`]; the screen says to update the app
    /// instead of offering them. False when the data file does not answer.
    pub unsupported: bool,
    /// A reset would go and carry to its new key what a replaced key the
    /// session holds reads — the values of the boxes, the entries of the
    /// modules ([`Lock::reset`] in a true mismatch). True only with
    /// `vault`: `mismatch`; the screen offers the reset by it though
    /// `secrets_unread` is true. Told without the secret of the lock:
    /// false is no refusal, the reset finds a key only that secret opens.
    /// Always false with `unsupported`: that reset is refused.
    pub reset_carries: bool,
    /// The boxes of the lock (`messenger`, `communities`, `cloud`,
    /// `recovery_shares`) that hold a value giving up what is closed would
    /// delete ([`Lock::give_up_unread`]): no key this session holds reads
    /// it. The screen names what the modules of these boxes lose, switched
    /// on or off. Empty behind a closed lock and while the vault is open
    /// and no replaced key waits; empty too when the data file does not
    /// answer.
    pub give_up_boxes: Vec<String>,
    /// A reset or a give-up here would ask the person's word that the
    /// recovery key of the row is not to be had ([`Error::RecoveryUnused`]):
    /// `vault` is `mismatch`, the row has a recovery key, and the session
    /// does not hold the key of the row — the rule they ask it by. A reset
    /// that carries the key of the row loses nothing under it and asks
    /// nothing, so the screen shows the question only while this is true.
    /// False when the data file does not answer.
    pub asks_recovery: bool,
}

/// The wrap of version 2 of the vault key under a Recovery Key the module
/// `cloud` drew, prepared in memory by [`Lock::recovery_prepare_v2`] and
/// written by [`Lock::recovery_store_v2`] (platform-spec 8.1).
pub struct RecoveryPreparedV2 {
    /// The key row the wrap belongs to.
    vault_id: String,
    prepared: vault::RecoveryPrepared,
}

impl RecoveryPreparedV2 {
    /// The 12 words of the Recovery Key the wrap was made under.
    pub fn words(&self) -> &str {
        &self.prepared.code
    }

    /// The key row the wrap is for.
    pub fn vault_id(&self) -> &str {
        &self.vault_id
    }
}

impl RecoveryPreparedV2 {
    /// The wrap without the words it was made under: what a reissue keeps
    /// between its steps and writes with [`Lock::recovery_store_wrap_v2`].
    pub fn wrap(&self) -> RecoveryWrapV2 {
        let (vault_id, salt_b64, wrapped) = self.prepared.parts();
        RecoveryWrapV2 {
            vault_id: vault_id.to_string(),
            salt_b64: salt_b64.to_string(),
            wrapped: wrapped.to_string(),
        }
    }
}

/// The wrap of version 2 of the vault key under a Recovery Key, as the key
/// row stores it and nothing more: the row it is for, the salt, the key
/// wrapped. It holds no words and opens nothing without them, so the
/// module `cloud` may keep it through a restart between the two steps of
/// a reissue (platform-spec 8.1).
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecoveryWrapV2 {
    /// The key row the wrap belongs to.
    pub vault_id: String,
    pub salt_b64: String,
    pub wrapped: String,
}

impl std::fmt::Debug for RecoveryWrapV2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryWrapV2")
            .field("vault_id", &self.vault_id)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RecoveryPreparedV2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryPreparedV2")
            .field("vault_id", &self.vault_id)
            .finish_non_exhaustive()
    }
}

/// The lock of the app: the key row in the data file, the key in memory,
/// the open session.
pub struct Lock {
    db: Pool<Sqlite>,
    vault: VaultState,
    session: Session,
    /// Wrong secrets in a row, kept in the data file, and the wait they cost.
    attempts: Attempts,
    timeout_min: AtomicU32,
    /// The lock an earlier build kept in its settings, until the key row
    /// names a lock or none.
    legacy: Mutex<Option<LockMeta>>,
    /// [`Lock::upgrade`] failed: the lock stays closed for this run.
    not_taken_over: AtomicBool,
    events: broadcast::Sender<Event>,
    /// What the modules keep under the key.
    key_users: Vec<KeyUser>,
    /// Moves what a replaced key encrypted to the key in use; false for a
    /// lock made [`Lock::without_adoption`].
    adopts: bool,
    /// Points where a test holds an operation to run another one in
    /// between (`testing::Pause`).
    #[cfg(test)]
    pauses: Mutex<std::collections::HashMap<&'static str, std::sync::Arc<testing::Pause>>>,
}

pub(crate) fn hash_password(password: &str) -> Result<String> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(Error::other)
}

pub(crate) fn verify_hash(password: &str, phc: &str) -> bool {
    PasswordHash::new(phc)
        .map(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
        .unwrap_or(false)
}

fn parse_kind(kind: Option<String>) -> Result<String> {
    match kind.as_deref() {
        None | Some(KIND_PASSWORD) => Ok(KIND_PASSWORD.into()),
        Some(KIND_PIN) => Ok(KIND_PIN.into()),
        Some(_) => Err(Error::other("Unknown lock kind")),
    }
}

fn clean_hint(hint: Option<String>) -> Option<String> {
    hint.map(|h| h.trim().to_string()).filter(|h| !h.is_empty())
}

/// Trimmed secret that satisfies the rules for its kind.
fn validate_secret(kind: &str, secret: &str) -> Result<String> {
    let secret = secret.trim().to_string();
    if secret.chars().count() < MIN_SECRET_LEN {
        return Err(Error::other("Must be at least 4 characters"));
    }
    if kind == KIND_PIN && !secret.chars().all(|c| c.is_ascii_digit()) {
        return Err(Error::other("PIN must contain only digits"));
    }
    Ok(secret)
}

impl Lock {
    /// The lock of the data file behind `db`. Nothing is read yet: a start
    /// calls [`Lock::upgrade`], then [`Lock::open_default`].
    pub fn new(db: Pool<Sqlite>) -> Self {
        Self::with_key_users(db, Vec::new())
    }

    /// The lock of a product whose modules keep `key_users` under the key.
    /// They are known before anything opens: a key the lock gives up or
    /// moves away from must not hold what a module it does not know kept.
    pub fn with_key_users(db: Pool<Sqlite>, key_users: Vec<KeyUser>) -> Self {
        Self::made(db, key_users, true)
    }

    /// The lock of a process over the data file of a product that is not
    /// the product (the share extension): it opens the vault and the boxes
    /// as the product does, and never moves what a replaced key encrypted
    /// to the key in use, nor gives a replaced key up — it does not know
    /// what the modules of the product keep under the key, which would be
    /// left under a key given up. A value under a replaced key reads as
    /// [`BoxFailure::Store`] here until the product moved it.
    pub fn without_adoption(db: Pool<Sqlite>) -> Self {
        Self::made(db, Vec::new(), false)
    }

    fn made(db: Pool<Sqlite>, key_users: Vec<KeyUser>, adopts: bool) -> Self {
        Self {
            db,
            vault: VaultState::default(),
            session: Session::default(),
            attempts: Attempts::default(),
            timeout_min: AtomicU32::new(DEFAULT_TIMEOUT_MIN),
            legacy: Mutex::new(None),
            not_taken_over: AtomicBool::new(false),
            events: broadcast::channel(16).0,
            key_users,
            adopts,
            #[cfg(test)]
            pauses: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// The same lock with `clock` as the wall clock of its limit of wrong
    /// secrets (seconds since the Unix epoch). A product never names one:
    /// the clock is the system's. A test does, to pass a wait without
    /// waiting.
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.attempts = Attempts::with_clock(clock);
        self
    }

    /// The print of the lock in force for the count of its wrong secrets
    /// ([`attempts::lock_print`]); none without a key row, or when it
    /// cannot be read.
    async fn lock_print(&self) -> Option<i64> {
        let row = vault::lock_of_row(&self.db).await.ok()??;
        Some(attempts::lock_print(&row.0, row.1.as_deref()))
    }

    /// Whether a secret of `scope` is looked at now ([`Error::Wait`] while
    /// the wait of the wrong ones before it runs). The count of the lock
    /// is first dropped when it was of another lock than the one in force.
    pub(crate) async fn admit(&self, scope: Scope) -> Result<()> {
        if scope == Scope::Lock {
            if let Some(print) = self.lock_print().await {
                self.attempts.only_of(&self.db, print).await?;
            }
        }
        self.attempts.admit(&self.db, scope).await
    }

    /// A wrong secret of `scope` came: it is counted with those before it
    /// ([`attempts`]). A count that could not be written is told and
    /// changes nothing of the answer.
    pub(crate) async fn wrong(&self, scope: Scope) {
        let mut counted = self.attempts.failed(&self.db, scope).await;
        if let (Ok(()), Scope::Lock, Some(print)) = (&counted, scope, self.lock_print().await) {
            counted = self.attempts.of_lock(&self.db, print).await;
        }
        if let Err(e) = counted {
            eprintln!("lock: a wrong secret was not counted: {e}");
        }
    }

    /// The right secret of `scope` came: the wrong ones before it are forgotten.
    pub(crate) async fn right(&self, scope: Scope) {
        if let Err(e) = self.attempts.forgive(&self.db, scope).await {
            eprintln!("lock: the wrong secrets before the right one were not forgotten: {e}");
        }
    }

    /// Wrong secrets of `scope` in a row, as the data file counts them
    /// for the lock in force.
    #[cfg(test)]
    pub(crate) async fn failures(&self, scope: Scope) -> u32 {
        if let (Scope::Lock, Some(print)) = (scope, self.lock_print().await) {
            self.attempts
                .only_of(&self.db, print)
                .await
                .expect("attempts");
        }
        self.attempts.failures(&self.db, scope).await
    }

    /// Holds the next pass through `point` until the test lets it go.
    #[cfg(test)]
    pub(crate) fn pause(&self, point: &'static str) -> std::sync::Arc<testing::Pause> {
        let pause = std::sync::Arc::new(testing::Pause::default());
        self.pauses.lock().expect("pauses").insert(point, pause.clone());
        pause
    }

    /// No more holds at `point`.
    #[cfg(test)]
    pub(crate) fn unpause(&self, point: &'static str) {
        self.pauses.lock().expect("pauses").remove(point);
    }

    /// A pass through `point`: held while a test pauses there.
    #[cfg(test)]
    pub(crate) async fn paused_at(&self, point: &'static str) {
        let pause = self.pauses.lock().expect("pauses").get(point).cloned();
        if let Some(pause) = pause {
            pause.reached.notify_one();
            pause.go.notified().await;
        }
    }

    /// A read of a box between the read that did not decrypt and its judgement.
    #[cfg(test)]
    pub(crate) async fn read_paused(&self) {
        self.paused_at(testing::PAUSE_READ).await;
    }

    /// The events from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// What the key row says about the lock; without a row, the lock an
    /// earlier build left in its settings. An error while what that build
    /// left is not taken over: nothing may open before it is.
    async fn form(&self) -> Result<SyncedLock> {
        if self.not_taken_over.load(Ordering::Relaxed) {
            return Err(Error::other(ERR_NOT_TAKEN_OVER));
        }
        match synced_lock(&self.db).await? {
            SyncedLock::NoRow => Ok(self.legacy().map_or(SyncedLock::NoRow, SyncedLock::Meta)),
            form => Ok(form),
        }
    }

    /// Whether a PIN or password guards the app. What is kept behind it
    /// stays out of reach of anything that runs without the user: the push
    /// handler gets no keys while this is true, nor when it cannot be read.
    pub async fn enabled(&self) -> bool {
        !matches!(
            self.form().await,
            Ok(SyncedLock::NoRow | SyncedLock::Default)
        )
    }

    /// A lock that cannot be read shows as closed.
    pub async fn status(&self) -> LockStatus {
        let form = self.form().await.unwrap_or(SyncedLock::Unstated);
        let enabled = matches!(form, SyncedLock::Meta(_) | SyncedLock::Unstated);
        let timeout_min = self.timeout();
        let locked = enabled && !self.session.is_unlocked(timeout_min);
        // A row that says nothing shows the lock this device had, if any.
        let meta = match form {
            SyncedLock::Meta(meta) => Some(meta),
            SyncedLock::Unstated => self.legacy(),
            _ => None,
        };
        let (kind, hint) = match meta {
            Some(meta) => (meta.kind.unwrap_or_else(|| KIND_PASSWORD.into()), meta.hint),
            None => (KIND_PASSWORD.into(), None),
        };
        let recovery_version = vault::recovery_version(&self.db).await.unwrap_or(None);
        // Asked only here, not by `is_locked`: every command asks that.
        // A data file that does not answer hides the reset.
        let secrets_unread = self.secrets_unread().await.unwrap_or(true);
        LockStatus {
            enabled,
            locked,
            timeout_min,
            vault: self.vault_label().await,
            kind,
            hint,
            has_recovery: recovery_version.is_some(),
            recovery_version,
            recovery_held: vault::recovery_held(&self.db).await.unwrap_or(false),
            secrets_unread,
            unsupported: self.unsupported().await.unwrap_or(false),
            reset_carries: self.reset_carries().await.unwrap_or(false),
            give_up_boxes: self.give_up_boxes().await.unwrap_or_default(),
            asks_recovery: self.asks_recovery().await.unwrap_or(false),
        }
    }

    /// True while what the lock guards must not be shown: as `locked` of
    /// [`Lock::status`], without the rest of it.
    pub async fn is_locked(&self) -> bool {
        let form = self.form().await.unwrap_or(SyncedLock::Unstated);
        let enabled = matches!(form, SyncedLock::Meta(_) | SyncedLock::Unstated);
        enabled && !self.session.is_unlocked(self.timeout())
    }

    /// Minutes of inactivity before the session closes; 0 never.
    pub fn timeout(&self) -> u32 {
        self.timeout_min.load(Ordering::Relaxed)
    }

    pub fn set_timeout(&self, minutes: u32) {
        self.timeout_min.store(minutes, Ordering::Relaxed);
    }

    /// The user is active: the inactivity timer of an open session restarts.
    pub fn touch(&self) {
        if self.session.is_open() {
            self.session.touch();
        }
    }

    /// The auto-lock: closes a session idle for longer than the timeout.
    /// Returns whether it did.
    pub fn tick(&self) -> bool {
        if !self.session.is_open() {
            return false;
        }
        let timeout = self.timeout();
        if timeout == 0 || self.session.is_unlocked(timeout) {
            return false;
        }
        self.session.clear();
        self.vault.lock();
        self.emit(Event::Locked);
        true
    }

    /// Without a lock the vault opens by itself with the built-in secret. A
    /// row that says nothing about the lock is tried with it: the key opens —
    /// there is no lock, and the row says so from now on; it does not — the
    /// row is behind a lock, and the vault stays closed for its secret.
    pub async fn open_default(&self) -> Result<()> {
        self.open_default_then(true).await
    }

    /// [`Self::open_default`]; with `adopt` false the replaced keys are not
    /// moved (the caller moves them later).
    async fn open_default_then(&self, adopt: bool) -> Result<()> {
        match self.form().await? {
            SyncedLock::Meta(_) => Ok(()),
            SyncedLock::NoRow | SyncedLock::Default => {
                self.open_with_password_then(DEFAULT_SECRET, adopt).await
            }
            SyncedLock::Unstated => {
                // A session the lock of an earlier build opened keeps its mismatch.
                let mismatch = self.vault.is_mismatch();
                self.open_with_password_then(DEFAULT_SECRET, adopt).await?;
                if let Some((_, vault_id)) = self.vault.open_key() {
                    store_lock_meta(&self.db, &vault_id, None).await?;
                    self.drop_legacy().await;
                } else if !mismatch {
                    self.vault.relock();
                }
                Ok(())
            }
        }
    }

    /// Enable, change or (with `password = None`) remove the lock.
    /// `current` is required whenever a secret is already set. The first
    /// enable also creates the recovery key and returns it; it is shown once.
    /// Not where the recovery is held by the Recovery Key of the account
    /// ([`Lock::recovery_held`]): no words are made, and a row without a
    /// second wrap stays without until the module `cloud` writes it under
    /// that key ([`Lock::recovery_restore_v2`]).
    pub async fn set(
        &self,
        password: Option<String>,
        current: Option<String>,
        kind: Option<String>,
        hint: Option<String>,
    ) -> Result<Option<String>> {
        let form = self.form().await?;
        // A wrong `current` counts as a wrong secret of `unlock` and waits
        // as it does: changing the lock is no way around the wait.
        let guarded = matches!(form, SyncedLock::Meta(_) | SyncedLock::Unstated);
        if guarded {
            self.admit(Scope::Lock).await?;
        }
        // The secret the key is wrapped with now; without a lock the built-in one.
        let current_secret = match &form {
            SyncedLock::Meta(meta) => match current.as_deref() {
                Some(c) if verify_hash(c, &meta.hash) => c.to_string(),
                _ => {
                    self.wrong(Scope::Lock).await;
                    return Err(Error::other(ERR_CURRENT));
                }
            },
            // Only the wrap can tell whether `current` is the secret.
            SyncedLock::Unstated => current.clone().ok_or_else(|| Error::other(ERR_CURRENT))?,
            SyncedLock::NoRow | SyncedLock::Default => DEFAULT_SECRET.to_string(),
        };
        let password = password
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let mut recovery_key = None;
        match password {
            Some(p) => {
                let kind = parse_kind(kind)?;
                let p = validate_secret(&kind, &p)?;
                let meta = LockMeta {
                    hash: hash_password(&p)?,
                    kind: Some(kind),
                    hint: clean_hint(hint),
                };
                let prepared = match vault::prepare_rewrap(&self.db, &current_secret, &p).await {
                    Ok(prepared) => prepared,
                    Err(e) => return Err(self.not_current(&form, e).await),
                };
                if let Some(vault_id) = prepared.vault_id() {
                    #[cfg(test)]
                    self.paused_at(testing::PAUSE_REWRAP).await;
                    let mut tx = vault::begin_write(&self.db).await?;
                    vault::apply_rewrap(&mut tx, &prepared).await?;
                    store_lock_meta(&mut *tx, vault_id, Some(&meta)).await?;
                    vault::own_wrap_follows(&mut tx).await?;
                    tx.commit().await.map_err(Error::db)?;
                    self.vault.apply(prepared.memory);
                    self.session.open(meta);
                } else {
                    // The first key row of the device, made at once with its lock.
                    self.vault.apply(prepared.memory);
                    self.session.open(meta);
                    if let Err(e) = self.ensure_key().await {
                        self.session.clear();
                        return Err(e);
                    }
                }
                self.drop_legacy().await;
                self.reopen_replaced_keys(&current_secret).await;
                if !vault::recovery_held(&self.db).await? {
                    recovery_key = self.ensure_recovery().await?;
                }
            }
            None => {
                // Turning the lock off keeps every password: the vault is rewrapped with the built-in secret.
                let prepared =
                    match vault::prepare_rewrap(&self.db, &current_secret, DEFAULT_SECRET).await {
                        Ok(prepared) => prepared,
                        Err(e) => return Err(self.not_current(&form, e).await),
                    };
                let mut tx = vault::begin_write(&self.db).await?;
                vault::apply_rewrap(&mut tx, &prepared).await?;
                if let Some(vault_id) = prepared.vault_id() {
                    store_lock_meta(&mut *tx, vault_id, None).await?;
                }
                vault::own_wrap_follows(&mut tx).await?;
                tx.commit().await.map_err(Error::db)?;
                self.vault.apply(prepared.memory);
                self.drop_legacy().await;
                self.reopen_replaced_keys(&current_secret).await;
                self.session.clear();
            }
        }
        if guarded {
            self.right(Scope::Lock).await;
        }
        self.emit(Event::Unlocked);
        Ok(recovery_key)
    }

    /// The error of the rewrap of [`Lock::set`]: under a row that does not
    /// say what wraps its key, a key that did not open says `current` was
    /// not the secret, and it is counted.
    async fn not_current(&self, form: &SyncedLock, e: Error) -> Error {
        if matches!((form, &e), (SyncedLock::Unstated, Error::VaultMismatch)) {
            self.wrong(Scope::Lock).await;
            return Error::other(ERR_CURRENT);
        }
        e
    }

    /// Create the Recovery Key (12 words) once the key row exists and has no
    /// second wrap yet. A mismatched vault leaves recovery to the device
    /// that owns it.
    async fn ensure_recovery(&self) -> Result<Option<String>> {
        let Ok((key, vault_id)) = self.ensure_key().await else {
            return Ok(None);
        };
        if vault::has_recovery(&self.db).await? {
            return Ok(None);
        }
        let words = vault::install_recovery(&self.db, &key, &vault_id).await?;
        Ok(Some(words.to_string()))
    }

    /// Open the session with `password`. False when there is no lock to
    /// open. After wrong secrets in a row the next one is not looked at
    /// before its wait is over ([`Error::Wait`]): the count is kept in the
    /// data file, and only the right secret forgives it.
    pub async fn unlock(&self, password: &str) -> Result<bool> {
        let form = self.form().await?;
        if matches!(form, SyncedLock::NoRow | SyncedLock::Default) {
            return Ok(false);
        }
        self.admit(Scope::Lock).await?;
        match form {
            SyncedLock::NoRow | SyncedLock::Default => return Ok(false),
            SyncedLock::Unstated => {
                // The row does not say what wraps the key: the secret that
                // opens it names the lock from now on, with the kind and hint
                // of this device's lock when it is that one. The lock of an
                // earlier build's settings that does not open the key opens
                // the session alone, as that build did, and is not written.
                let own = self.legacy_for(password);
                self.open_with_password(password).await?;
                if let Some((_, vault_id)) = self.vault.open_key() {
                    let meta = match own {
                        Some(meta) => meta,
                        None => LockMeta {
                            hash: hash_password(password)?,
                            kind: None,
                            hint: None,
                        },
                    };
                    store_lock_meta(&self.db, &vault_id, Some(&meta)).await?;
                    self.drop_legacy().await;
                    self.session.open(meta);
                } else if let Some(meta) = own {
                    self.session.open(meta);
                } else {
                    self.vault.relock();
                    self.wrong(Scope::Lock).await;
                    return Err(Error::other(ERR_WRONG));
                }
            }
            SyncedLock::Meta(meta) => {
                if !verify_hash(password, &meta.hash) {
                    self.wrong(Scope::Lock).await;
                    return Err(Error::other(ERR_WRONG));
                }
                self.open_with_password(password).await?;
                self.session.open(meta);
                // The lock of an earlier build's settings makes its key row now.
                if self.legacy().is_some() {
                    self.ensure_key().await?;
                }
            }
        }
        self.right(Scope::Lock).await;
        self.emit(Event::Unlocked);
        // The lock does not open the key of the row: what else of this
        // device its secret opens is held for a reset to carry. After the
        // right secret was counted and told: the derivations are slow.
        if self.vault.is_mismatch() {
            self.hold_keys_at_hand(password).await;
        }
        Ok(true)
    }

    /// Close the session and drop the key from memory.
    pub fn lock(&self) {
        self.session.clear();
        self.vault.lock();
        self.emit(Event::Locked);
    }

    /// Check the secret of the lock without changing anything: the
    /// confirmation of a dangerous action. Fails when there is no lock.
    /// A wrong secret counts as a wrong one of `unlock` and waits as it does.
    pub async fn verify(&self, secret: &str) -> Result<()> {
        let form = self.form().await?;
        if matches!(form, SyncedLock::NoRow | SyncedLock::Default) {
            return Err(Error::VaultLocked);
        }
        self.admit(Scope::Lock).await?;
        let right = match form {
            SyncedLock::Meta(meta) => verify_hash(secret, &meta.hash),
            _ => self.legacy_for(secret).is_some() || vault::opens_row(&self.db, secret).await?,
        };
        if right {
            self.session.forgive();
            self.right(Scope::Lock).await;
            Ok(())
        } else {
            self.wrong(Scope::Lock).await;
            Err(Error::other(ERR_WRONG))
        }
    }

    /// A row of version 1 moves to the Recovery Key: the 12 words are
    /// returned, the old code stops working. A row of version 2 is refused
    /// with [`ERR_REGENERATE_V2`]: its key is reissued only by the flow of
    /// the module `cloud` ([`Lock::recovery_prepare_v2`] and
    /// [`Lock::recovery_store_v2`]), or the escrow and the shares would
    /// silently die. A row whose recovery is held by the Recovery Key of the
    /// account ([`Lock::recovery_held`]) is refused with
    /// [`Error::RecoveryHeld`] whatever its second wrap, or lack of one:
    /// words of the lock's own would stand beside the account's.
    pub async fn recovery_regenerate(&self, current: &str) -> Result<String> {
        self.verify(current).await?;
        if vault::recovery_held(&self.db).await? {
            return Err(Error::RecoveryHeld);
        }
        if vault::recovery_version(&self.db).await? == Some(RECOVERY_VERSION_WORDS) {
            return Err(Error::other(ERR_REGENERATE_V2));
        }
        let (key, vault_id) = self.ensure_key().await?;
        let words = vault::install_recovery(&self.db, &key, &vault_id).await?;
        Ok(words.to_string())
    }

    /// Step 1 of recovery: confirm the code or the words open the vault,
    /// nothing changes. The version is the row's (platform-spec 8.1).
    pub async fn recovery_check(&self, code: &str) -> Result<()> {
        self.session.throttle().await;
        match vault::open_with_recovery(&self.db, code).await {
            Ok(_) => Ok(()),
            Err(e) => {
                self.session.record_failure();
                Err(e)
            }
        }
    }

    /// Step 2 of recovery for a row of version 1: set a new secret with the
    /// code, unlock, and hand out the Recovery Key (12 words) that replaces
    /// the used code; the row is of version 2 from here. A row of version 2
    /// is refused with [`ERR_RECOVERY_V2`]: its key is kept by
    /// [`Lock::recover_keep`].
    ///
    /// Where the recovery is held by the Recovery Key of the account
    /// ([`Lock::recovery_held`]) the new secret is set and the session
    /// opens all the same, but no words are made and `None` comes back:
    /// the code stays the second wrap of the row and keeps opening it,
    /// until a reissue of the account's words takes its place.
    pub async fn recover(
        &self,
        code: &str,
        password: String,
        kind: Option<String>,
        hint: Option<String>,
    ) -> Result<Option<String>> {
        self.session.throttle().await;
        if vault::recovery_version(&self.db).await? == Some(RECOVERY_VERSION_WORDS) {
            return Err(Error::other(ERR_RECOVERY_V2));
        }
        let (key, vault_id) = match vault::open_with_recovery(&self.db, code).await {
            Ok(opened) => opened,
            Err(e) => {
                self.session.record_failure();
                return Err(e);
            }
        };
        let (meta, prepared) = self.prepare_new_secret(&key, &vault_id, password, kind, hint).await?;
        let recovery = if vault::recovery_held(&self.db).await? {
            None
        } else {
            Some(vault::prepare_recovery(&key, &vault_id).await?)
        };

        let mut tx = vault::begin_write(&self.db).await?;
        vault::apply_rewrap(&mut tx, &prepared).await?;
        if let Some(recovery) = &recovery {
            vault::store_recovery(&mut *tx, recovery).await?;
        }
        store_lock_meta(&mut *tx, &vault_id, Some(&meta)).await?;
        vault::own_wrap_follows(&mut tx).await?;
        tx.commit().await.map_err(Error::db)?;

        self.finish_recovery(prepared, meta, code).await;
        Ok(recovery.map(|recovery| recovery.code.to_string()))
    }

    /// Step 2 of recovery for a row of version 2 (cloud-recovery.md §5, §7):
    /// open the key with the 12 words, rewrap it under the new secret, open
    /// the session. The second wrap and its version stay as they are: the
    /// same Recovery Key, the same generation, the escrow and the shares
    /// remain in force. A row of version 1 fails like a wrong key.
    pub async fn recover_keep(
        &self,
        words: &str,
        password: String,
        kind: Option<String>,
        hint: Option<String>,
    ) -> Result<()> {
        self.session.throttle().await;
        if vault::recovery_version(&self.db).await? != Some(RECOVERY_VERSION_WORDS) {
            self.session.record_failure();
            return Err(Error::RecoveryInvalid);
        }
        let (key, vault_id) = match vault::open_with_recovery(&self.db, words).await {
            Ok(opened) => opened,
            Err(e) => {
                self.session.record_failure();
                return Err(e);
            }
        };
        let (meta, prepared) = self.prepare_new_secret(&key, &vault_id, password, kind, hint).await?;

        let mut tx = vault::begin_write(&self.db).await?;
        vault::apply_rewrap(&mut tx, &prepared).await?;
        store_lock_meta(&mut *tx, &vault_id, Some(&meta)).await?;
        vault::own_wrap_follows(&mut tx).await?;
        tx.commit().await.map_err(Error::db)?;

        self.finish_recovery(prepared, meta, words).await;
        Ok(())
    }

    /// The new lock of a recovery: its parameters and the wrap of the key
    /// under the new secret, in memory.
    async fn prepare_new_secret(
        &self,
        key: &SecretKey,
        vault_id: &str,
        password: String,
        kind: Option<String>,
        hint: Option<String>,
    ) -> Result<(LockMeta, vault::RewrapPrepared)> {
        let kind = parse_kind(kind)?;
        let password = validate_secret(&kind, &password)?;
        let meta = LockMeta {
            hash: hash_password(&password)?,
            kind: Some(kind),
            hint: clean_hint(hint),
        };
        let prepared =
            vault::prepare_rewrap_key(key.clone_key(), vault_id.to_string(), password).await?;
        Ok((meta, prepared))
    }

    /// After the transaction of a recovery: the key in memory, the session
    /// open. The recovery key that opened the row (`recovery`: the code or
    /// the words) is tried on the kept wraps of the replaced keys as well:
    /// a key whose row carried the same recovery key opens, and what it
    /// encrypted on this device moves to the key in use. One it does not
    /// open stays kept, and the recovery stands.
    async fn finish_recovery(
        &self,
        prepared: vault::RewrapPrepared,
        meta: LockMeta,
        recovery: &str,
    ) {
        self.vault.apply(prepared.memory);
        self.drop_legacy().await;
        self.reopen_replaced_keys_with_recovery(recovery).await;
        self.session.open(meta);
        self.right(Scope::Lock).await;
        self.emit(Event::Unlocked);
    }

    /// Step 3 of the reissue of the Recovery Key (platform-spec 8.1): the
    /// wrap of version 2 of the key under the 16 bytes `rk` the module
    /// `cloud` drew, in memory only; `current` is the secret of the lock,
    /// the confirmation of the owner. Nothing is written until
    /// [`Lock::recovery_store_v2`]. Also the way a row of version 1 moves to
    /// version 2 when the cloud is switched on.
    pub async fn recovery_prepare_v2(
        &self,
        current: &str,
        rk: &[u8; RK_LEN],
    ) -> Result<RecoveryPreparedV2> {
        self.verify(current).await?;
        let (key, vault_id) = self.ensure_key().await?;
        let prepared = vault::prepare_recovery_with(&key, &vault_id, rk).await?;
        Ok(RecoveryPreparedV2 {
            vault_id,
            prepared,
        })
    }

    /// Step 6 of the reissue: one transaction puts the prepared wrap in
    /// place of the second wrap and sets `recovery_version = 2`; the first
    /// wrap and the lock fields stay. Refused when the key row changed
    /// since the wrap was prepared. The row goes to sync as usual. The wrap
    /// is under a key of the account, so the row says from here on that
    /// its recovery is held by it ([`Lock::recovery_held`]).
    pub async fn recovery_store_v2(&self, prepared: &RecoveryPreparedV2) -> Result<()> {
        // The statement that stores it checks the key of the row.
        let mut tx = vault::begin_write(&self.db).await?;
        vault::store_recovery(&mut *tx, &prepared.prepared).await?;
        vault::set_holder(&mut *tx, vault::HOLDER_CLOUD).await?;
        vault::own_wrap_follows(&mut tx).await?;
        tx.commit().await.map_err(Error::db)?;
        self.emit(Event::Changed);
        Ok(())
    }

    /// [`Lock::recovery_store_v2`] of a wrap kept without its words
    /// ([`RecoveryPreparedV2::wrap`]): the same transaction and the same
    /// refusal when the key row changed since the wrap was prepared
    /// ([`Error::is_row_changed`]). The wrap came back from where the
    /// caller kept it: one that has not the shape of a wrap — a salt, a
    /// key wrapped — is refused before the row is touched
    /// ([`Error::is_wrap_malformed`]), or the row would keep a second
    /// wrap no words open.
    pub async fn recovery_store_wrap_v2(&self, wrap: &RecoveryWrapV2) -> Result<()> {
        if !(crypto::is_salt(&wrap.salt_b64) && crypto::is_wrapped_key(&wrap.wrapped)) {
            return Err(Error::other(vault::ERR_WRAP_MALFORMED));
        }
        let prepared = vault::RecoveryPrepared::of_parts(
            wrap.vault_id.clone(),
            wrap.salt_b64.clone(),
            wrap.wrapped.clone(),
        );
        let mut tx = vault::begin_write(&self.db).await?;
        vault::store_recovery(&mut *tx, &prepared).await?;
        vault::set_holder(&mut *tx, vault::HOLDER_CLOUD).await?;
        vault::own_wrap_follows(&mut tx).await?;
        tx.commit().await.map_err(Error::db)?;
        self.emit(Event::Changed);
        Ok(())
    }

    /// Whether the recovery of the lock is held by the Recovery Key of the
    /// account: as `recovery_held` of [`Lock::status`], without the rest
    /// of it (platform-spec 8.1).
    pub async fn recovery_held(&self) -> Result<bool> {
        vault::recovery_held(&self.db).await
    }

    /// The row says from here on that its recovery is held by the Recovery
    /// Key of the account: the lock issues no words of its own
    /// ([`Lock::set`], [`Lock::recovery_regenerate`], [`Lock::recover`]).
    /// Said by the module `cloud` when the account has such a key —
    /// also of a row without a second wrap (an account without a lock,
    /// a key this device cannot confirm) and of one whose wrap is under
    /// other words: the wraps and the lock are not touched, and what
    /// opens the row today keeps opening it. A device without a key row
    /// makes it first when it can (no lock, or an open session). True
    /// when the row was written; it goes to sync as usual, and a reset
    /// carries the word to its new row. No secret is asked: nothing the
    /// lock guards is given out or changed.
    pub async fn recovery_hold(&self) -> Result<bool> {
        if vault::key_id(&self.db).await?.is_none() && self.ensure_key().await.is_err() {
            return Ok(false);
        }
        let written = vault::set_holder(&self.db, vault::HOLDER_CLOUD).await?;
        if written {
            self.emit(Event::Changed);
        }
        Ok(written)
    }

    /// [`Lock::recovery_hold`] taken back: the account has no Recovery Key
    /// any more (it was deleted, or another identity without one took the
    /// device), and the lock issues its own words again where its row has
    /// no second wrap. A wrap in place stays and keeps opening the row.
    /// True when the row was written.
    pub async fn recovery_release(&self) -> Result<bool> {
        let written = vault::set_holder(&self.db, vault::HOLDER_LOCK).await?;
        if written {
            self.emit(Event::Changed);
        }
        Ok(written)
    }

    /// Whether the second wrap of the row opens under the Recovery Key
    /// `rk`: `None` without a second wrap, false for a wrap under other
    /// words or a code. What the module `cloud` tells its status by —
    /// the words of the account open the lock, or the lock is still under
    /// words of its own (platform-spec 8.1). One derivation, nothing
    /// counted and nothing changed: the caller holds the key.
    pub async fn recovery_is_under(&self, rk: &[u8; RK_LEN]) -> Result<Option<bool>> {
        vault::recovery_is_under(&self.db, rk).await
    }

    /// A second wrap left from when a lock was set, dropped where none is
    /// set now, unless it opens under the Recovery Key `rk`: turning the
    /// lock off keeps the second wrap, and a lock set again would open
    /// with the words that wrap is under — the lock's own of before, or
    /// retired ones — beside the words of the account. Called by the
    /// module `cloud` where it puts `rk` in force without a lock (step 6
    /// of the reissue, a restore): the row is left without a second wrap,
    /// held ([`Lock::recovery_hold`]), and a lock set later gets the wrap
    /// of the account's key and no other. No secret is asked: without a
    /// lock the row opens with the built-in one, and nothing it guards is
    /// given out. False, and nothing written, with a lock set, without a
    /// second wrap, and for a wrap under `rk`.
    pub async fn recovery_drop_other(&self, rk: &[u8; RK_LEN]) -> Result<bool> {
        if self.enabled().await {
            return Ok(false);
        }
        let dropped = vault::drop_recovery_not_under(&self.db, rk).await?;
        if dropped {
            self.emit(Event::Changed);
        }
        Ok(dropped)
    }

    /// Whether the key row has a second wrap (a code or the words): as
    /// `has_recovery` of [`Lock::status`], without the rest of it.
    pub async fn has_recovery(&self) -> Result<bool> {
        vault::has_recovery(&self.db).await
    }

    /// The second wrap put back (platform-spec 8.1). A reset that carried
    /// the boxes to a new key ([`Lock::reset`] in a mismatch) leaves its row
    /// without a second wrap, while the Recovery Key the old row was
    /// wrapped under came along in the box of the module `cloud`: `rk` is
    /// that key, and the open key of the row is wrapped under it as
    /// version 2. No secret of the lock is asked: the session is open, and
    /// whoever holds `rk` took it from a box this key reads. Only where a
    /// lock is set and its row has no second wrap — one in place is never
    /// replaced here (that is the reissue, [`Lock::recovery_prepare_v2`]),
    /// also when it came while the wrap was made. True when the wrap was
    /// written; [`Lock::set`] then issues no words of its own
    /// (`ensure_recovery`). The row goes to sync as usual. Whether `rk` is
    /// the key in force of the account is the caller's to know: the lock
    /// cannot tell a key in force from a retired one.
    pub async fn recovery_restore_v2(&self, rk: &[u8; RK_LEN]) -> Result<bool> {
        if !self.enabled().await {
            return Ok(false);
        }
        if self.is_locked().await {
            return Err(Error::VaultLocked);
        }
        let Some((key, vault_id)) = self.vault.open_key() else {
            return Err(Error::VaultLocked);
        };
        if vault::has_recovery(&self.db).await? {
            return Ok(false);
        }
        let prepared = vault::prepare_recovery_with(&key, &vault_id, rk).await?;
        #[cfg(test)]
        self.paused_at(testing::PAUSE_RESTORE).await;
        let mut tx = vault::begin_write(&self.db).await?;
        if !vault::store_recovery_where_none(&mut tx, &prepared).await? {
            return Ok(false);
        }
        vault::set_holder(&mut *tx, vault::HOLDER_CLOUD).await?;
        vault::own_wrap_follows(&mut tx).await?;
        tx.commit().await.map_err(Error::db)?;
        self.emit(Event::Changed);
        Ok(true)
    }

    /// The lock of a restore whose key row did not open with the words
    /// (cloud-recovery.md §7, «строка не совпала»): the key the escrow
    /// carries, `vault_key` under its `vault_id`, takes the place of the key
    /// row — wrapped by `password`, with its second wrap under the Recovery
    /// Key `rk` — in one transaction, and the secret boxes of this device
    /// are emptied as at a reset. What the vault holds encrypted under that
    /// key (`decrypt_field`) still reads; the row goes to sync as usual.
    pub async fn install_key(
        &self,
        vault_key: SecretKey,
        vault_id: &str,
        rk: &[u8; RK_LEN],
        password: String,
        kind: Option<String>,
        hint: Option<String>,
    ) -> Result<()> {
        let kind = parse_kind(kind)?;
        let password = validate_secret(&kind, &password)?;
        let meta = LockMeta {
            hash: hash_password(&password)?,
            kind: Some(kind),
            hint: clean_hint(hint),
        };
        let fresh = vault::fresh_key_of(&password, vault_key, vault_id.to_string()).await?;
        let recovery = vault::prepare_recovery_with(&fresh.key, vault_id, rk).await?;
        let mut tx = vault::begin_write(&self.db).await?;
        vault::replace_row(&mut tx, &fresh, Some(&meta)).await?;
        vault::store_recovery(&mut *tx, &recovery).await?;
        vault::set_holder(&mut *tx, vault::HOLDER_CLOUD).await?;
        sqlx::query("DELETE FROM lock_secrets")
            .execute(&mut *tx)
            .await
            .map_err(Error::db)?;
        vault::delete_setting(&mut *tx, vault::REPLACED_KEYS).await?;
        vault::bump_replaced_gen(&mut *tx).await?;
        tx.commit().await.map_err(Error::db)?;
        self.vault.lock();
        self.vault.set_open(fresh.kek, fresh.key, fresh.vault_id);
        self.drop_legacy().await;
        self.session.open(meta);
        self.right(Scope::Lock).await;
        self.emit(Event::Reset);
        Ok(())
    }

    /// Check `secret`, then put a new key in place of the key of a vault
    /// the lock does not open (a mismatch): the key row is made anew,
    /// wrapped by the same secret under the same lock. `clear` removes the
    /// caller's own rows under the keys that go, in the same transaction;
    /// nothing is removed before the new key is ready.
    ///
    /// Only a mismatch is reset (2026-12-09; `judge_reset`): a vault the
    /// lock opens — open now, or behind a closed lock whose `secret` opens
    /// the row — is refused with `Error::Other(`[`ERR_NOT_MISMATCH`]`)`, a
    /// device with no key row with `Error::Other(`[`ERR_NO_VAULT`]`)`
    /// (behind [`Lock::verify`], which refuses it first: a row that went
    /// while the person confirmed), nothing removed. The rule is
    /// asked by the judgement the reset stands on, and the row it judged
    /// is compared again in the write transaction: a vault that opened
    /// while the person confirmed is never emptied.
    ///
    /// In a true mismatch — nothing at hand opens the key of the row —
    /// nothing can be moved to that key, so the reset is the move: the
    /// values of the boxes and the entries of the modules that a replaced
    /// key at hand reads are written again under the new key in the same
    /// transaction, and are there after it — the entries also when the
    /// boxes are empty. With values in the boxes it goes only when those
    /// keys read every one of them: so no
    /// value of the boxes is lost by a reset, and what goes are the
    /// entries of the modules no key at hand reads. `clear` runs after the
    /// new key row is in place and leaves the entries under its key
    /// ([`key_id_in`]) alone.
    ///
    /// What goes are deleted on every device: `clear` deletes rows that
    /// sync (pass: the passwords no key at hand reads), and the new key
    /// row syncs too. The key of the row not carried, its recovery key
    /// would read them: while the row has one, the reset is refused with
    /// [`Error::RecoveryUnused`], nothing removed, unless
    /// `recovery_unused` is the person's word that it is not to be had —
    /// as [`Lock::give_up_unread`] asks it. Asked after every other
    /// refusal.
    ///
    /// Refused with [`Error::SecretsUnread`], nothing removed, while a
    /// value of the boxes would be deleted that no key at hand reads and
    /// that may still be read later: the key of the messenger and what
    /// stands beside it may have no other copy. The ways out of a refusal
    /// are the recovery key of the row ([`Lock::recover`],
    /// [`Lock::recover_keep`]: it opens the vault and moves what the
    /// replaced keys it opens hold) and the word that gives up what nobody
    /// opens ([`Lock::give_up_unread`]); the secret of a replaced key
    /// ([`Lock::open_replaced_keys`]) is named only in a vault already
    /// open.
    ///
    /// A mismatch that is none — the secret, or the built-in one, opens
    /// the wrap of the row after all: the vault is opened and the reset
    /// is refused with [`Error::VaultOpened`], nothing removed. So is a
    /// reset behind a closed lock whose row only the built-in secret
    /// opens: the session opens with the vault.
    ///
    /// Refused with [`Error::RowUnsupported`], before the secret is looked
    /// at, while the vault holds something a newer app wrote
    /// ([`LockStatus::unsupported`]): a reset would remove what this build
    /// cannot judge.
    pub async fn reset<F>(&self, secret: &str, recovery_unused: bool, clear: F) -> Result<()>
    where
        F: for<'c> FnOnce(&'c mut SqliteConnection) -> ResetFuture<'c> + Send,
    {
        if self.unsupported().await? {
            return Err(Error::RowUnsupported);
        }
        self.verify(secret).await?;
        let meta = match self.form().await? {
            SyncedLock::Meta(meta) => meta,
            _ => match self.legacy_for(secret) {
                Some(meta) => meta,
                None => LockMeta {
                    hash: hash_password(secret)?,
                    kind: None,
                    hint: None,
                },
            },
        };
        let plan = match self.judge_reset(secret, recovery_unused).await {
            Err(Error::VaultOpened) => {
                // The vault is open, as after an unlock: behind a closed
                // lock the session opens with it.
                if self.is_locked().await {
                    self.session.open(meta);
                    self.emit(Event::Unlocked);
                } else {
                    self.emit(Event::Changed);
                }
                return Err(Error::VaultOpened);
            }
            plan => plan?,
        };
        let fresh = vault::fresh_key(secret).await?;
        #[cfg(test)]
        self.paused_at(testing::PAUSE_RESET).await;
        self.replace_key(Some(&fresh), Some(&meta), Some(&plan), clear)
            .await?;
        // No replaced key is left for a guess to have been at.
        self.right(Scope::Replaced).await;
        self.vault.lock();
        self.vault.set_open(fresh.kek, fresh.key, fresh.vault_id);
        self.drop_legacy().await;
        self.session.open(meta);
        self.emit(Event::Reset);
        Ok(())
    }

    /// Remove the key row, the secret boxes and the kept wraps of replaced
    /// keys without a secret: the demo data that replaces everything starts
    /// from here. The lock is gone with the row.
    pub async fn wipe(&self) -> Result<()> {
        self.replace_key(None, None, None, |_| Box::pin(async { Ok(()) }))
            .await?;
        // The lock and the replaced keys the wrong secrets were of are gone.
        self.right(Scope::Lock).await;
        self.right(Scope::Replaced).await;
        self.session.clear();
        self.vault.lock();
        self.drop_legacy().await;
        self.open_default().await?;
        self.emit(Event::Reset);
        Ok(())
    }

    /// One transaction: the key row gives way to `fresh` (or goes), and
    /// nothing encrypted with any earlier key is left. With `plan`, only
    /// while the key row and the replaced keys are those a reset judged
    /// the boxes by: a synced row that came since may have put values
    /// under a key the judgement did not see. What the keys of
    /// `plan.carried` read is written again under `fresh` and stays; a
    /// value of the boxes none of them reads, come since the judgement,
    /// refuses the whole ([`Error::SecretsUnread`]), and so does a value a
    /// newer app wrote ([`Error::RowUnsupported`]). `clear` runs after the
    /// new row is written.
    async fn replace_key<F>(
        &self,
        fresh: Option<&vault::FreshKey>,
        meta: Option<&LockMeta>,
        plan: Option<&vault::ResetPlan>,
        clear: F,
    ) -> Result<()>
    where
        F: for<'c> FnOnce(&'c mut SqliteConnection) -> ResetFuture<'c> + Send,
    {
        let mut tx = vault::begin_write(&self.db).await?;
        let mut carried_values: Vec<(String, String, String)> = Vec::new();
        if let (Some(plan), Some(fresh)) = (plan, fresh) {
            vault::still_as_judged(&mut tx, &plan.judged, &self.key_users, &plan.carried).await?;
            let stored: Vec<(String, String, String)> =
                sqlx::query_as("SELECT box, key, value FROM lock_secrets")
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(Error::db)?;
            if stored
                .iter()
                .any(|(_, _, value)| crypto::later_envelope(value))
            {
                return Err(Error::RowUnsupported);
            }
            if !plan.carried.is_empty() {
                for (name, key, value) in stored {
                    let Some(plain) = vault::carry_value(&plan.carried, &name, &key, &value) else {
                        return Err(Error::SecretsUnread);
                    };
                    let moved = encrypt_field(
                        &fresh.key,
                        &secrets::aad(&name, &key),
                        secrets::FIELD,
                        &plain,
                    )?;
                    carried_values.push((name, key, moved));
                }
                for (from_id, from) in &plan.carried {
                    for user in &self.key_users {
                        // An entry its own key does not read stays under
                        // the old id, for `clear` to remove.
                        (user.rekey)(
                            &mut tx,
                            Rekey {
                                from,
                                from_id,
                                to: &fresh.key,
                                to_id: &fresh.vault_id,
                            },
                        )
                        .await?;
                    }
                }
            }
        }
        match fresh {
            Some(fresh) => vault::replace_row(&mut tx, fresh, meta).await?,
            None => {
                sqlx::query("DELETE FROM password_vault")
                    .execute(&mut *tx)
                    .await
                    .map_err(Error::db)?;
            }
        }
        clear(&mut tx).await?;
        sqlx::query("DELETE FROM lock_secrets")
            .execute(&mut *tx)
            .await
            .map_err(Error::db)?;
        for (name, key, value) in carried_values {
            sqlx::query("INSERT INTO lock_secrets (box, key, value) VALUES (?, ?, ?)")
                .bind(name)
                .bind(key)
                .bind(value)
                .execute(&mut *tx)
                .await
                .map_err(Error::db)?;
        }
        vault::delete_setting(&mut *tx, vault::REPLACED_KEYS).await?;
        vault::bump_replaced_gen(&mut *tx).await?;
        tx.commit().await.map_err(Error::db)
    }

    /// The box `name`: values kept under the vault key on this device.
    pub fn secret_box<'a>(&'a self, name: &'a str) -> SecretBox<'a> {
        SecretBox { lock: self, name }
    }

    /// A synced key row arrived: reopen or close the key in memory and take
    /// over the lock the row carries, then move what the replaced keys
    /// encrypted. A row that says nothing about the lock and opens with the
    /// key of the session gets the session's lock. A session opened with
    /// another hash closes.
    pub async fn refresh_after_sync(&self) {
        self.refresh(true).await;
    }

    /// [`Self::refresh_after_sync`] without the move of the replaced keys:
    /// what sync does right after it wrote the key row, before the rest of
    /// the same batch. An entry later in the batch may still come under the
    /// key the row replaced; the move runs once the batch is in
    /// (`refresh_after_sync` from `after_apply`), or that key would be
    /// dropped before the entry lands under it (review round 11, 2.1).
    pub async fn follow_synced_row(&self) {
        self.refresh(false).await;
    }

    async fn refresh(&self, adopt: bool) {
        if self.not_taken_over.load(Ordering::Relaxed) {
            return;
        }
        if self.follow_row().await && adopt {
            self.reopen_replaced_keys(DEFAULT_SECRET).await;
        }
        // The kept wrap of the row's own key follows a row sync wrote with
        // a new wrap of the same key (a PIN changed on another device;
        // review round 11, 1.1).
        if let Err(e) = vault::own_wrap_follows_row(&self.db).await {
            eprintln!("lock: {e}");
        }
        let Ok(mut form) = synced_lock(&self.db).await else {
            return;
        };
        if let (SyncedLock::Unstated, Some((_, vault_id))) = (&form, self.vault.open_key()) {
            let meta = self.session.meta();
            if store_lock_meta(&self.db, &vault_id, meta.as_ref()).await.is_ok() {
                form = meta.map_or(SyncedLock::Default, SyncedLock::Meta);
            }
        }
        // The row names its lock, or none: the lock of the settings gave way.
        if matches!(form, SyncedLock::Default | SyncedLock::Meta(_)) {
            self.drop_legacy().await;
        }
        let current = match &form {
            SyncedLock::Meta(meta) => Some(meta.hash.clone()),
            SyncedLock::Unstated => self.legacy().map(|meta| meta.hash),
            _ => None,
        };
        if current != self.session.hash() {
            self.session.clear();
            self.vault.relock();
            self.drop_held_key_of_row().await;
            self.emit(Event::Locked);
        }
        if let Err(e) = self.open_default_then(adopt).await {
            eprintln!("lock: {e}");
        }
        self.emit(Event::Changed);
    }
}

/// A data file with the lock's tables and what the lock reads of others.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// `SecretBox::read`: after the read that did not decrypt, before its judgement.
    pub(crate) const PAUSE_READ: &str = "read";
    /// `adopt_replaced_keys`: after the keys were moved, before the list is changed.
    pub(crate) const PAUSE_ADOPT: &str = "adopt";
    /// `open_with_password`: the key of the row it read is derived, not yet in memory.
    pub(crate) const PAUSE_OPEN: &str = "open";
    /// `Lock::set`: the new wrap is made, not yet written.
    pub(crate) const PAUSE_REWRAP: &str = "rewrap";
    /// `Lock::recovery_restore_v2`: the wrap is made, not yet written.
    pub(crate) const PAUSE_RESTORE: &str = "restore";
    /// `Lock::reset`: the boxes are judged and the new key is made, nothing is removed yet.
    pub(crate) const PAUSE_RESET: &str = "reset";
    /// `Lock::give_up_unread`: what goes is judged, nothing is removed yet.
    pub(crate) const PAUSE_GIVE_UP: &str = "give-up";

    /// A point where an operation waits: `reached` when it gets there, `go`
    /// lets it on.
    #[derive(Default)]
    pub(crate) struct Pause {
        pub(crate) reached: tokio::sync::Notify,
        pub(crate) go: tokio::sync::Notify,
    }
    use crate::crypto::{derive_kek, random_salt, wrap_key, KdfParams};
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;

    /// A wall clock a test moves: the seconds it shows, and the clock.
    pub(crate) fn clock(start: u64) -> (Arc<AtomicU64>, Clock) {
        let now = Arc::new(AtomicU64::new(start));
        let shown = now.clone();
        (now, Arc::new(move || shown.load(Ordering::SeqCst)))
    }

    pub(crate) async fn pool() -> (Pool<Sqlite>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite:{}?mode=rwc", dir.path().join("app.db").display());
        let db = sqlx::sqlite::SqlitePoolOptions::new()
            .connect(&url)
            .await
            .unwrap();
        let others = [
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL)",
            "CREATE TABLE passwords (
                id TEXT PRIMARY KEY NOT NULL,
                password_enc TEXT NOT NULL,
                note_enc TEXT,
                vault_id TEXT NOT NULL
            )",
        ];
        for step in SCHEMA_STEPS.iter().chain(others.iter()) {
            sqlx::query(*step).execute(&db).await.unwrap();
        }
        (db, dir)
    }

    /// A module's table of entries under the key, as a module tells the lock of it.
    pub(crate) const PASSWORDS: KeyUser = KeyUser {
        holds: |conn, vault_id| {
            Box::pin(async move {
                let held: Option<i64> =
                    sqlx::query_scalar("SELECT 1 FROM passwords WHERE vault_id = ? LIMIT 1")
                        .bind(vault_id)
                        .fetch_optional(&mut *conn)
                        .await
                        .map_err(Error::db)?;
                Ok(held.is_some())
            })
        },
        rekey: |conn, rekey| {
            Box::pin(async move {
                let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
                    "SELECT id, password_enc, note_enc FROM passwords WHERE vault_id = ?",
                )
                .bind(rekey.from_id)
                .fetch_all(&mut *conn)
                .await
                .map_err(Error::db)?;
                let mut complete = true;
                for (id, password_enc, note_enc) in rows {
                    let recrypt = |field: &str, stored: &str| -> Result<String> {
                        let plain = decrypt_field(rekey.from, &id, field, stored)?;
                        encrypt_field(rekey.to, &id, field, &plain)
                    };
                    let moved = recrypt("password", &password_enc).and_then(|password| {
                        let note = note_enc
                            .as_deref()
                            .map(|n| recrypt("note", n))
                            .transpose()?;
                        Ok((password, note))
                    });
                    let Ok((password, note)) = moved else {
                        complete = false;
                        continue;
                    };
                    sqlx::query(
                        "UPDATE passwords SET password_enc = ?, note_enc = ?, vault_id = ? WHERE id = ?",
                    )
                    .bind(password)
                    .bind(note)
                    .bind(rekey.to_id)
                    .bind(&id)
                    .execute(&mut *conn)
                    .await
                    .map_err(Error::db)?;
                }
                Ok(complete)
            })
        },
    };

    /// The second wrap of version 1 as 4.0.7 and 5.x before C3 wrote it: a
    /// code of 24 chars, the production KDF, no version column written (the
    /// default of the column is 1). Returns the code in display form.
    pub(crate) async fn install_recovery_v1(
        db: &Pool<Sqlite>,
        key: &SecretKey,
        vault_id: &str,
    ) -> String {
        let code = crate::recovery::generate();
        install_recovery_v1_under(db, key, vault_id, &code).await;
        code
    }

    /// [`install_recovery_v1`] under a code the caller holds.
    pub(crate) async fn install_recovery_v1_under(
        db: &Pool<Sqlite>,
        key: &SecretKey,
        vault_id: &str,
        code: &str,
    ) {
        let canonical = crate::recovery::normalize_code(code).unwrap();
        let salt = random_salt();
        let kek = derive_kek(&canonical, &KdfParams::production(salt)).unwrap();
        let wrapped = wrap_key(key, &kek, vault_id).unwrap();
        sqlx::query(
            "UPDATE password_vault SET recovery_salt = ?, recovery_wrapped_key = ? WHERE id = ?",
        )
        .bind(B64.encode(salt))
        .bind(wrapped)
        .bind(ROW_ID)
        .execute(db)
        .await
        .unwrap();
    }

    /// The one state a reset is for (2026-12-09), as a synced row brings
    /// it: the wrap of the key row no longer opens with the secret of its
    /// lock — here its salt is another one —, while the key, the vault id,
    /// the lock, the second wrap and the holder of the row stay.
    pub(crate) async fn wrap_nothing_opens(db: &Pool<Sqlite>) {
        sqlx::query("UPDATE password_vault SET kdf_salt = ? WHERE id = ?")
            .bind(B64.encode(random_salt()))
            .bind(ROW_ID)
            .execute(db)
            .await
            .unwrap();
    }

    /// A key row wrapped by `secret` that says nothing about the lock, with a
    /// KDF cheap enough for a test.
    pub(crate) async fn key_row(db: &Pool<Sqlite>, vault_id: &str, secret: &str) -> SecretKey {
        let salt = random_salt();
        let params = KdfParams {
            memory_kib: 8,
            iterations: 1,
            parallelism: 1,
            salt,
        };
        let key = SecretKey::random();
        let wrapped = wrap_key(&key, &derive_kek(secret, &params).unwrap(), vault_id).unwrap();
        sqlx::query(
            "INSERT INTO password_vault (
                id, vault_id, kdf_salt, kdf_memory, kdf_iterations, kdf_parallelism,
                wrapped_key, created_at, updated_at
             ) VALUES (?, ?, ?, 8, 1, 1, ?, 't', 't')",
        )
        .bind(ROW_ID)
        .bind(vault_id)
        .bind(B64.encode(salt))
        .bind(wrapped)
        .execute(db)
        .await
        .unwrap();
        key
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{key_row, pool};
    use super::*;
    use std::time::Duration;

    const PIN: &str = "4821";

    #[test]
    fn hash_roundtrip() {
        let phc = hash_password("secret").unwrap();
        assert!(verify_hash("secret", &phc));
        assert!(!verify_hash("wrong", &phc));
    }

    fn drain(events: &mut broadcast::Receiver<Event>) -> Vec<Event> {
        std::iter::from_fn(|| events.try_recv().ok()).collect()
    }

    /// A lock over the same data file that finds the vault a mismatch —
    /// its secret right, the wrap of the row closed to it —: the one a
    /// reset is for (2026-12-09). A true one: nothing at hand opens the
    /// key of the row, so a reset of a row with a recovery key takes the
    /// person's word that it is not to be had (`recovery_unused`).
    async fn mismatched(db: &Pool<Sqlite>, secret: &str) -> Lock {
        testing::wrap_nothing_opens(db).await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        assert!(lock.unlock(secret).await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");
        lock
    }

    /// The row with lock fields: what the row names is the lock.
    #[tokio::test]
    async fn a_row_with_a_lock_is_that_lock() {
        let (db, _dir) = pool().await;
        let key = key_row(&db, "theirs", PIN).await;
        let meta = LockMeta {
            hash: hash_password(PIN).unwrap(),
            kind: Some("pin".into()),
            hint: Some("the usual".into()),
        };
        store_lock_meta(&db, "theirs", Some(&meta)).await.unwrap();
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();

        assert!(lock.enabled().await);
        let status = lock.status().await;
        assert!(status.enabled && status.locked);
        assert_eq!(status.kind, "pin");
        assert_eq!(status.hint.as_deref(), Some("the usual"));
        assert_eq!(lock.require_open().unwrap_err(), Error::VaultLocked);
        assert_eq!(
            lock.verify("0000").await.unwrap_err().to_string(),
            ERR_WRONG
        );
        lock.verify(PIN).await.unwrap();

        assert!(lock.unlock("0000").await.is_err());
        assert!(lock.unlock(PIN).await.unwrap());
        assert!(!lock.status().await.locked);
        let (open, vault_id) = lock.require_open().unwrap();
        assert_eq!(vault_id, "theirs");
        let probe = encrypt_field(&key, "p", "password", "x").unwrap();
        assert_eq!(decrypt_field(&open, "p", "password", &probe).unwrap(), "x");
        db.close().await;
    }

    /// Review round 6, F3: a new secret is set while a synced row with
    /// another key comes. The wrap of the key in memory is not written into
    /// the row of the other key (that row would open with nothing): the
    /// change is refused, the row and memory stay as they are.
    #[tokio::test]
    async fn a_new_secret_is_not_written_into_the_row_of_a_key_that_came_meanwhile() {
        let (db, _dir) = pool().await;
        key_row(&db, "own", DEFAULT_SECRET).await;
        let lock = std::sync::Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();

        let pause = lock.pause(testing::PAUSE_REWRAP);
        let setting = {
            let lock = lock.clone();
            tokio::spawn(async move {
                lock.set(Some(PIN.into()), None, Some("pin".into()), None).await
            })
        };
        pause.reached.notified().await;
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "theirs", DEFAULT_SECRET).await;
        pause.go.notify_one();

        let refused = setting.await.unwrap().unwrap_err();
        assert_eq!(refused.to_string(), vault::ERR_ROW_CHANGED);
        assert!(vault::opens_row(&db, DEFAULT_SECRET).await.unwrap(), "the new row opens as it came");
        assert_eq!(synced_lock(&db).await.unwrap(), SyncedLock::Unstated);
        assert_eq!(lock.require_open().unwrap().1, "own", "memory untouched");
        db.close().await;
    }

    /// The wrap of a reissue kept without its words
    /// ([`RecoveryPreparedV2::wrap`]) is stored as the prepared one is:
    /// the words open the row after it, a lock opened anew stores it (it
    /// went through serde, as the box of the module `cloud` keeps it), and
    /// a row of another key refuses it with [`Error::is_row_changed`].
    #[tokio::test]
    async fn a_wrap_kept_without_its_words_is_stored_or_refused_as_the_prepared_one() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.unwrap();
        let rk = [0x5a; RK_LEN];
        let prepared = lock.recovery_prepare_v2(PIN, &rk).await.unwrap();
        let words = prepared.words().to_string();
        let kept = serde_json::to_string(&prepared.wrap()).unwrap();
        assert!(!kept.contains(words.split(' ').next().unwrap()), "no word in what is kept");
        drop(prepared);
        assert!(lock.recovery_check(&words).await.is_err(), "nothing is stored yet");

        let again = Lock::new(db.clone());
        again.open_default().await.unwrap();
        assert!(again.unlock(PIN).await.unwrap());
        let wrap: RecoveryWrapV2 = serde_json::from_str(&kept).unwrap();
        again.recovery_store_wrap_v2(&wrap).await.unwrap();
        again.recovery_check(&words).await.unwrap();

        let other = RecoveryWrapV2 { vault_id: "another".into(), ..wrap.clone() };
        let refused = again.recovery_store_wrap_v2(&other).await.unwrap_err();
        assert!(refused.is_row_changed(), "{refused}");
        again.recovery_check(&words).await.unwrap();

        // What is not a wrap never reaches the row: the words stored
        // before still open it.
        let cut = wrap.wrapped[..wrap.wrapped.len() - 4].to_string();
        for spoilt in [
            RecoveryWrapV2 { salt_b64: String::new(), ..wrap.clone() },
            RecoveryWrapV2 { salt_b64: "not base64".into(), ..wrap.clone() },
            RecoveryWrapV2 { wrapped: String::new(), ..wrap.clone() },
            RecoveryWrapV2 { wrapped: wrap.wrapped.trim_start_matches("v1:").to_string(), ..wrap.clone() },
            RecoveryWrapV2 { wrapped: cut, ..wrap.clone() },
        ] {
            let refused = again.recovery_store_wrap_v2(&spoilt).await.unwrap_err();
            assert!(refused.is_wrap_malformed(), "{refused}");
            again.recovery_check(&words).await.unwrap();
        }
        db.close().await;
    }

    /// The row marked `none`: no lock, the key opens with the built-in secret.
    #[tokio::test]
    async fn a_row_without_a_lock_opens_by_itself() {
        let (db, _dir) = pool().await;
        key_row(&db, "theirs", DEFAULT_SECRET).await;
        store_lock_meta(&db, "theirs", None).await.unwrap();
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();

        assert!(!lock.enabled().await);
        let status = lock.status().await;
        assert!(!status.enabled && !status.locked);
        assert_eq!(status.vault, "ok");
        assert!(!lock.unlock(PIN).await.unwrap());
        assert_eq!(lock.verify(PIN).await.unwrap_err(), Error::VaultLocked);
        assert_eq!(lock.ensure_key().await.unwrap().1, "theirs");
        db.close().await;
    }

    /// The row that says nothing and opens with the built-in secret: no lock,
    /// and the row says so from now on.
    #[tokio::test]
    async fn a_row_that_says_nothing_and_opens_by_itself_names_no_lock() {
        let (db, _dir) = pool().await;
        key_row(&db, "theirs", DEFAULT_SECRET).await;
        let lock = Lock::new(db.clone());
        assert_eq!(synced_lock(&db).await.unwrap(), SyncedLock::Unstated);
        assert!(lock.enabled().await);

        lock.open_default().await.unwrap();

        assert_eq!(synced_lock(&db).await.unwrap(), SyncedLock::Default);
        assert!(!lock.enabled().await);
        assert_eq!(lock.require_open().unwrap().1, "theirs");
        db.close().await;
    }

    /// The row that says nothing and is behind a PIN: locked, the kind is
    /// `password`, no hint; the secret that opens the key names the lock.
    #[tokio::test]
    async fn a_row_that_says_nothing_and_stays_closed_is_behind_a_lock() {
        let (db, _dir) = pool().await;
        key_row(&db, "theirs", PIN).await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();

        assert_eq!(synced_lock(&db).await.unwrap(), SyncedLock::Unstated);
        let status = lock.status().await;
        assert!(status.enabled && status.locked);
        assert_eq!((status.kind.as_str(), status.hint), ("password", None));
        assert_eq!(status.vault, "ok");
        assert_eq!(lock.require_open().unwrap_err(), Error::VaultLocked);
        assert!(lock.verify("0000").await.is_err());
        lock.verify(PIN).await.unwrap();

        assert_eq!(
            lock.unlock("0000").await.unwrap_err().to_string(),
            ERR_WRONG
        );
        assert_eq!(lock.require_open().unwrap_err(), Error::VaultLocked);
        assert!(lock.unlock(PIN).await.unwrap());

        let SyncedLock::Meta(meta) = synced_lock(&db).await.unwrap() else {
            panic!("the unlock did not name the lock");
        };
        assert!(verify_hash(PIN, &meta.hash));
        assert_eq!((meta.kind, meta.hint), (None, None));
        assert_eq!(lock.require_open().unwrap().1, "theirs");
        db.close().await;
    }

    /// 5.0 makes a key row that names its lock, or names none.
    #[tokio::test]
    async fn a_row_made_here_always_says_what_wraps_it() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        assert_eq!(synced_lock(&db).await.unwrap(), SyncedLock::NoRow);
        lock.ensure_key().await.unwrap();
        assert_eq!(synced_lock(&db).await.unwrap(), SyncedLock::Default);

        let (other, _other_dir) = pool().await;
        let fresh = Lock::new(other.clone());
        fresh.open_default().await.unwrap();
        let recovery = fresh
            .set(
                Some(PIN.into()),
                None,
                Some("pin".into()),
                Some(" hint ".into()),
            )
            .await
            .unwrap();
        assert!(recovery.is_some());
        let SyncedLock::Meta(meta) = synced_lock(&other).await.unwrap() else {
            panic!("the first set made no row with its lock");
        };
        assert_eq!(
            (meta.kind.as_deref(), meta.hint.as_deref()),
            (Some("pin"), Some("hint"))
        );
        db.close().await;
        other.close().await;
    }

    /// A wrong `current` of `set` and a wrong secret of `verify` count as
    /// wrong secrets of `unlock`: after the third, whichever asked, the
    /// next secret is not looked at before its wait is over — the right one
    /// neither — and the wait grows with every further wrong one. Activity
    /// forgives none of them, the right secret all. (Pq-plan §11, row 113;
    /// the clock is the test's: nothing waits.)
    #[tokio::test]
    async fn wrong_secrets_of_set_and_verify_are_counted_and_cost_a_growing_wait() {
        let (db, _dir) = pool().await;
        let (now, time) = testing::clock(1_000_000);
        let lock = Lock::new(db.clone()).with_clock(time);
        lock.open_default().await.unwrap();
        lock.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        for _ in 0..2 {
            assert_eq!(
                lock.set(Some("5555".into()), Some("0000".into()), None, None)
                    .await
                    .unwrap_err(),
                Error::other(ERR_CURRENT)
            );
        }
        assert_eq!(
            lock.verify("0000").await.unwrap_err(),
            Error::other(ERR_WRONG)
        );
        lock.touch();
        assert_eq!(lock.failures(Scope::Lock).await, 3);

        // The wait of the third: nothing is looked at, nothing is counted.
        assert_eq!(lock.verify(PIN).await.unwrap_err(), Error::Wait(1));
        assert_eq!(
            lock.set(Some("5555".into()), Some(PIN.into()), None, None)
                .await
                .unwrap_err(),
            Error::Wait(1)
        );
        lock.lock();
        assert_eq!(lock.unlock(PIN).await.unwrap_err(), Error::Wait(1));
        assert!(lock.status().await.locked);
        assert_eq!(lock.failures(Scope::Lock).await, 3);

        // Each further wrong secret waits longer.
        let mut at = 1_000_000;
        for (failed, wait) in [(4, 5), (5, 30), (6, 60), (7, 300), (8, 900), (9, 900)] {
            at += attempts::wait_after(failed - 1);
            now.store(at - 1, Ordering::SeqCst);
            assert_eq!(lock.unlock("1111").await.unwrap_err(), Error::Wait(1));
            now.store(at, Ordering::SeqCst);
            assert_eq!(
                lock.unlock("1111").await.unwrap_err(),
                Error::other(ERR_WRONG)
            );
            assert_eq!(lock.failures(Scope::Lock).await, failed);
            assert_eq!(lock.unlock(PIN).await.unwrap_err(), Error::Wait(wait));
        }

        // The right secret, once the wait is over, forgives them all.
        now.store(at + 900, Ordering::SeqCst);
        assert!(lock.unlock(PIN).await.unwrap());
        assert_eq!(lock.failures(Scope::Lock).await, 0);
        assert_eq!(
            lock.verify("0000").await.unwrap_err(),
            Error::other(ERR_WRONG)
        );
        lock.verify(PIN).await.unwrap();
        assert_eq!(lock.failures(Scope::Lock).await, 0);
        db.close().await;
    }

    /// The count of wrong secrets is in the data file: closing the app
    /// forgives nothing and the wait runs on while it is closed. Without
    /// a lock there is nothing to count.
    #[tokio::test]
    async fn a_restart_keeps_the_wrong_secrets_and_their_wait() {
        let (db, _dir) = pool().await;
        let (now, time) = testing::clock(500);
        let lock = Lock::new(db.clone()).with_clock(time.clone());
        lock.open_default().await.unwrap();
        assert!(
            !lock.unlock("0000").await.unwrap(),
            "no lock: nothing to open"
        );
        assert_eq!(lock.failures(Scope::Lock).await, 0);
        lock.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        lock.lock();
        for _ in 0..3 {
            assert!(lock.unlock("0000").await.is_err());
        }
        now.store(501, Ordering::SeqCst);
        assert!(lock.unlock("0000").await.is_err());
        drop(lock);

        let restarted = Lock::new(db.clone()).with_clock(time);
        restarted.open_default().await.unwrap();
        assert_eq!(restarted.failures(Scope::Lock).await, 4);
        assert_eq!(restarted.unlock(PIN).await.unwrap_err(), Error::Wait(5));
        assert!(restarted.status().await.locked);
        now.store(506, Ordering::SeqCst);
        assert!(restarted.unlock(PIN).await.unwrap());
        assert_eq!(restarted.failures(Scope::Lock).await, 0);
        db.close().await;
    }

    #[tokio::test]
    async fn the_lock_is_set_changed_and_taken_off_with_the_key_kept() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let (key, vault_id) = lock.ensure_key().await.unwrap();
        let probe = encrypt_field(&key, "p", "password", "x").unwrap();

        assert!(lock
            .set(Some("12".into()), None, Some("pin".into()), None)
            .await
            .is_err());
        assert!(lock
            .set(Some("12ab".into()), None, Some("pin".into()), None)
            .await
            .is_err());
        lock.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        assert_eq!(
            lock.set(Some("5555".into()), Some("0000".into()), None, None)
                .await
                .unwrap_err()
                .to_string(),
            ERR_CURRENT
        );
        lock.set(
            Some("secret words".into()),
            Some(PIN.into()),
            None,
            Some("song".into()),
        )
        .await
        .unwrap();
        let status = lock.status().await;
        assert_eq!(
            (status.kind.as_str(), status.hint.as_deref()),
            ("password", Some("song"))
        );
        lock.lock();
        assert!(lock.unlock(PIN).await.is_err());
        assert!(lock.unlock("secret words").await.unwrap());
        assert_eq!(lock.require_open().unwrap().1, vault_id);

        lock.set(None, Some("secret words".into()), None, None)
            .await
            .unwrap();
        assert_eq!(synced_lock(&db).await.unwrap(), SyncedLock::Default);
        assert!(!lock.enabled().await);
        let (open, still) = lock.require_open().unwrap();
        assert_eq!(still, vault_id);
        assert_eq!(decrypt_field(&open, "p", "password", &probe).unwrap(), "x");
        db.close().await;
    }

    /// The first lock issues the Recovery Key of 12 words (version 2); a
    /// forgotten secret is replaced with the words, and the words stay: the
    /// same wrap, the same version, nothing a code could do.
    #[tokio::test]
    async fn the_recovery_key_of_12_words_sets_a_new_secret_and_stays() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let words = lock
            .set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap()
            .expect("recovery key");
        assert_eq!(words.split(' ').count(), 12);
        let status = lock.status().await;
        assert!(status.has_recovery);
        assert_eq!(status.recovery_version, Some(RECOVERY_VERSION_WORDS));
        let wrap_before: (String, String, i64) = sqlx::query_as(
            "SELECT recovery_salt, recovery_wrapped_key, recovery_version FROM password_vault",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(wrap_before.2, 2);
        lock.lock();

        // A code, wrong words, right words.
        assert_eq!(
            lock.recovery_check("0000-0000").await.unwrap_err(),
            Error::RecoveryInvalid
        );
        assert_eq!(
            lock.recovery_check(&recovery::generate()).await.unwrap_err(),
            Error::RecoveryInvalid
        );
        lock.recovery_check(&words.to_uppercase()).await.unwrap();

        // The old path is closed for a row of version 2, before any KDF.
        assert_eq!(
            lock.recover(&words, "7777".into(), Some("pin".into()), None)
                .await
                .unwrap_err(),
            Error::other(ERR_RECOVERY_V2)
        );
        assert!(lock.status().await.locked);

        lock.recover_keep(&words, "7777".into(), Some("pin".into()), None)
            .await
            .unwrap();
        assert!(!lock.status().await.locked);
        let wrap_after: (String, String, i64) = sqlx::query_as(
            "SELECT recovery_salt, recovery_wrapped_key, recovery_version FROM password_vault",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(wrap_after, wrap_before, "recover_keep changed the second wrap");
        lock.recovery_check(&words).await.unwrap();
        lock.lock();
        assert!(lock.unlock(PIN).await.is_err());
        assert!(lock.unlock("7777").await.unwrap());

        // No regeneration of a version 2 key outside the reissue flow.
        assert_eq!(
            lock.recovery_regenerate("7777").await.unwrap_err(),
            Error::other(ERR_REGENERATE_V2)
        );
        assert!(lock.recovery_regenerate("0000").await.is_err());
        lock.recovery_check(&words).await.unwrap();
        db.close().await;
    }

    /// A row a client wrote before C3 (or 4.0.7): the second wrap is a code
    /// of 24 chars and the column holds its default. The code still opens
    /// it; `recover` replaces it with the words, and the row is of version 2
    /// from then on; words against a row of version 1 fail like a wrong code.
    #[tokio::test]
    async fn a_row_of_version_1_recovers_with_its_code_and_moves_to_words() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let (key, vault_id) = lock.require_open().unwrap();
        // The wrap 4.0.7 would have written, under its own code.
        sqlx::query("UPDATE password_vault SET recovery_version = 1")
            .execute(&db)
            .await
            .unwrap();
        let code = testing::install_recovery_v1(&db, &key, &vault_id).await;
        assert_eq!(lock.status().await.recovery_version, Some(RECOVERY_VERSION_CODE));
        lock.lock();

        let (_, words_elsewhere) = recovery::generate_words();
        assert_eq!(
            lock.recovery_check(&words_elsewhere).await.unwrap_err(),
            Error::RecoveryInvalid
        );
        assert_eq!(
            lock.recover_keep(&code, "7777".into(), Some("pin".into()), None)
                .await
                .unwrap_err(),
            Error::RecoveryInvalid
        );
        lock.recovery_check(&code).await.unwrap();
        let words = lock
            .recover(&code, "7777".into(), Some("pin".into()), None)
            .await
            .unwrap()
            .expect("the words that replace the code");
        assert!(!lock.status().await.locked);
        assert_eq!(words.split(' ').count(), 12);
        assert_eq!(lock.status().await.recovery_version, Some(RECOVERY_VERSION_WORDS));
        assert_eq!(
            lock.recovery_check(&code).await.unwrap_err(),
            Error::RecoveryInvalid
        );
        lock.recovery_check(&words).await.unwrap();

        // `recovery_regenerate` of a row of version 1 hands out the words as well.
        testing::install_recovery_v1(&db, &key, &vault_id).await;
        sqlx::query("UPDATE password_vault SET recovery_version = 1")
            .execute(&db)
            .await
            .unwrap();
        let regenerated = lock.recovery_regenerate("7777").await.unwrap();
        assert_eq!(regenerated.split(' ').count(), 12);
        assert_eq!(lock.status().await.recovery_version, Some(RECOVERY_VERSION_WORDS));
        lock.recovery_check(&regenerated).await.unwrap();
        db.close().await;
    }

    /// Review of pq/lock-rescue, m2: the wrong secrets counted were guesses
    /// at one lock. When sync brings the row of another lock, or a wipe
    /// removes the lock and a new one is set, the count is of nothing: the
    /// first secret for the new lock is looked at, with no wait left over.
    /// The status of an ordinarily closed lock shows nothing unread.
    #[tokio::test]
    async fn the_wrong_secrets_of_a_lock_do_not_outlive_it() {
        let (db, _dir) = pool().await;
        let (_now, time) = testing::clock(1_000);
        let lock = Lock::new(db.clone()).with_clock(time);
        lock.open_default().await.unwrap();
        lock.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        lock.secret_box("messenger")
            .put("identity.nsec", b"the key")
            .await
            .unwrap();
        lock.lock();
        assert!(
            !lock.status().await.secrets_unread,
            "an ordinarily closed lock: its own secret reads everything"
        );
        for _ in 0..3 {
            assert!(lock.unlock("0000").await.is_err());
        }
        assert_eq!(lock.unlock(PIN).await.unwrap_err(), Error::Wait(1));

        // The row of another device, behind another PIN, comes by sync.
        replaced_by_a_row_behind_another_pin(&db, &lock).await;
        lock.refresh_after_sync().await;
        assert_eq!(lock.failures(Scope::Lock).await, 0);
        assert!(
            lock.unlock("2222").await.unwrap(),
            "no wait of the lock that went"
        );

        // A wipe removes the lock; the one set after it starts clean.
        lock.lock();
        for _ in 0..3 {
            assert!(lock.unlock("0000").await.is_err());
        }
        assert_eq!(lock.unlock("2222").await.unwrap_err(), Error::Wait(1));
        lock.wipe().await.unwrap();
        assert_eq!(lock.failures(Scope::Lock).await, 0);
        lock.set(Some("3333".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        lock.lock();
        assert!(lock.unlock("3333").await.unwrap());
        db.close().await;
    }

    /// The row of another device, behind the PIN `2222`, takes the place of
    /// this device's while it is locked, as sync does it: the wrap of the
    /// key in use is kept first. Returns the key of the new row.
    async fn replaced_by_a_row_behind_another_pin(db: &Pool<Sqlite>, lock: &Lock) -> SecretKey {
        lock.lock();
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(db)
            .await
            .unwrap();
        let theirs = key_row(db, "theirs", "2222").await;
        let meta = LockMeta {
            hash: hash_password("2222").unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        store_lock_meta(db, "theirs", Some(&meta)).await.unwrap();
        theirs
    }

    /// Pq-plan §11, row 131 (c): the Recovery Key of an account wraps the
    /// key of every lock of it. A synced row behind another PIN replaced
    /// this device's, and what the device kept (the post-quantum secret of
    /// the account) stays under the replaced key. A person who remembers
    /// neither PIN recovers with the 12 words: they open the row — and the
    /// kept wrap of the replaced key, so the value is back, not left to
    /// wait for a PIN nobody knows.
    #[tokio::test]
    async fn the_words_of_a_recovery_open_the_replaced_keys_they_wrap() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let (entropy, words) = recovery::generate_words();
        let prepared = lock.recovery_prepare_v2(PIN, &entropy).await.unwrap();
        lock.recovery_store_v2(&prepared).await.unwrap();
        let messenger = lock.secret_box("messenger");
        messenger.put("identity.pq", b"the secret").await.unwrap();

        let theirs = replaced_by_a_row_behind_another_pin(&db, &lock).await;
        let wrap = vault::prepare_recovery_with(&theirs, "theirs", &entropy)
            .await
            .unwrap();
        vault::store_recovery(&db, &wrap).await.unwrap();
        lock.refresh_after_sync().await;
        assert_eq!(lock.closed_keys().await.unwrap(), 1);

        lock.recover_keep(&words, "7777".into(), Some("pin".into()), None)
            .await
            .unwrap();
        assert!(!lock.status().await.locked);
        assert_eq!(lock.require_open().unwrap().1, "theirs");
        assert_eq!(
            lock.closed_keys().await.unwrap(),
            0,
            "the words opened the kept wrap"
        );
        assert_eq!(
            messenger
                .read("identity.pq")
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            b"the secret"
        );
        assert!(!lock.status().await.secrets_unread);
        db.close().await;
    }

    /// The same with a recovery code of version 1 (`recover`): the code
    /// that opened the row opens the kept wrap made under it, though the
    /// row itself moves to new words. A kept key under another recovery
    /// key stays kept, and the recovery stands.
    #[tokio::test]
    async fn the_code_of_a_recovery_opens_the_replaced_keys_it_wraps() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let (key, vault_id) = lock.require_open().unwrap();
        sqlx::query("UPDATE password_vault SET recovery_version = 1")
            .execute(&db)
            .await
            .unwrap();
        let code = testing::install_recovery_v1(&db, &key, &vault_id).await;
        let messenger = lock.secret_box("messenger");
        messenger.put("nsec", b"the messenger key").await.unwrap();

        let theirs = replaced_by_a_row_behind_another_pin(&db, &lock).await;
        testing::install_recovery_v1_under(&db, &theirs, "theirs", &code).await;
        lock.refresh_after_sync().await;
        assert_eq!(lock.closed_keys().await.unwrap(), 1);

        lock.recover(&code, "7777".into(), Some("pin".into()), None)
            .await
            .unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 0);
        assert_eq!(
            messenger.read("nsec").await.unwrap().unwrap().as_slice(),
            b"the messenger key"
        );

        // A row under another code replaces this one: its code opens the
        // row and not the kept wrap, which waits on.
        messenger.put("nsec", b"again").await.unwrap();
        lock.lock();
        lock.keep_replaced_key(Some("third")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        let third = key_row(&db, "third", "3333").await;
        let meta = LockMeta {
            hash: hash_password("3333").unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        store_lock_meta(&db, "third", Some(&meta)).await.unwrap();
        let other_code = testing::install_recovery_v1(&db, &third, "third").await;
        lock.refresh_after_sync().await;
        lock.recover(&other_code, "8888".into(), Some("pin".into()), None)
            .await
            .unwrap();
        assert!(!lock.status().await.locked);
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        assert!(lock.status().await.secrets_unread);
        db.close().await;
    }

    /// The reissue flow of the module `cloud`: the wrap under a key it drew
    /// is prepared in memory and written in one step; between the two the
    /// old words still open the row, after it the new ones do.
    #[tokio::test]
    async fn a_wrap_under_a_given_key_is_prepared_in_memory_and_stored_at_once() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let old = lock
            .set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap()
            .expect("recovery key");
        let (entropy, words) = recovery::generate_words();

        assert!(lock.recovery_prepare_v2("0000", &entropy).await.is_err());
        let prepared = lock.recovery_prepare_v2(PIN, &entropy).await.unwrap();
        assert_eq!(prepared.words(), words.as_str());
        assert_eq!(prepared.vault_id(), lock.require_open().unwrap().1);
        assert!(!format!("{prepared:?}").contains(words.split(' ').next().unwrap()));
        lock.recovery_check(&old).await.unwrap();
        assert_eq!(
            lock.recovery_check(&words).await.unwrap_err(),
            Error::RecoveryInvalid
        );

        let mut events = lock.subscribe();
        lock.recovery_store_v2(&prepared).await.unwrap();
        assert_eq!(drain(&mut events), [Event::Changed]);
        lock.recovery_check(&words).await.unwrap();
        assert_eq!(
            lock.recovery_check(&old).await.unwrap_err(),
            Error::RecoveryInvalid
        );
        assert_eq!(lock.status().await.recovery_version, Some(RECOVERY_VERSION_WORDS));

        // A wrap prepared for a row that is gone (a reset of a mismatch
        // over the same data file) is not written.
        let (other_entropy, _) = recovery::generate_words();
        let stale = lock.recovery_prepare_v2(PIN, &other_entropy).await.unwrap();
        let other = mismatched(&db, PIN).await;
        other.reset(PIN, true, |_| Box::pin(async { Ok(()) })).await.unwrap();
        assert!(lock.recovery_store_v2(&stale).await.is_err());
        assert!(other.recovery_store_v2(&stale).await.is_err());
        db.close().await;
    }

    /// Review round 6, 1: a reset leaves the new row without a second
    /// wrap, and the next change of the PIN issued words of the lock's own
    /// — while the Recovery Key of the cloud, carried in its box, stayed
    /// another one. The holder of that key puts the wrap back without the
    /// secret of the lock: its words open the row, and a change of the PIN
    /// issues none. A wrap in place is never replaced this way, and a
    /// closed lock writes nothing.
    #[tokio::test]
    async fn the_second_wrap_is_put_back_under_a_key_at_hand_only_where_the_row_has_none() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let (entropy, words) = recovery::generate_words();
        assert!(
            !lock.recovery_restore_v2(&entropy).await.unwrap(),
            "no lock: no wrap to make"
        );
        let own = lock
            .set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap()
            .expect("recovery key");
        assert!(
            !lock.recovery_restore_v2(&entropy).await.unwrap(),
            "a wrap in place is not replaced"
        );
        lock.recovery_check(&own).await.unwrap();

        // A reset (of a mismatch, the only one there is) makes the new row.
        let lock = mismatched(&db, PIN).await;
        lock.reset(PIN, true, |_| Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        assert_eq!(lock.status().await.recovery_version, None);
        assert!(!lock.has_recovery().await.unwrap());
        let mut events = lock.subscribe();
        assert!(lock.recovery_restore_v2(&entropy).await.unwrap());
        assert_eq!(drain(&mut events), [Event::Changed]);
        assert!(lock.has_recovery().await.unwrap());
        assert_eq!(
            lock.status().await.recovery_version,
            Some(RECOVERY_VERSION_WORDS)
        );
        lock.recovery_check(&words).await.unwrap();
        assert!(!lock.recovery_restore_v2(&entropy).await.unwrap(), "once");

        let issued = lock
            .set(
                Some("1357".into()),
                Some(PIN.into()),
                Some("pin".into()),
                None,
            )
            .await
            .unwrap();
        assert_eq!(issued, None, "the lock issues no words of its own");
        lock.recovery_check(&words).await.unwrap();

        // A wrap that came while this one was made stays: here the
        // reissue of the cloud stored its own.
        let lock = mismatched(&db, "1357").await;
        lock.reset("1357", true, |_| Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        let lock = std::sync::Arc::new(lock);
        let (theirs, their_words) = recovery::generate_words();
        let pause = lock.pause(testing::PAUSE_RESTORE);
        let putting = {
            let (lock, entropy) = (lock.clone(), entropy.clone());
            tokio::spawn(async move { lock.recovery_restore_v2(&entropy).await })
        };
        pause.reached.notified().await;
        let prepared = lock.recovery_prepare_v2("1357", &theirs).await.unwrap();
        lock.recovery_store_v2(&prepared).await.unwrap();
        pause.go.notify_one();
        assert!(
            !putting.await.unwrap().unwrap(),
            "not over a wrap that came"
        );
        lock.unpause(testing::PAUSE_RESTORE);
        lock.recovery_check(&their_words).await.unwrap();

        // Behind a closed lock nothing is written.
        let lock = mismatched(&db, "1357").await;
        lock.reset("1357", true, |_| Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        lock.lock();
        assert_eq!(
            lock.recovery_restore_v2(&entropy).await.unwrap_err(),
            Error::VaultLocked
        );
        assert_eq!(lock.status().await.recovery_version, None);
        db.close().await;
    }

    /// The column comes by the schema step with its default: a data file of
    /// 5.x before C3 opens, and its row is of version 1.
    #[tokio::test]
    async fn the_version_column_is_added_by_the_schema_step_with_its_default() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite:{}?mode=rwc", dir.path().join("app.db").display());
        let db = sqlx::sqlite::SqlitePoolOptions::new()
            .connect(&url)
            .await
            .unwrap();
        for step in &SCHEMA_STEPS[..2] {
            sqlx::query(*step).execute(&db).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO password_vault (id, vault_id, kdf_salt, kdf_memory, kdf_iterations,
             kdf_parallelism, wrapped_key, created_at, updated_at, recovery_salt, recovery_wrapped_key)
             VALUES ('default', 'v', 's', 8, 1, 1, 'w', 't', 't', 'rs', 'rw')",
        )
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(SCHEMA_STEPS[2]).execute(&db).await.unwrap();
        let version: i64 = sqlx::query_scalar("SELECT recovery_version FROM password_vault")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(version, 1);
        assert_eq!(
            vault::recovery_version(&db).await.unwrap(),
            Some(RECOVERY_VERSION_CODE)
        );
        assert!(SYNC_TABLE.columns.contains(&"recovery_version"));
        db.close().await;
    }

    #[tokio::test]
    async fn the_lock_tells_what_happens_to_it() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let mut events = lock.subscribe();

        lock.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        assert_eq!(drain(&mut events), [Event::Unlocked]);
        lock.lock();
        assert_eq!(drain(&mut events), [Event::Locked]);
        assert!(lock.unlock("0000").await.is_err());
        assert_eq!(drain(&mut events), []);
        assert!(lock.unlock(PIN).await.unwrap());
        assert_eq!(drain(&mut events), [Event::Unlocked]);

        // The timeout closes an idle session; without a timeout nothing does.
        assert!(!lock.tick());
        lock.session.idle_for(Duration::from_secs(6 * 60));
        lock.set_timeout(0);
        assert!(!lock.tick());
        lock.set_timeout(5);
        assert!(lock.tick());
        assert_eq!(drain(&mut events), [Event::Locked]);
        assert!(lock.status().await.locked);
        assert_eq!(lock.require_open().unwrap_err(), Error::VaultLocked);
        assert!(!lock.tick());

        // A touch keeps an open session open, and opens none.
        lock.touch();
        assert!(lock.status().await.locked);
        assert!(lock.unlock(PIN).await.unwrap());
        lock.session.idle_for(Duration::from_secs(6 * 60));
        lock.touch();
        assert!(!lock.tick());

        // A synced row with another lock closes the session.
        let other = LockMeta {
            hash: hash_password("7777").unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        drain(&mut events);
        let vault_id = key_id(&db).await.unwrap().unwrap();
        store_lock_meta(&db, &vault_id, Some(&other)).await.unwrap();
        lock.refresh_after_sync().await;
        assert_eq!(drain(&mut events), [Event::Locked, Event::Changed]);
        assert!(lock.status().await.locked);
        db.close().await;
    }

    #[tokio::test]
    async fn a_synced_row_that_says_nothing_takes_the_lock_of_the_open_session() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(
            Some(PIN.into()),
            None,
            Some("pin".into()),
            Some("hint".into()),
        )
        .await
        .unwrap();
        let before = synced_lock(&db).await.unwrap();
        // A peer of 4.0.7 rewrote the row with the same wrap and no lock fields.
        sqlx::query(
            "UPDATE password_vault SET lock_hash = NULL, lock_kind = NULL, lock_hint = NULL",
        )
        .execute(&db)
        .await
        .unwrap();
        let mut events = lock.subscribe();

        lock.refresh_after_sync().await;

        assert_eq!(synced_lock(&db).await.unwrap(), before);
        assert_eq!(drain(&mut events), [Event::Changed]);
        assert!(!lock.status().await.locked);
        assert!(lock.require_open().is_ok());
        db.close().await;
    }

    /// A restore whose row did not open installs the key of the escrow:
    /// the row is made anew around that key under the new PIN, its second
    /// wrap under the words of the restore, and what another device
    /// encrypted under the key still reads; the boxes are emptied.
    #[tokio::test]
    async fn the_key_of_the_escrow_is_installed_as_the_lock_of_a_restore() {
        let (db_a, _dir_a) = pool().await;
        let a = Lock::new(db_a.clone());
        a.open_default().await.unwrap();
        a.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let (key, vault_id) = a.require_open().unwrap();
        let field = encrypt_field(&key, "row-1", "password", "hunter2").unwrap();
        db_a.close().await;

        let (db, _dir) = pool().await;
        let b = Lock::new(db.clone());
        b.open_default().await.unwrap();
        b.secret_box("messenger").put("x", b"old").await.unwrap();
        let mut events = b.subscribe();
        let (entropy, words) = recovery::generate_words();
        assert!(b
            .install_key(key.clone_key(), &vault_id, &entropy, "12".into(), Some("pin".into()), None)
            .await
            .unwrap_err()
            .to_string()
            .contains("at least 4"));
        b.install_key(key.clone_key(), &vault_id, &entropy, "7777".into(), Some("pin".into()), None)
            .await
            .unwrap();

        assert_eq!(drain(&mut events), [Event::Reset]);
        let (open, id) = b.require_open().unwrap();
        assert_eq!(id, vault_id);
        assert_eq!(decrypt_field(&open, "row-1", "password", &field).unwrap(), "hunter2");
        assert!(b.secret_box("messenger").get("x").await.unwrap().is_none());
        assert_eq!(b.status().await.recovery_version, Some(RECOVERY_VERSION_WORDS));
        b.recovery_check(&words).await.unwrap();
        b.lock();
        assert!(b.unlock(PIN).await.unwrap_err().is_wrong_secret());
        assert!(b.unlock("7777").await.unwrap());
        assert!(Error::other(ERR_CURRENT).is_wrong_secret());
        assert!(!Error::RecoveryInvalid.is_wrong_secret());
        db.close().await;
    }

    /// The fork of words (platform-spec 8.1, `recovery_holder`): while the
    /// recovery is held by the Recovery Key of the account the lock makes
    /// no words of its own — not at the first PIN, not at a change of it,
    /// not on the button of its settings — and the row stays without a
    /// second wrap until the key of the account is wrapped around it. A
    /// row nobody holds issues its words as before.
    #[tokio::test]
    async fn a_held_row_gets_no_words_of_the_lock() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        assert!(!lock.status().await.recovery_held);
        let mut events = lock.subscribe();
        // An account without a lock whose words were issued: the row is
        // made and says who holds its recovery.
        assert!(lock.recovery_hold().await.unwrap());
        assert_eq!(drain(&mut events), [Event::Changed]);
        assert!(!lock.recovery_hold().await.unwrap(), "said already");
        assert!(lock.recovery_held().await.unwrap());

        // The first PIN: no words, no second wrap.
        let words = lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.unwrap();
        assert_eq!(words, None);
        let status = lock.status().await;
        assert!(status.enabled && status.recovery_held && !status.has_recovery);
        // The button «new recovery key» of the settings of the lock.
        assert_eq!(lock.recovery_regenerate(PIN).await.unwrap_err(), Error::RecoveryHeld);
        assert!(lock.recovery_regenerate("0000").await.unwrap_err().is_wrong_secret());
        assert!(!lock.has_recovery().await.unwrap());

        // The key of the account takes the place that was kept for it.
        let (rk, account_words) = recovery::generate_words();
        assert_eq!(lock.recovery_is_under(&rk).await.unwrap(), None);
        assert!(lock.recovery_restore_v2(&rk).await.unwrap());
        assert_eq!(lock.recovery_is_under(&rk).await.unwrap(), Some(true));
        let (other, _) = recovery::generate_words();
        assert_eq!(lock.recovery_is_under(&other).await.unwrap(), Some(false));
        lock.recovery_check(&account_words).await.unwrap();
        // A change of the PIN afterwards hands out nothing either.
        let words = lock.set(Some("7777".into()), Some(PIN.into()), Some("pin".into()), None).await.unwrap();
        assert_eq!(words, None);
        lock.recovery_check(&account_words).await.unwrap();
        db.close().await;

        // Nobody holds the recovery: the lock issues its own words.
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let words = lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.unwrap().expect("words");
        assert_eq!(words.split(' ').count(), 12);
        let status = lock.status().await;
        assert!(status.has_recovery && !status.recovery_held);
        db.close().await;
    }

    /// What a reset of a true mismatch deletes is under the key of the row
    /// — pass deletes those passwords, and the deletes reach every device —
    /// and the recovery key of the row would read it: while the row has
    /// one, the reset is refused with `RecoveryUnused`, the row and
    /// everything under it untouched, until the person says it is not to
    /// be had (2026-12-09, as the give-up asks). A reset that carries the
    /// key of the row (another device changed the PIN while this one held
    /// the key) loses nothing under it and asks nothing. The status asks
    /// the screen for the word by the same rule (`asks_recovery`): never
    /// where the reset would not ask it.
    #[tokio::test]
    async fn a_reset_of_a_true_mismatch_asks_for_the_recovery_key_first() {
        let row = |db: Pool<Sqlite>| async move {
            let row: (String, String) =
                sqlx::query_as("SELECT vault_id, wrapped_key FROM password_vault")
                    .fetch_one(&db)
                    .await
                    .unwrap();
            row
        };
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap()
            .expect("recovery key");
        let lock = mismatched(&db, PIN).await;
        let before = row(db.clone()).await;
        assert!(lock.status().await.has_recovery);
        // A clear that ran would come back as its own error.
        assert_eq!(
            lock.reset(PIN, false, |_| Box::pin(async { Err(Error::other("cleared")) }))
                .await
                .unwrap_err(),
            Error::RecoveryUnused
        );
        assert_eq!(row(db.clone()).await, before);
        let status = lock.status().await;
        assert!(status.vault == "mismatch" && status.has_recovery, "{status:?}");
        assert!(status.asks_recovery, "the screen asks what the reset asks");

        lock.reset(PIN, true, |_| Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        assert_ne!(row(db.clone()).await.0, before.0);
        let status = lock.status().await;
        assert!(status.vault == "ok" && !status.has_recovery, "{status:?}");
        assert!(!status.asks_recovery);
        db.close().await;

        // The key of the row at hand: another device changed the PIN.
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some(PIN.into()), None, Some("pin".into()), None)
            .await
            .unwrap()
            .expect("recovery key");
        let hash: Option<String> = sqlx::query_scalar("SELECT lock_hash FROM password_vault")
            .fetch_one(&db)
            .await
            .unwrap();
        let theirs = Lock::new(db.clone());
        theirs.open_default().await.unwrap();
        assert!(theirs.unlock(PIN).await.unwrap());
        theirs
            .set(Some("9999".into()), Some(PIN.into()), Some("pin".into()), None)
            .await
            .unwrap();
        sqlx::query("UPDATE password_vault SET lock_hash = ?")
            .bind(hash)
            .execute(&db)
            .await
            .unwrap();
        lock.refresh_after_sync().await;
        let status = lock.status().await;
        assert!(status.vault == "mismatch" && status.has_recovery, "{status:?}");
        // The screen asks no word the reset does not ask (review, round 2, 2).
        assert!(!status.asks_recovery, "the key of the row is held");
        lock.reset(PIN, false, |_| Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        assert_eq!(lock.status().await.vault, "ok");
        db.close().await;
    }

    /// A reset (of a mismatch) makes a new key row: who holds the recovery
    /// goes over to it, so the PIN changed after a reset issues no words beside the
    /// account's. `wipe` removes the row and the word with it; a release
    /// gives the lock its own words back.
    #[tokio::test]
    async fn a_reset_carries_the_holder_and_a_release_takes_it_back() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.unwrap().expect("own words");
        // The words of the account take the place of the lock's (step 6).
        let (rk, _) = recovery::generate_words();
        let prepared = lock.recovery_prepare_v2(PIN, &rk).await.unwrap();
        lock.recovery_store_v2(&prepared).await.unwrap();
        assert!(lock.status().await.recovery_held, "a wrap under a key of the account says who holds");

        let lock = mismatched(&db, PIN).await;
        lock.reset(PIN, true, |_| Box::pin(async { Ok(()) })).await.unwrap();
        let status = lock.status().await;
        assert!(status.recovery_held && !status.has_recovery, "{status:?}");
        let words = lock.set(Some("7777".into()), Some(PIN.into()), Some("pin".into()), None).await.unwrap();
        assert_eq!(words, None, "no words of the lock after a reset of a held row");
        assert_eq!(lock.recovery_regenerate("7777").await.unwrap_err(), Error::RecoveryHeld);

        // The account is gone: the lock is on its own again.
        let mut events = lock.subscribe();
        assert!(lock.recovery_release().await.unwrap());
        assert_eq!(drain(&mut events), [Event::Changed]);
        assert!(!lock.recovery_release().await.unwrap());
        let words = lock.set(Some(PIN.into()), Some("7777".into()), Some("pin".into()), None).await.unwrap();
        assert_eq!(words.expect("own words again").split(' ').count(), 12);

        // The key a restore installs is under a key of the account.
        let (key, vault_id) = lock.require_open().unwrap();
        lock.install_key(key, &vault_id, &rk, PIN.into(), Some("pin".into()), None).await.unwrap();
        assert!(lock.status().await.recovery_held);
        lock.wipe().await.unwrap();
        assert!(!lock.status().await.recovery_held);
        db.close().await;
    }

    /// Turning the lock off keeps its second wrap, and a lock set again
    /// opens with the words of before. Where the key of the account is
    /// put in force without a lock, that wrap goes — unless it is under
    /// that key —, and never the wrap of a lock that is set.
    #[tokio::test]
    async fn a_wrap_left_by_a_lock_turned_off_is_dropped_unless_it_is_under_the_key_of_the_account() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let own = lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.unwrap().expect("own words");
        let (rk, account_words) = recovery::generate_words();
        assert!(!lock.recovery_drop_other(&rk).await.unwrap(), "a lock is set: its wrap is its own");
        lock.recovery_check(&own).await.unwrap();
        lock.set(None, Some(PIN.into()), None, None).await.unwrap();
        assert!(lock.has_recovery().await.unwrap(), "turning the lock off keeps the second wrap");

        let mut events = lock.subscribe();
        assert!(lock.recovery_drop_other(&rk).await.unwrap());
        assert_eq!(drain(&mut events), [Event::Changed]);
        assert!(!lock.has_recovery().await.unwrap());
        assert!(!lock.recovery_drop_other(&rk).await.unwrap(), "nothing to drop");
        // The lock set again: the words of before open nothing, and the
        // key of the account takes the place kept for it.
        lock.recovery_hold().await.unwrap();
        assert_eq!(lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.unwrap(), None);
        assert!(lock.recovery_check(&own).await.is_err());
        assert!(lock.recovery_restore_v2(&rk).await.unwrap());
        lock.recovery_check(&account_words).await.unwrap();

        // A wrap under the key of the account stays when the lock is off.
        lock.set(None, Some(PIN.into()), None, None).await.unwrap();
        assert!(!lock.recovery_drop_other(&rk).await.unwrap());
        assert_eq!(lock.recovery_is_under(&rk).await.unwrap(), Some(true));
        // And one under another key of it (retired words) goes.
        let (newer, _) = recovery::generate_words();
        assert!(lock.recovery_drop_other(&newer).await.unwrap());
        assert!(!lock.has_recovery().await.unwrap());
        assert!(lock.recovery_held().await.unwrap(), "who holds the recovery is not touched");
        db.close().await;
    }

    /// «Забыл пароль» with a code of 24 chars on a held row: the new
    /// secret is set and the session opens, the code stays the second
    /// wrap and keeps opening the row, and no words of the lock are made
    /// in its place.
    #[tokio::test]
    async fn a_code_recovers_a_held_row_and_no_words_take_its_place() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.recovery_hold().await.unwrap();
        lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.unwrap();
        let (key, vault_id) = lock.require_open().unwrap();
        // The wrap a client before the Recovery Key wrote, under its code.
        let code = testing::install_recovery_v1(&db, &key, &vault_id).await;
        lock.secret_box("messenger").put("nsec", b"the key").await.unwrap();
        lock.lock();

        let words = lock.recover(&code, "7777".into(), Some("pin".into()), None).await.unwrap();
        assert_eq!(words, None);
        let status = lock.status().await;
        assert!(!status.locked && status.recovery_held);
        assert_eq!(status.recovery_version, Some(RECOVERY_VERSION_CODE));
        assert_eq!(lock.secret_box("messenger").get("nsec").await.unwrap().unwrap().as_slice(), b"the key");
        lock.lock();
        assert!(lock.unlock(PIN).await.is_err());
        lock.recovery_check(&code).await.unwrap();
        assert!(lock.unlock("7777").await.unwrap());
        db.close().await;
    }

    /// A data file the app has not moved to step 5 of the schema (the
    /// share extension opens it as it is): the row reads as held by
    /// nobody, and the status and an unlock work as before the column.
    #[tokio::test]
    async fn a_data_file_before_the_holder_column_reads_as_not_held() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite:{}?mode=rwc", dir.path().join("app.db").display());
        let db = sqlx::sqlite::SqlitePoolOptions::new().connect(&url).await.unwrap();
        let settings = "CREATE TABLE app_settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL)";
        for step in SCHEMA_STEPS[..4].iter().chain([settings].iter()) {
            sqlx::query(*step).execute(&db).await.unwrap();
        }
        assert!(SCHEMA_STEPS[4].contains("recovery_holder"), "step 5 adds the column");
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let words = lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.unwrap();
        assert!(words.is_some());
        let status = lock.status().await;
        assert!(status.enabled && status.has_recovery && !status.recovery_held);
        lock.lock();
        assert!(lock.unlock(PIN).await.unwrap());
        assert!(!lock.recovery_held().await.unwrap());
        db.close().await;
    }

    /// The key row of the lock, its id and its lock hash.
    async fn row_of(db: &Pool<Sqlite>) -> Option<(String, Option<String>)> {
        sqlx::query_as("SELECT vault_id, lock_hash FROM password_vault").fetch_optional(db).await.unwrap()
    }

    /// Another account signs on the device (platform-spec 9.9): the lock of
    /// the account before goes without its secret, the key row gives way
    /// to a fresh key with no lock, and what the boxes keep — the key of
    /// the account of now among it — is read under that key. The wrong
    /// secrets counted, the session, the second wrap and the replaced keys
    /// go with the lock; a closed lock refuses, nothing touched, until it
    /// is opened.
    #[tokio::test]
    async fn the_lock_of_an_account_that_left_goes_and_the_boxes_stay_readable() {
        let (db, _dir) = pool().await;
        let (_now, time) = testing::clock(1_000);
        let lock = Lock::new(db.clone()).with_clock(time);
        lock.open_default().await.unwrap();
        let words = lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.unwrap();
        assert!(words.is_some());
        lock.secret_box("messenger").put("identity.nsec", b"the key of now").await.unwrap();
        let (before, hash) = row_of(&db).await.unwrap();
        assert!(hash.is_some());
        lock.lock();
        assert!(lock.unlock("0000").await.is_err());

        assert_eq!(lock.release().await.unwrap_err(), Error::VaultLocked, "closed: nothing goes unread");
        assert_eq!(row_of(&db).await.unwrap().0, before);
        assert!(lock.status().await.enabled);

        assert!(lock.unlock(PIN).await.unwrap());
        let mut events = lock.subscribe();
        assert!(lock.release().await.unwrap());
        assert_eq!(drain(&mut events), [Event::Reset]);
        let (after, hash) = row_of(&db).await.unwrap();
        assert_ne!(after, before, "a fresh key: nothing of the key before is left");
        assert_eq!(hash, None);
        let status = lock.status().await;
        assert!(!status.enabled && !status.locked && !status.has_recovery && !status.secrets_unread);
        assert_eq!(status.vault, "ok");
        assert_eq!(lock.failures(Scope::Lock).await, 0);
        let kept = lock.secret_box("messenger").get("identity.nsec").await.unwrap().unwrap();
        assert_eq!(kept.as_slice(), b"the key of now");
        assert!(vault::read_setting(&db, vault::REPLACED_KEYS).await.unwrap().is_none());
        assert!(!lock.is_locked().await, "no lock: the vault is open");

        // A lock opened over the same data file after a restart reads it.
        let again = Lock::new(db.clone());
        again.open_default().await.unwrap();
        assert!(!again.is_locked().await);
        let kept = again.secret_box("messenger").get("identity.nsec").await.unwrap().unwrap();
        assert_eq!(kept.as_slice(), b"the key of now");
        db.close().await;
    }

    /// A device whose lock was never set and that has no key row: the
    /// release changes nothing on disk.
    #[tokio::test]
    async fn a_release_without_a_key_row_writes_none() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        assert!(!lock.release().await.unwrap());
        assert!(row_of(&db).await.is_none());
        assert!(!lock.status().await.enabled);
        db.close().await;
    }
}
