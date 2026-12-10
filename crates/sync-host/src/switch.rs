// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Another account on this device (platform-spec 9.9). A vault of Veydan
//! Cloud is of one account: its storage is the account's, every request
//! signed by the identity. When the key goes and another one comes, the
//! binding of before names a vault the storage of the account of now does
//! not hold, and every cycle would end with `vault id mismatch`; the data
//! of every module would stay the data of the account before and go, at
//! the first join, into the vault of the account of now.
//!
//! Nothing of the account before may ever reach the vault of another
//! account (the owner, 2026-12-10: «стирать, в чужой аккаунт ничего не
//! должно уходить»). So the device keeps two records: the account its
//! binding was made for ([`config::VAULT_ACCOUNT_KEY`]: written by a
//! create, a join and every cycle whose storage holds the vault of the
//! binding) and the account whose key last left it ([`PREV_ACCOUNT_KEY`]:
//! written when a key is removed, [`key_left`]). A cycle on the backend
//! `cloud`, or the scheduler without one, that finds another account
//! signing than either names switches before it reads anything; a device
//! with neither record (bound by a build before them) switches when the
//! storage holds another vault, none, or no account of Veydan Cloud for an
//! identity put here after its last cycle that went through
//! ([`on_mismatch`]):
//!
//! 1. every row of the account before goes from the device — every
//!    module's, synced, changed or made here since the last sync alike:
//!    the handlers forget theirs ([`crate::Handler::forget`]), the rows of
//!    the registered tables go as a tombstone of the vault would remove
//!    them. The lock of the account before goes last, once everything
//!    else went: the key row gives way to a fresh key with no lock, and
//!    what is under the key moves to it ([`veydan_lock::Lock::release`]).
//!    Only the preferences of the device ([`crate::Registry::device_setting`])
//!    stay: they are the device's, and a preference reaches the vault of
//!    the next account only when it changes there ([`HOLD_KEY`]). A row
//!    that cannot go now (a browser profile that runs) or a lock that is
//!    closed holds the switch: the device stays bound to the vault before,
//!    joins nothing, and tries again at the interval;
//! 2. the device leaves the vault before (`join::leave`: what it last
//!    synced of each row stays for a join of that vault again);
//! 3. it joins the vault of the account of now by itself when the storage
//!    holds one that opens, taking its lock as a new device does; else — no
//!    vault, no account, a lock set here since the switch, a vault that asks
//!    for a confirmation — the person is shown the step of sync of a first
//!    start ([`Pending::step`]), the same words. A storage
//!    that does not answer is asked again at the interval.
//!
//! The same key coming back finds everything: nothing is removed before
//! another account signs. A storage of the person's own (a folder, S3,
//! WebDAV) is not of an account and never switches. Before the key is
//! removed the messenger asks for a last cycle of the account
//! ([`final_sync`]); a device that cannot finish it is told so and the
//! person chooses: what was not synced then goes nowhere. An account that
//! has no account of Veydan Cloud any more (`no_account`) leaves its
//! binding there, nothing removed, and the key goes: the record of the key
//! that left decides when the next one comes.

use crate::config::{self, build_storage, load_binding, load_config, Account, VaultOpener};
use crate::rows::{delete_row, payload_hash, read_row, read_rows};
use crate::state::{self, RowSyncState};
use crate::system::{SETTING_ENTITY, VAULT_KEY_ENTITY};
use crate::{join, Delete, Deletion, Forgot, Host, Registry, SyncManager, EVENT_STATUS};
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite};
use std::time::Duration;
use veydan_core::{settings, AppError, CmdResult, Core};
use veydan_sync::{Engine, Probe, SyncError};

/// A switch begun and not ended ([`Switch`]): the next cycle, or the
/// scheduler without a binding, goes on with it.
pub const SWITCH_KEY: &str = "sync_account_switch";
/// The join of the vault of the account of now, after a switch
/// ([`Pending`]).
pub const PENDING_KEY: &str = "sync_account_join";
/// The account (hex) whose key last left this device, on the backend
/// `cloud` ([`key_left`]): another key that comes takes its data from the
/// device, whatever the storage answers; the same key coming back finds
/// it all. Gone with the switch that took the data.
pub const PREV_ACCOUNT_KEY: &str = "sync_prev_account";
/// The preferences of the device a switch kept ([`Held`]): the first cycle
/// of the next binding takes them as synced, so the vault of the next
/// account gets one only when it changes on the device.
pub const HOLD_KEY: &str = "sync_switch_held";
/// The refusal of what writes the vault of the binding into what outlives
/// the device (the escrow of the twelve words, a device link) while the
/// binding is not of the account of now: the switch is under way.
pub const WORD_SWITCHING: &str = "sync_account_switching";
/// The refusal of the removal of a key whose account could not sync this
/// device to its vault last ([`final_sync`]).
pub const WORD_UNSYNCED: &str = "sync_account_unsynced";
/// The end of a cycle whose switch waits for what of the account before
/// cannot go now: nothing is sent, and nothing joined, until it went. The
/// reason follows the word: [`WAITS_IN_USE`] or [`WAITS_LOCKED`].
pub const WORD_SWITCH_WAITS: &str = "sync_account_switch_waits";
/// [`WORD_SWITCH_WAITS`]: rows in use on this device (a browser profile
/// that runs) go when they are free.
pub const WAITS_IN_USE: &str = "in_use";
/// [`WORD_SWITCH_WAITS`]: the lock of the account before is closed; it
/// goes, and what is under its key moves, once the app is unlocked
/// (`veydan_lock::Lock::release`).
pub const WAITS_LOCKED: &str = "locked";
/// [`Pending::step`]: the storage of the account of now holds no vault.
pub const STEP_NO_VAULT: &str = "no_vault";
/// [`Pending::step`], and the code of the refusal of vstore
/// (`403 no_account`, spec/vstore.md §2): the account of now has no
/// account of Veydan Cloud, so no storage and no vault there.
pub const STEP_NO_ACCOUNT: &str = "no_account";
/// How long the removal of a key waits for the last cycle of its account.
pub const FINAL_WAIT: Duration = Duration::from_secs(45);
/// How long the leave after a last sync that met `no_account` waits for
/// the slot of the cycle.
const LEAVE_WAIT: Duration = Duration::from_secs(20);
/// The shortest pause between two tries of a join by itself, or of a
/// switch that waits.
const RETRY_MS: i64 = 30_000;

/// A switch under way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switch {
    /// The vault left.
    pub from: String,
    /// The account of now, hex.
    pub account: String,
    /// Since when, ms.
    pub at: i64,
    /// Nothing goes from the device, the binding alone is left: the
    /// account that comes is the one whose data the device holds (a
    /// restore or a link of the same account, [`leave_for`]).
    #[serde(default)]
    pub keep: bool,
    /// The last try that left rows of the account before on the device, ms;
    /// 0 for none.
    #[serde(default)]
    pub tried: i64,
}

/// The device left the vault of the account before and is to join the
/// vault of the account of now: what `sync_status` tells
/// (`account_switch`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// The account of now, hex.
    pub account: String,
    /// When the switch was made, ms: the screens show its step once.
    pub at: i64,
    /// What went from the device.
    #[serde(default)]
    pub forgot: Forgot,
    /// None while the device joins by itself (a storage that does not
    /// answer is asked again); the word of why it does not — no vault, no
    /// account, a lock of its own, a vault that asks for a confirmation —
    /// for the person, who is shown the step of sync of a first start.
    #[serde(default)]
    pub step: Option<String>,
    /// The last try, ms.
    #[serde(default)]
    pub tried: i64,
}

/// A preference of the device a switch kept, and its hash then ([`HOLD_KEY`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub entity: String,
    pub id: String,
    pub hash: String,
}

/// What a cycle on the backend `cloud` does before it reads the storage.
pub(crate) enum Before {
    /// The cycle goes on.
    Go,
    /// The device switched: the cycle ends with these lines.
    Switched(Vec<String>),
}

/// Whose the binding — and the data on the device — is, as the device can
/// tell before it reads the storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whose {
    /// The account of now: a record says so, or nothing says otherwise.
    Own,
    /// Another account's: the record of the binding, or of the key that
    /// left, names another one.
    Other,
    /// No record of either, and the identity was put on this device after
    /// the last cycle that went through: another account's if the storage
    /// holds another vault, none, or no account for it ([`on_mismatch`]).
    Suspect,
}

/// [`Whose`] from the record of the binding, the record of the key that
/// left (`left`), the account of now and the last cycle that went through
/// (unix seconds). The key that left decides first: a binding made for the
/// account of now before the data of another one went (in the moment
/// between) is no reason to keep that data.
pub fn whose(recorded: Option<&str>, left: Option<&str>, account: &Account, last_run: Option<i64>) -> Whose {
    if left.is_some_and(|left| left != account.pubkey) {
        return Whose::Other;
    }
    match recorded {
        Some(recorded) if recorded == account.pubkey => Whose::Own,
        Some(_) => Whose::Other,
        // The key that left is the one that signs again.
        None if left.is_some() => Whose::Own,
        None => match (account.since, last_run) {
            (Some(since), Some(last)) if since > last => Whose::Suspect,
            _ => Whose::Own,
        },
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

async fn last_run(db: &Pool<Sqlite>) -> Option<i64> {
    let at = settings::get(db, "sync_last_run").await?;
    chrono::DateTime::parse_from_rfc3339(&at).ok().map(|t| t.timestamp())
}

/// The account that signs now, as the module `cloud` tells it.
async fn current() -> Option<Account> {
    config::sync_cloud_credentials()?.account().await
}

/// [`Whose`] of the binding of this device, and of its data, for `account`.
pub async fn whose_binding(db: &Pool<Sqlite>, account: &Account) -> Whose {
    let recorded = settings::get(db, config::VAULT_ACCOUNT_KEY).await;
    let left = settings::get(db, PREV_ACCOUNT_KEY).await;
    whose(recorded.as_deref(), left.as_deref(), account, last_run(db).await)
}

/// The key of `account` (hex) left this device: the person removed it, or
/// the deletion of its account of Veydan Cloud took it. On the backend
/// `cloud` the device remembers whose it was ([`PREV_ACCOUNT_KEY`]), so
/// that another key that comes takes the data of this account from the
/// device whatever the storage answers, and the same key coming back
/// finds it all. A storage of the person's own is of no account.
pub async fn key_left(app: &tauri::AppHandle, account: &str) {
    use tauri::Manager;
    let Some(core) = app.try_state::<Core>() else { return };
    if let Err(e) = remember_left(&core.db, account).await {
        eprintln!("sync: the account whose key left is not remembered: {e}");
    }
}

/// [`key_left`] on the database.
pub async fn remember_left(db: &Pool<Sqlite>, account: &str) -> CmdResult<()> {
    if !config::on_cloud(db).await || account.is_empty() {
        return Ok(());
    }
    settings::set(db, PREV_ACCOUNT_KEY, account).await
}

/// Whether what writes the vault of this device into what outlives it —
/// the escrow of the twelve words, a link of a device — may name it for
/// `account`: not while a binding is here and a switch is under way, nor
/// while the binding is, or may be, of another account. A storage of the
/// person's own is of no account, and no binding names nothing. Refused
/// with [`WORD_SWITCHING`]: the cycle settles it by itself.
pub async fn check_own(db: &Pool<Sqlite>, account: &Account) -> CmdResult<()> {
    if !config::on_cloud(db).await {
        return Ok(());
    }
    // No binding: there is no vault to name (the escrow and a link carry
    // none), and a join owed that waits for the person (a storage with no
    // vault, a step skipped) must not hold what the account needs for ever.
    if load_binding(db).await.is_none() {
        return Ok(());
    }
    let switching = settings::get(db, SWITCH_KEY).await.is_some() || settings::get(db, PENDING_KEY).await.is_some();
    if switching || whose_binding(db, account).await != Whose::Own {
        return Err(AppError::other(format!(
            "{WORD_SWITCHING}: the sync vault of this device is not yet the one of this account"
        )));
    }
    Ok(())
}

/// The binding was made (a create, a join) or its vault found in the
/// storage by a cycle: it is of the account that signs now.
pub(crate) async fn record(db: &Pool<Sqlite>) -> CmdResult<()> {
    if !config::on_cloud(db).await {
        return Ok(());
    }
    let Some(account) = current().await else { return Ok(()) };
    if settings::get(db, config::VAULT_ACCOUNT_KEY).await.as_deref() != Some(account.pubkey.as_str()) {
        settings::set(db, config::VAULT_ACCOUNT_KEY, &account.pubkey).await?;
    }
    Ok(())
}

/// A binding was made: the join after a switch is over. Those who heard
/// the binding change while the switch still held what names it outside
/// the device (the escrow) hear it again, now that it is the account's.
pub(crate) async fn bound(db: &Pool<Sqlite>) -> CmdResult<()> {
    let ended = settings::get(db, PENDING_KEY).await.is_some();
    if ended {
        settings::delete(db, PENDING_KEY).await?;
    }
    record(db).await?;
    if ended {
        config::binding_changed();
    }
    Ok(())
}

/// The join after a switch, when there is one.
pub async fn pending(db: &Pool<Sqlite>) -> Option<Pending> {
    settings::get_json(db, PENDING_KEY).await
}

/// Before a cycle reads the storage, and for the scheduler without one: a
/// switch begun goes on; another account than the record of the binding,
/// or of the key that left, names switches. A cycle that goes on takes the
/// preferences a switch kept as synced ([`hold`]).
pub(crate) async fn before(host: &Host<'_>, core: &Core, sync: &SyncManager) -> CmdResult<Before> {
    let db = &core.db;
    if config::on_cloud(db).await {
        let account = current().await;
        if let Some(begun) = settings::get_json::<Switch>(db, SWITCH_KEY).await {
            // Another key than the one the switch was begun for signs now:
            // nothing of before is kept for it.
            let (to, keep) = match &account {
                Some(now) if now.pubkey != begun.account => (now.pubkey.clone(), false),
                _ => (begun.account, begun.keep),
            };
            return run(host, core, sync.registry(), &to, keep).await.map(Before::Switched);
        }
        if let Some(account) = account {
            if whose_binding(db, &account).await == Whose::Other {
                return run(host, core, sync.registry(), &account.pubkey, false).await.map(Before::Switched);
            }
        }
    }
    hold(db, sync.registry()).await?;
    Ok(Before::Go)
}

/// What a storage that does not hold the vault of the binding answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Absent {
    /// Another vault stands in it (`vault id mismatch`).
    Other,
    /// No vault at all (`no vault in this storage`).
    None,
    /// No storage at all: the identity that signs has no account of Veydan
    /// Cloud (`403 no_account`).
    NoAccount,
}

/// Whether `text`, an error of the storage of Veydan Cloud or of a cycle
/// over it, is its refusal `no_account`: the identity that signs has no
/// account there. The word as a whole, wherever the text carries it
/// (`auth: get: 403 Forbidden no_account: … (request …)`).
pub fn no_account(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|word| word == STEP_NO_ACCOUNT)
}

/// [`Absent`] of `e`, when `e` is the answer of a storage that does not
/// hold the vault of the binding.
pub fn absent(e: &AppError) -> Option<Absent> {
    let text = e.to_string();
    if text.contains(&SyncError::VaultMismatch.to_string()) {
        return Some(Absent::Other);
    }
    if text.contains(&SyncError::NoVault.to_string()) {
        return Some(Absent::None);
    }
    no_account(&text).then_some(Absent::NoAccount)
}

/// A cycle on the backend `cloud` found another vault, or none, in the
/// storage (`e`), or no account of Veydan Cloud for the identity, on a
/// device with neither record whose identity was put here after the last
/// cycle that went through (bound by a build before the records, its key
/// changed since its last cycle): it switches, and the data of the account
/// before goes as at any switch. `None`: not such a case, the cycle ends
/// with `e`.
///
/// No vault, or no account, cannot be told from the same account whose key
/// was put here again and whose vault (with its account of Veydan Cloud)
/// was deleted since; what was not synced of it then goes nowhere. The
/// owner's rule wins over that risk (2026-12-10): nothing of an account
/// may reach the vault of another one. The join after it is the person's
/// step [`STEP_NO_VAULT`] or [`STEP_NO_ACCOUNT`]: the step of sync of a
/// first start.
pub(crate) async fn on_mismatch(
    host: &Host<'_>,
    core: &Core,
    sync: &SyncManager,
    e: &AppError,
) -> CmdResult<Option<Vec<String>>> {
    let db = &core.db;
    if absent(e).is_none() || !config::on_cloud(db).await {
        return Ok(None);
    }
    let Some(account) = current().await else { return Ok(None) };
    if whose_binding(db, &account).await != Whose::Suspect {
        return Ok(None);
    }
    run(host, core, sync.registry(), &account.pubkey, false).await.map(Some)
}

/// The refusal that ends a cycle whose switch waits for what [`forget`]
/// left of the account before.
fn waits(left: &Left) -> AppError {
    let text = match left.lock_closed {
        true => format!(
            "{WORD_SWITCH_WAITS}: {WAITS_LOCKED}: the lock of the account before is closed; it goes, and what is under its key moves, once the app is unlocked; until then nothing is sent and no vault is joined"
        ),
        false => format!(
            "{WORD_SWITCH_WAITS}: {WAITS_IN_USE}: {} items of the account before are in use on this device (a browser profile that runs) and go when they are free; until then nothing is sent and no vault is joined",
            left.forgot.kept
        ),
    };
    AppError::other(text)
}

/// What [`forget`] did, and whether what it left waits for the lock.
pub struct Left {
    pub forgot: Forgot,
    /// The rows went; the lock of the account before did not: it is closed.
    pub lock_closed: bool,
}

/// The switch, with the slot of the cycle held by the caller: the forget
/// (none with `keep`), the leave, then a join by itself. Goes on from where
/// one cut short stopped ([`SWITCH_KEY`]), for `account`. A forget that
/// leaves items of the account before on the device ends here, with the
/// marker and the binding in place ([`WORD_SWITCH_WAITS`]): nothing is
/// joined while they are.
pub(crate) async fn run(
    host: &Host<'_>,
    core: &Core,
    registry: &Registry,
    account: &str,
    keep: bool,
) -> CmdResult<Vec<String>> {
    let db = &core.db;
    let mut begun = match settings::get_json::<Switch>(db, SWITCH_KEY).await {
        Some(mut begun) => {
            if begun.account != account {
                begun.account = account.to_string();
            }
            begun.keep = begun.keep && keep;
            begun
        }
        None => {
            let from = load_binding(db).await.map(|b| b.vault_id).unwrap_or_default();
            Switch { from, account: account.to_string(), at: now_ms(), keep, tried: 0 }
        }
    };
    if !begun.keep {
        // A forget that fails or waits is tried again after a pause.
        begun.tried = now_ms();
    }
    settings::set_json(db, SWITCH_KEY, &begun).await?;
    let mut forgot = Forgot::default();
    if !begun.keep {
        let left = forget(host, core, registry).await?;
        if left.forgot.kept > 0 {
            host.emit(EVENT_STATUS, ());
            return Err(waits(&left));
        }
        forgot = left.forgot;
    }
    let mut lines = Vec::new();
    if load_binding(db).await.is_some() {
        join::leave(db, registry).await?;
        lines.push(format!("the vault {} of the account before is left", begun.from));
    }
    if !begun.keep {
        lines.push(format!(
            "another account signs on this device: {} items of the account before went from it",
            forgot.removed
        ));
    }
    settings::delete(db, PREV_ACCOUNT_KEY).await?;
    let pending = Pending { account: begun.account.clone(), at: begun.at, forgot, step: None, tried: 0 };
    settings::set_json(db, PENDING_KEY, &pending).await?;
    settings::delete(db, SWITCH_KEY).await?;
    host.emit(EVENT_STATUS, ());
    lines.extend(join_pending(host, core, registry).await?);
    Ok(lines)
}

/// Every item of the account before goes from this device: what the
/// module `cloud` keeps of it ([`config::CloudCredentials::forget_account`]),
/// the items of the handlers, then every row of the registered tables in the order the
/// plan deletes them, each as a tombstone of the vault would remove it
/// (the hook `on_delete` of its table first) — synced, changed or made
/// here since the last sync alike —, then, once nothing else of it is
/// left, its lock: the key row gives way to a fresh key with no lock, and
/// what the boxes keep under the key of before (the key of the account of
/// now in the messenger's box) moves to it ([`veydan_lock::Lock::release`]).
/// The preferences of the device stay ([`crate::Registry::device_setting`]),
/// whose hashes [`HOLD_KEY`] keeps for the next binding. A row whose owner
/// cannot remove it now (`Deletion::Later`, `Keep`: a browser profile that
/// runs), or whose removal fails, is counted in `kept`, and so is a row
/// left of a table whose rows go with another entity (`Delete::Ignore`:
/// the flags of a note go with the note), and the lock while it is closed
/// ([`Left::lock_closed`]). The owners then write the labels of what
/// stays; the pages are told.
pub async fn forget(host: &Host<'_>, core: &Core, registry: &Registry) -> CmdResult<Left> {
    let db = &core.db;
    // What the module `cloud` keeps of the account before goes first, the
    // Recovery Key with it: the lock below carries its boxes to the key of
    // the account of now (QA 2026-12-10, SW-1).
    if let Some(module) = config::sync_cloud_credentials() {
        module.forget_account().await?;
    }
    let mut forgot = registry.forget(host, core).await?;
    let mut changed = Vec::new();
    let mut held = Vec::new();
    let (_, deletes) = registry.apply_order();
    for entity in deletes {
        if entity == VAULT_KEY_ENTITY {
            continue;
        }
        let Some(table) = registry.table_of(entity) else { continue };
        for (id, payload) in read_rows(db, table).await? {
            if entity == SETTING_ENTITY && registry.is_device_setting(&id) {
                held.push(Held { entity: entity.into(), id, hash: payload_hash(&payload) });
                continue;
            }
            match delete_row(host, core, table, &id).await {
                Ok(Deletion::Plain | Deletion::Done) => {
                    forgot.removed += 1;
                    if !changed.contains(&entity) {
                        changed.push(entity);
                    }
                }
                Ok(Deletion::Later | Deletion::Keep) => forgot.kept += 1,
                Err(e) => {
                    eprintln!("sync: {entity} {id} of the account before cannot go now: {e}");
                    forgot.kept += 1;
                }
            }
        }
    }
    for table in registry.tables().iter().filter(|t| matches!(t.spec.delete, Delete::Ignore)) {
        forgot.kept += read_rows(db, table).await?.len();
    }
    let mut lock_closed = false;
    let mut failed = None;
    if forgot.kept == 0 {
        match release_lock(host, core, registry).await {
            Ok(Released::Gone) => forgot.removed += 1,
            Ok(Released::NoRow) => {}
            Ok(Released::Closed) => {
                forgot.kept += 1;
                lock_closed = true;
            }
            Err(e) => {
                eprintln!("sync: the lock of the account before cannot go now: {e}");
                failed = Some(e);
            }
        }
    }
    match held.is_empty() {
        true => settings::delete(db, HOLD_KEY).await?,
        false => settings::set_json(db, HOLD_KEY, &held).await?,
    }
    if let Err(e) = core.directory.republish_all().await {
        eprintln!("sync: the labels of what stays are not written again: {e}");
    }
    host.emit(crate::EVENT_CHANGED, changed);
    match failed {
        Some(e) => Err(e),
        None => Ok(Left { forgot, lock_closed }),
    }
}

/// What became of the lock of the account before.
enum Released {
    /// The key row gave way to a fresh key with no lock.
    Gone,
    /// No key row: nothing to do, whatever the host.
    NoRow,
    /// The key of the row is not open (the app is locked, or its lock
    /// waits for the PIN of the vault): it goes at the unlock.
    Closed,
}

/// The lock of the account before goes ([`veydan_lock::Lock::release`]).
/// Any other failure (the storage, a lock of an earlier version not taken
/// over, no lock in place) is an error: the cycle ends with it and the
/// next one tries again.
async fn release_lock(host: &Host<'_>, core: &Core, registry: &Registry) -> CmdResult<Released> {
    let Some(table) = registry.table_of(VAULT_KEY_ENTITY) else { return Ok(Released::NoRow) };
    if read_row(&core.db, table, veydan_lock::ROW_ID).await?.is_none() {
        return Ok(Released::NoRow);
    }
    match crate::system::lock(host)?.release().await {
        Ok(true) => Ok(Released::Gone),
        Ok(false) => Ok(Released::NoRow),
        Err(veydan_lock::Error::VaultLocked | veydan_lock::Error::VaultMismatch) => Ok(Released::Closed),
        Err(e) => Err(e.into()),
    }
}

/// The first cycle of a binding after a switch: each preference of the
/// device the switch kept ([`HOLD_KEY`]) that the vault does not hold —
/// the join gave no state to it — takes the hash it had at the switch as
/// synced. Unchanged, it is not sent: the vault of the next account gets
/// it only when it changes on the device. A row gone since holds nothing.
async fn hold(db: &Pool<Sqlite>, registry: &Registry) -> CmdResult<()> {
    let Some(held) = settings::get_json::<Vec<Held>>(db, HOLD_KEY).await else { return Ok(()) };
    if load_binding(db).await.is_none() || settings::get(db, SWITCH_KEY).await.is_some() {
        return Ok(());
    }
    for kept in held {
        let Some(table) = registry.table_of(&kept.entity) else { continue };
        if state::load_row_state(db, &kept.entity, &kept.id).await?.is_some()
            || read_row(db, table, &kept.id).await?.is_none()
        {
            continue;
        }
        let st = RowSyncState { entity: kept.entity, id: kept.id, head_hlc: None, synced_hash: kept.hash, deleted: false };
        state::save_row_state(db, &st).await?;
    }
    settings::delete(db, HOLD_KEY).await
}

/// A join by itself after a switch: the vault the storage of the account
/// of now holds, opened by the module as a join of the settings does. A
/// storage that does not answer leaves it to the next try; no vault, or a
/// refusal of the join, is the person's step ([`Pending::step`]). Returns
/// the line for the journal.
pub(crate) async fn join_pending(host: &Host<'_>, core: &Core, registry: &Registry) -> CmdResult<Vec<String>> {
    let db = &core.db;
    let Some(mut pending) = pending(db).await else { return Ok(Vec::new()) };
    if load_binding(db).await.is_some() || !config::on_cloud(db).await {
        settings::delete(db, PENDING_KEY).await?;
        return Ok(Vec::new());
    }
    pending.tried = now_ms();
    let tried = try_join(host, core, registry).await;
    let line = match tried {
        Joined::Yes => {
            // `bound` ended the pending at the binding.
            return Ok(vec!["the vault of the account of now is joined".into()]);
        }
        Joined::Later(why) => {
            pending.step = None;
            format!("the vault of the account of now is not joined yet, asked again later: {why}")
        }
        Joined::Step(word) => {
            let line = format!("the vault of the account of now is not joined by itself: {word}");
            pending.step = Some(word);
            line
        }
    };
    settings::set_json(db, PENDING_KEY, &pending).await?;
    host.emit(EVENT_STATUS, ());
    Ok(vec![line])
}

/// What a join by itself came to.
enum Joined {
    Yes,
    /// Asked again at the next try: the storage did not answer.
    Later(String),
    /// The person's step, with the word.
    Step(String),
}

/// Whether the failure `e` of the storage of Veydan Cloud is one the next
/// try may not meet: the way to it, not an answer.
fn passing(e: &str) -> bool {
    e.contains(join::ERR_VAULT_UNREAD)
        || ["storage: ", "transport", "messenger_stopped", "locked"].iter().any(|word| e.contains(word))
}

async fn try_join(host: &Host<'_>, core: &Core, registry: &Registry) -> Joined {
    let db = &core.db;
    let opener = match config::vault_opener(db, String::new()).await {
        Ok(opener @ VaultOpener::Cloud(..)) => opener,
        Ok(VaultOpener::Typed(_)) => return Joined::Step("not_cloud".into()),
        Err(e) => return classify(e),
    };
    let storage = match build_storage(&load_config(db).await) {
        Ok(storage) => storage,
        Err(e) => return classify(e),
    };
    match Engine::probe(storage.as_ref()).await {
        Ok(Probe::Vault(_)) => {}
        Ok(Probe::Empty) => return Joined::Step(STEP_NO_VAULT.into()),
        Ok(Probe::Foreign) => return Joined::Step("foreign".into()),
        Err(e) => return classify(AppError::other(e)),
    }
    match join::join_with(host, core, registry, &opener).await {
        Ok(replaced) => {
            if replaced {
                join::key_row_changed(host).await;
            }
            let _ = settings::set(db, "sync_enabled", "1").await;
            Joined::Yes
        }
        Err(e) => classify(e),
    }
}

fn classify(e: AppError) -> Joined {
    let text = e.to_string();
    if no_account(&text) {
        return Joined::Step(STEP_NO_ACCOUNT.into());
    }
    match passing(&text) {
        true => Joined::Later(text),
        false => Joined::Step(text),
    }
}

/// Whether the scheduler, with no cycle due, owes a switch: the end of one
/// cut short, the next try of one that waits for rows of the account
/// before or of a join by itself, the switch of a binding of another
/// account while sync is off (no cycle runs to make it), or — no binding —
/// another key signing than the one that left, whose data is still here.
pub(crate) async fn owed(db: &Pool<Sqlite>) -> bool {
    if !config::on_cloud(db).await {
        return false;
    }
    let bound = load_binding(db).await.is_some();
    let enabled = load_config(db).await.enabled;
    if let Some(begun) = settings::get_json::<Switch>(db, SWITCH_KEY).await {
        // A binding with sync on: the cycles go on with it.
        return !(bound && enabled) && now_ms() - begun.tried >= RETRY_MS;
    }
    if bound && enabled {
        return false;
    }
    let recorded = settings::get(db, config::VAULT_ACCOUNT_KEY).await;
    let left = settings::get(db, PREV_ACCOUNT_KEY).await;
    if recorded.is_some() || left.is_some() {
        if let Some(account) = current().await {
            if whose(recorded.as_deref(), left.as_deref(), &account, None) == Whose::Other {
                return true;
            }
        }
    }
    if bound {
        return false;
    }
    match pending(db).await {
        Some(p) => p.step.is_none() && now_ms() - p.tried >= RETRY_MS.max(interval_ms(db).await),
        None => false,
    }
}

async fn interval_ms(db: &Pool<Sqlite>) -> i64 {
    settings::get(db, "sync_interval_sec")
        .await
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(config::DEFAULT_INTERVAL_SEC as i64)
        * 1000
}

/// What the scheduler owes ([`owed`]), with the slot of the cycle held:
/// what [`before`] does — the end of a switch cut short or one that waits,
/// the switch of a binding of another account, or of the data of the key
/// that left — or a join by itself.
pub(crate) async fn settle(host: &Host<'_>, core: &Core, sync: &SyncManager) -> CmdResult<Vec<String>> {
    let Some(_slot) = sync.pause(Duration::ZERO).await else { return Ok(Vec::new()) };
    match before(host, core, sync).await? {
        Before::Switched(lines) => Ok(lines),
        Before::Go => join_pending(host, core, sync.registry()).await,
    }
}

/// The last cycle of the account of this device before its key is removed
/// (the person's removal on the screen of the identity): what was changed
/// here reaches its vault while the key that signs for it is still here.
/// Waits for a cycle that runs, then runs one, [`FINAL_WAIT`] at most.
/// Nothing to finish on a storage of the person's own, or with no binding,
/// or with sync off. When the storage answers that the account has no
/// account of Veydan Cloud ([`STEP_NO_ACCOUNT`]: no vault of it to reach,
/// and no wait brings one) the binding is left here and then, nothing
/// removed ([`unsynced`]). Refused with [`WORD_UNSYNCED`] and why when the
/// cycle did not go through otherwise: the person decides whether to sync
/// again or to remove the key all the same (what was changed here since
/// the last sync then goes nowhere: it is removed with the rest of the
/// account when another key signs here, and kept if this one comes back).
pub async fn final_sync(app: &tauri::AppHandle) -> CmdResult<()> {
    use tauri::Manager;
    let Some(core) = app.try_state::<Core>() else { return Ok(()) };
    let db = &core.db;
    if !config::on_cloud(db).await || load_binding(db).await.is_none() || !load_config(db).await.enabled {
        return Ok(());
    }
    let runs = app.clone();
    let task = tauri::async_runtime::spawn(async move {
        let app = runs;
        let deadline = std::time::Instant::now() + FINAL_WAIT;
        loop {
            let sync = app.state::<SyncManager>();
            if sync.is_running() {
                if std::time::Instant::now() >= deadline {
                    return Err(AppError::other("a sync is running"));
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            match crate::cycle::run_cycle(&app, "switch").await {
                // Taken by another start between the look and the call.
                Err(e) if e.to_string().contains("already running") && std::time::Instant::now() < deadline => continue,
                other => return other,
            }
        }
    });
    let ran = tokio::time::timeout(FINAL_WAIT, task).await;
    let why = match ran {
        Ok(Ok(Ok(crate::Ran::Done))) => return Ok(()),
        Ok(Ok(Ok(crate::Ran::Waits(why)))) => why,
        Ok(Ok(Err(e))) => e.to_string(),
        Ok(Err(e)) => e.to_string(),
        Err(_) => "the last sync did not end in time".into(),
    };
    let sync = app.state::<SyncManager>();
    // The leave holds the slot of the cycle, as every change of the binding.
    let _slot = match no_account(&why) {
        true => Some(sync.pause(LEAVE_WAIT).await.ok_or_else(|| AppError::other(format!("{WORD_UNSYNCED}: a sync is running")))?),
        false => None,
    };
    unsynced(&core, sync.registry(), why).await?;
    Host::App(app).emit(EVENT_STATUS, ());
    Ok(())
}

/// The answer of [`final_sync`] whose cycle did not go through, `why`, with
/// the slot of the cycle held when it is `no_account`: the refusal
/// [`WORD_UNSYNCED`] with why, or nothing to wait for when the account has
/// no account of Veydan Cloud — what was changed here can reach no vault of
/// it, now or later. Its binding is then left right here, nothing removed:
/// its account of Veydan Cloud was deleted (its vault with it, on another
/// device, whose card does not reach this one while its Cloud page is
/// closed). The rows stay, and so does the record of the key that leaves
/// ([`PREV_ACCOUNT_KEY`]): the next key decides by it — another account
/// takes them from the device, the same key coming back finds them.
async fn unsynced(core: &Core, registry: &Registry, why: String) -> CmdResult<()> {
    if !no_account(&why) {
        return Err(AppError::other(format!("{WORD_UNSYNCED}: {why}")));
    }
    if let Some(account) = current().await {
        remember_left(&core.db, &account.pubkey).await?;
    }
    if load_binding(&core.db).await.is_some() {
        join::leave(&core.db, registry).await?;
    }
    Ok(())
}

/// Another identity was put on this device (made, imported): a cycle soon,
/// which switches when the account is another one. Without a binding the
/// scheduler does it (`owed`).
pub fn identity_changed(app: &tauri::AppHandle) {
    use tauri::Manager;
    if app.try_state::<SyncManager>().is_some() && app.try_state::<Core>().is_some() {
        crate::cycle::trigger_cycle(app, "identity");
    }
}

/// Whether this device knows that what it holds is `account`'s: the key
/// that left it was that account's ([`PREV_ACCOUNT_KEY`]), or, with no
/// record of a key that left, the binding is recorded as that account's.
/// With neither record (a build before them) it does not know. What it
/// does not know is another account's: a restore or a link for `account`
/// takes the lock of the device with the rest ([`leave_for`]).
pub async fn known_own(db: &Pool<Sqlite>, account: &str) -> bool {
    match settings::get(db, PREV_ACCOUNT_KEY).await {
        Some(left) => left == account,
        None => settings::get(db, config::VAULT_ACCOUNT_KEY).await.as_deref() == Some(account),
    }
}

/// Whether the records of this device owe a switch, with a binding or
/// without one: the key of an account left it ([`PREV_ACCOUNT_KEY`]) and
/// no other account signed since, or a switch was begun and not ended
/// ([`SWITCH_KEY`]). What is on such a device is the account before's — a
/// Cloud Free account whose sync was never on, a last sync that met
/// `no_account` and left the binding (QA 2026-12-10, R4). A restore or a
/// link that comes finishes the switch before it enters ([`leave_for`]):
/// left owed, the first cycle under the account that comes would make it
/// over what the restore or the link put in place — the vault it joined
/// left, its lock released, the new secret of the lock lost to the old one
/// the vault brings back. A join pending after a switch owes nothing: the
/// switch took the data of before, and what was made since is the
/// account's that the join waits for.
pub async fn unfinished(db: &Pool<Sqlite>) -> bool {
    settings::get(db, PREV_ACCOUNT_KEY).await.is_some() || settings::get(db, SWITCH_KEY).await.is_some()
}

/// Steps 1 and 2 of a switch to `account` for a restore or a link of the
/// module `cloud` on a device whose key was removed — bound to the vault
/// of the account before, or bound to none with a switch owed by its
/// records ([`unfinished`]): no identity signs here to join anything, and
/// the restore enters the vault it opened itself, so no join is left
/// pending — one left by a switch to another account than `account` goes
/// too. The forget — none with `keep`, the caller's word that the binding
/// is of `account`, and only when the device knows it ([`known_own`]):
/// what it cannot tell goes, as at any switch (the owner, 2026-12-10) —
/// and the leave as [`run`] does them, under the same marker: one cut
/// short, or one whose forget left items of the account before (refused
/// with [`WORD_SWITCH_WAITS`], nothing left), is finished by the next
/// cycle as a switch. Done, nothing owes a switch any more: the records of
/// the key that left and of the switch go, and the first cycle under
/// `account` reads its own vault (QA 2026-12-10, R4). The caller holds
/// the slot of the cycle.
pub async fn leave_for(host: &Host<'_>, core: &Core, registry: &Registry, account: &str, keep: bool) -> CmdResult<Forgot> {
    let db = &core.db;
    let keep = keep && known_own(db, account).await;
    let from = load_binding(db).await.map(|b| b.vault_id).unwrap_or_default();
    let mut begun = Switch { from, account: account.to_string(), at: now_ms(), keep, tried: 0 };
    settings::set_json(db, SWITCH_KEY, &begun).await?;
    let left = match keep {
        true => Left { forgot: Forgot::default(), lock_closed: false },
        false => forget(host, core, registry).await?,
    };
    if left.forgot.kept > 0 {
        begun.tried = now_ms();
        settings::set_json(db, SWITCH_KEY, &begun).await?;
        return Err(waits(&left));
    }
    let forgot = left.forgot;
    if load_binding(db).await.is_some() {
        join::leave(db, registry).await?;
    }
    if pending(db).await.is_some_and(|p| p.account != account) {
        settings::delete(db, PENDING_KEY).await?;
    }
    settings::delete(db, PREV_ACCOUNT_KEY).await?;
    settings::delete(db, SWITCH_KEY).await?;
    host.emit(EVENT_STATUS, ());
    Ok(forgot)
}

/// What the removal of the key may cost this device, before it is removed
/// (`sync_unsynced_counts`; QA 5.3.0 round 3, F-2): whether another key
/// signing here takes the data of this account from the device, whether
/// the last sync before the removal carries the changes, and what of it no
/// vault holds as it stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UnsyncedCounts {
    /// The device is on the backend `cloud` (sync on or off: the first start
    /// puts a device there when it asks Veydan Cloud whether the account has
    /// a vault): another key that signs here takes everything of this
    /// account from the device, what no vault holds too (D5).
    pub erases: bool,
    /// The removal syncs first ([`final_sync`]: bound, sync on): what
    /// changed here goes to the vault of the account, or the removal is
    /// refused and the person told.
    pub last_sync: bool,
    /// By entity, how many items no vault holds as they stand: made here
    /// and never synced (every one on a device that never synced, or whose
    /// sync was never on), or changed since the last sync. The rows of the
    /// published tables, and each handler that tells
    /// ([`crate::Handler::unsynced`]) under its first entity. An entity
    /// with none is left out.
    pub items: std::collections::BTreeMap<String, usize>,
}

/// [`UnsyncedCounts`] of this device. Reads only: no state, no binding, no
/// row is written, and nothing is asked of a storage.
pub async fn unsynced_counts(host: &Host<'_>, core: &Core, registry: &Registry) -> CmdResult<UnsyncedCounts> {
    let db = &core.db;
    let erases = config::on_cloud(db).await;
    let last_sync = erases && load_binding(db).await.is_some() && load_config(db).await.enabled;
    let mut items = std::collections::BTreeMap::new();
    for table in registry.tables().iter().filter(|t| t.push) {
        let n = crate::rows::unsynced_count(db, table).await?;
        if n > 0 {
            *items.entry(table.spec.entity.to_string()).or_insert(0) += n;
        }
    }
    for name in registry.handler_names() {
        let Some(handler) = registry.handler_named(name) else { continue };
        let Some(entity) = handler.entities().first() else { continue };
        if let Some(n) = handler.unsynced(host, core).await?.filter(|n| *n > 0) {
            *items.entry((*entity).to_string()).or_insert(0) += n;
        }
    }
    Ok(UnsyncedCounts { erases, last_sync, items })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        register_sync_cloud_credentials, unregister_sync_cloud_credentials, CloudCredentials, SyncConfig,
        CLOUD_BACKEND, CLOUD_HOSTS_KEY, CLOUD_SLOT_TURN,
    };
    use crate::registry::{Hooks, Plan, Step, TableSpec};
    use crate::{Handler, States};
    use async_trait::async_trait;
    use std::any::{Any, TypeId};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use veydan_core::{db, BoxFuture, Directory, Schema};
    use veydan_sync::{LocalDir, RequestSigner, SignFuture, Vmk};
    use zeroize::Zeroizing;

    const THINGS: Schema = Schema {
        module: "things",
        steps: &[
            "CREATE TABLE things (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL)",
            "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL)",
        ],
    };
    const LOCK: Schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
    const ROWS: &[&str] = &["password_vault", "setting", "label", "thing", "tag"];
    const PLAN: Plan = Plan {
        collect: &[Step::rows("rows", None, "app", ROWS), Step::handler("files", None, "files")],
        apply: &[Step::rows("rows", None, "app", ROWS), Step::handler("files", None, "files")],
        late: &[],
    };
    const A: &str = "aa00000000000000000000000000000000000000000000000000000000000000";
    const B: &str = "bb00000000000000000000000000000000000000000000000000000000000000";
    /// A setting of the account (as the rules of the web clipper are).
    const RULES: &str = "thing_rules";
    /// A preference of the device, registered by sync itself.
    const LOCALE: &str = "ui_locale";

    /// How often the handler of the files was asked to forget.
    static FORGETS: AtomicUsize = AtomicUsize::new(0);

    /// A handler of files, like the notes: it forgets one item of its own.
    struct Files;

    #[async_trait]
    impl Handler for Files {
        fn entities(&self) -> &'static [&'static str] {
            &["file"]
        }
        async fn forget(&self, _host: &Host<'_>, _core: &Core) -> CmdResult<Forgot> {
            FORGETS.fetch_add(1, Ordering::SeqCst);
            Ok(Forgot { removed: 1, kept: 0 })
        }
        /// One file of its own was never synced.
        async fn unsynced(&self, _host: &Host<'_>, _core: &Core) -> CmdResult<Option<usize>> {
            Ok(Some(1))
        }
    }

    fn things(registry: &mut Registry) {
        registry.table(TableSpec::plain("thing", "things", &["name"]), Hooks::default());
        registry.table(TableSpec::plain("tag", "tags", &["name"]), Hooks { on_delete: Some(in_use), ..Hooks::default() });
        registry.handler("files", Files);
        registry.setting(RULES);
    }

    /// A tag named `running` is in use now (as a browser profile whose
    /// browser runs): its owner removes it later.
    fn in_use<'a>(_host: &'a Host<'a>, core: &'a Core, id: &'a str) -> BoxFuture<'a, CmdResult<Deletion>> {
        Box::pin(async move {
            let (name,): (String,) = sqlx::query_as("SELECT name FROM tags WHERE id = ?")
                .bind(id)
                .fetch_one(&core.db)
                .await
                .map_err(AppError::db)?;
            Ok(if name == "running" { Deletion::Later } else { Deletion::Plain })
        })
    }

    struct NoStates;

    impl States for NoStates {
        fn state(&self, _: TypeId) -> Option<&(dyn Any + Send + Sync)> {
            None
        }
    }

    /// The states of a device: its lock, when it has one in place.
    struct Locks(Option<veydan_lock::Lock>);

    impl States for Locks {
        fn state(&self, ty: TypeId) -> Option<&(dyn Any + Send + Sync)> {
            match &self.0 {
                Some(lock) if ty == TypeId::of::<veydan_lock::Lock>() => Some(lock),
                _ => None,
            }
        }
    }

    struct Signs;

    impl RequestSigner for Signs {
        fn authorization<'a>(&'a self, _: &'a str, _: &'a str, _: Option<[u8; 32]>, _: u64) -> SignFuture<'a> {
            Box::pin(async { Ok("Nostr e30=".to_string()) })
        }
    }

    /// The module `cloud` of the tests: the account that signs now is the
    /// one it is told.
    struct Module {
        account: Mutex<Option<Account>>,
        /// How often it was told to forget the account before.
        forgot: AtomicUsize,
        /// The forget of the module fails while set.
        fails: std::sync::atomic::AtomicBool,
    }

    impl Module {
        fn signs_as(&self, pubkey: &str, since: Option<i64>) {
            *self.account.lock().unwrap() = Some(Account { pubkey: pubkey.into(), since });
        }
    }

    impl CloudCredentials for Module {
        fn signer(&self) -> Arc<dyn RequestSigner> {
            Arc::new(Signs)
        }
        fn refresh_hosts(&self) -> BoxFuture<'_, CmdResult<()>> {
            Box::pin(async { Ok(()) })
        }
        fn passphrase(&self) -> BoxFuture<'_, CmdResult<Zeroizing<String>>> {
            Box::pin(async { Ok(Zeroizing::new("derived".to_string())) })
        }
        fn account(&self) -> BoxFuture<'_, Option<Account>> {
            Box::pin(async move { self.account.lock().unwrap().clone() })
        }
        fn forget_account(&self) -> BoxFuture<'_, CmdResult<()>> {
            Box::pin(async move {
                if self.fails.load(Ordering::SeqCst) {
                    return Err(AppError::other("the box of the module does not answer"));
                }
                self.forgot.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    /// A device of the tests: a folder vault it synced with first, then
    /// the backend `cloud` over a host that does not answer.
    struct Device {
        core: Core,
        sync: SyncManager,
        module: Arc<Module>,
        vault: String,
        states: Locks,
        _dir: tempfile::TempDir,
        folder: tempfile::TempDir,
    }

    impl Device {
        /// Two things, a tag, a setting of the account and a preference of
        /// the device, synced to a vault of a folder; the module in place,
        /// signing as `A`.
        async fn synced() -> Device {
            Device::synced_with(false).await
        }

        /// [`Device::synced`] with the lock of the app in place.
        async fn locked() -> Device {
            Device::synced_with(true).await
        }

        async fn synced_with(with_lock: bool) -> Device {
            let dir = tempfile::tempdir().unwrap();
            let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, crate::SCHEMA, LOCK, THINGS])
                .await
                .unwrap();
            let states = match with_lock {
                true => {
                    let lock = veydan_lock::Lock::new(pool.clone());
                    lock.open_default().await.unwrap();
                    Locks(Some(lock))
                }
                false => Locks(None),
            };
            let mut registry = Registry::new();
            registry.add("things", things);
            let registry = registry.finish(&PLAN).unwrap();
            let core = Core::new(pool, dir.path().to_owned(), Directory::default());
            let folder = tempfile::tempdir().unwrap();
            let cfg = SyncConfig {
                enabled: true,
                backend: "folder".into(),
                folder_path: folder.path().to_string_lossy().into_owned(),
                ..SyncConfig::default()
            };
            config::save_config(&core.db, &cfg).await.unwrap();
            let (engine, vmk) = Engine::create(Box::new(LocalDir::new(folder.path())), "a passphrase", "maker")
                .await
                .unwrap();
            let vault = engine.vault_id().to_string();
            let sync = SyncManager::new(registry);
            sync.mark_ready();
            let module = Arc::new(Module { account: Mutex::new(None), forgot: AtomicUsize::new(0), fails: Default::default() });
            module.signs_as(A, Some(1));
            register_sync_cloud_credentials(module.clone());
            let device = Device { core, sync, module, vault, states, _dir: dir, folder };
            device.bind(&vmk).await;
            device.run("INSERT INTO things (id, name) VALUES ('t-1', 'one'), ('t-2', 'two')").await;
            device.run("INSERT INTO tags (id, name) VALUES ('g-1', 'red')").await;
            settings::set(&device.core.db, RULES, "r-1").await.unwrap();
            settings::set(&device.core.db, LOCALE, "ru").await.unwrap();
            device.cycle().await.unwrap();
            device.cycle().await.unwrap();
            assert!(state::load_row_state(&device.core.db, SETTING_ENTITY, RULES).await.unwrap().is_some());
            device
        }

        async fn bind(&self, vmk: &Vmk) {
            join::bind(&self.core.db, self.sync.registry(), &self.vault, vmk).await.unwrap();
        }

        /// The backend is Veydan Cloud now, its one host does not answer;
        /// the binding was made for `recorded`.
        async fn on_cloud(&self, recorded: Option<&str>) {
            let db = &self.core.db;
            settings::set(db, "sync_backend", CLOUD_BACKEND).await.unwrap();
            settings::set(db, CLOUD_HOSTS_KEY, r#"["http://127.0.0.1:9"]"#).await.unwrap();
            match recorded {
                Some(account) => settings::set(db, config::VAULT_ACCOUNT_KEY, account).await.unwrap(),
                None => settings::delete(db, config::VAULT_ACCOUNT_KEY).await.unwrap(),
            }
        }

        fn host(&self) -> Host<'_> {
            Host::States(&self.states)
        }

        fn lock(&self) -> &veydan_lock::Lock {
            self.states.0.as_ref().expect("a device with its lock")
        }

        async fn cycle(&self) -> CmdResult<Vec<String>> {
            crate::cycle(self.host(), &self.core, &self.sync).await
        }

        async fn settle(&self) -> CmdResult<Vec<String>> {
            settle(&self.host(), &self.core, &self.sync).await
        }

        async fn run(&self, statement: &str) {
            sqlx::query(sqlx::AssertSqlSafe(statement.to_string())).execute(&self.core.db).await.unwrap();
        }

        async fn rows(&self, table: &str) -> Vec<(String, String)> {
            sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT id, name FROM {table} ORDER BY id")))
                .fetch_all(&self.core.db)
                .await
                .unwrap()
        }

        /// The setting `key` on the device.
        async fn setting(&self, key: &str) -> Option<String> {
            settings::get(&self.core.db, key).await
        }

        /// Whether nothing of the account before is on the device: no row of
        /// its tables, no setting of it; the preference of the device stays.
        async fn nothing_of_before(&self) -> bool {
            self.rows("things").await.is_empty()
                && self.rows("tags").await.is_empty()
                && self.setting(RULES).await.is_none()
                && self.setting(LOCALE).await.as_deref() == Some("ru")
        }

        /// Everything the device synced is still there.
        async fn all_there(&self) -> bool {
            self.rows("things").await.len() == 2 && self.rows("tags").await.len() == 1 && self.setting(RULES).await.is_some()
        }

        async fn left(&self) -> Vec<(String, String)> {
            sqlx::query_as("SELECT vault_id, entity_id FROM sync_left_row_state WHERE entity_type = 'thing' ORDER BY entity_id")
                .fetch_all(&self.core.db)
                .await
                .unwrap()
        }

        async fn done(self) {
            unregister_sync_cloud_credentials();
            self.core.db.close().await;
        }
    }

    fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
        rows.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn the_data_is_of_the_account_its_records_name_or_of_a_key_older_than_the_last_cycle() {
        let at = |since: Option<i64>| Account { pubkey: A.into(), since };
        assert_eq!(whose(Some(A), None, &at(Some(9)), Some(1)), Whose::Own);
        assert_eq!(whose(Some(B), None, &at(Some(1)), Some(9)), Whose::Other);
        // No record (a build before it): a key put here after the last
        // cycle that went through may be another account's.
        assert_eq!(whose(None, None, &at(Some(9)), Some(1)), Whose::Suspect);
        assert_eq!(whose(None, None, &at(Some(1)), Some(9)), Whose::Own);
        assert_eq!(whose(None, None, &at(None), Some(9)), Whose::Own, "nothing to tell by");
        assert_eq!(whose(None, None, &at(Some(9)), None), Whose::Own, "nothing to tell by");
        // The key that left: another one is another account, whatever the
        // binding; the same one coming back is its own.
        assert_eq!(whose(None, Some(B), &at(Some(1)), Some(9)), Whose::Other);
        assert_eq!(whose(Some(A), Some(B), &at(Some(1)), Some(9)), Whose::Other, "a binding made in the moment between");
        assert_eq!(whose(None, Some(A), &at(Some(9)), Some(1)), Whose::Own, "the same key back");
        assert_eq!(whose(Some(B), Some(A), &at(Some(1)), Some(9)), Whose::Other);
    }

    /// The key of another account signs on this device (platform-spec
    /// 9.9): the next cycle reads nothing of the vault before; every row of
    /// the account before goes from the device — synced, edited since, made
    /// since, the setting of the account, the items of the handlers —; the
    /// preference of the device stays and is kept for the next binding; the
    /// device leaves the vault (what it synced of each row stays for a join
    /// of that vault again) and waits to join the vault of the account of
    /// now, whose storage does not answer yet. The same key before it kept
    /// everything.
    #[tokio::test]
    async fn another_account_takes_every_row_of_the_account_before_from_the_device() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        device.on_cloud(Some(A)).await;
        device.run("UPDATE things SET name = 'two, edited' WHERE id = 't-2'").await;
        device.run("INSERT INTO things (id, name) VALUES ('t-3', 'three')").await;
        let before = FORGETS.load(Ordering::SeqCst);

        // The same key: the cycle goes on to the storage, which does not
        // answer; nothing is removed.
        assert!(device.cycle().await.is_err());
        assert_eq!(device.rows("things").await.len(), 3);
        assert!(load_binding(&device.core.db).await.is_some());
        assert_eq!(device.module.forgot.load(Ordering::SeqCst), 0, "the module keeps its own");

        device.module.signs_as(B, Some(chrono::Utc::now().timestamp()));
        let lines = device.cycle().await.expect("the switch ends the cycle");
        assert!(lines.iter().any(|l| l.contains("is left")), "{lines:?}");
        assert!(device.nothing_of_before().await, "the edit and the row made since went too");
        assert_eq!(FORGETS.load(Ordering::SeqCst), before + 1, "the handler forgot its own");
        assert_eq!(device.module.forgot.load(Ordering::SeqCst), 1, "the module forgot the account before (SW-1)");
        let db = &device.core.db;
        assert!(load_binding(db).await.is_none());
        assert_eq!(settings::get(db, config::VAULT_ACCOUNT_KEY).await, None);
        assert_eq!(settings::get(db, SWITCH_KEY).await, None);
        let held: Vec<Held> = settings::get_json(db, HOLD_KEY).await.expect("the preference is kept");
        assert_eq!(held.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), [LOCALE]);
        let left = device.left().await;
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left.iter().all(|(vault, _)| *vault == device.vault));
        let pending = pending(db).await.expect("the join is owed");
        assert_eq!(pending.account, B);
        assert_eq!(pending.step, None, "a storage that does not answer is asked again");
        assert_eq!(
            pending.forgot,
            Forgot { removed: 6, kept: 0 },
            "the item of the handler, t-1, t-2, t-3, g-1 and the setting of the account"
        );
        assert!(!owed(db).await, "not before the interval");
        device.done().await;
    }

    /// What the removal of a key may cost, told before it is removed (F-2
    /// of the third QA of 2026-12-10): what synced counts for nothing; a
    /// row edited or made since counts, and what a handler tells; on a
    /// device whose rows never synced, every row. Another key erases it on
    /// the backend `cloud` alone, sync on or off; the last sync before the
    /// removal carries it only with a binding and sync on. Nothing is
    /// written.
    #[tokio::test]
    async fn what_no_vault_holds_is_counted_before_the_key_goes() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        let db = &device.core.db;
        let counts = unsynced_counts(&device.host(), &device.core, device.sync.registry()).await.unwrap();
        assert!(!counts.erases && !counts.last_sync, "a folder of the person's own is of no account");
        assert_eq!(counts.items.into_iter().collect::<Vec<_>>(), [("file".to_string(), 1)], "the rows all synced");

        device.run("UPDATE things SET name = 'two, edited' WHERE id = 't-2'").await;
        device.run("INSERT INTO things (id, name) VALUES ('t-3', 'three')").await;
        device.on_cloud(Some(A)).await;
        let counts = unsynced_counts(&device.host(), &device.core, device.sync.registry()).await.unwrap();
        assert!(counts.erases && counts.last_sync, "bound, sync on: the removal syncs first");
        assert_eq!(counts.items.get("thing"), Some(&2), "{:?}", counts.items);
        assert_eq!(counts.items.get("tag"), None);

        settings::set(db, "sync_enabled", "0").await.unwrap();
        let counts = unsynced_counts(&device.host(), &device.core, device.sync.registry()).await.unwrap();
        assert!(counts.erases && !counts.last_sync, "sync off: no last sync, another key still erases");

        // A device whose sync never went: no state of any row.
        let states_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_row_state").fetch_one(db).await.unwrap();
        device.run("DELETE FROM sync_row_state").await;
        join::leave(db, device.sync.registry()).await.unwrap();
        let counts = unsynced_counts(&device.host(), &device.core, device.sync.registry()).await.unwrap();
        assert!(counts.erases && !counts.last_sync);
        assert_eq!(counts.items.get("thing"), Some(&3), "{:?}", counts.items);
        assert_eq!(counts.items.get("tag"), Some(&1));
        assert!(states_before > 0);
        let states: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_row_state").fetch_one(db).await.unwrap();
        assert_eq!(states, 0, "the count writes no state");
        device.done().await;
    }

    /// The module `cloud` forgets what it keeps of the account before (its
    /// Recovery Key, the escrow, its account) before anything else goes,
    /// and a forget of it that fails ends the cycle with nothing removed
    /// and the switch begun: the next cycle tries again and goes through
    /// (QA 2026-12-10, SW-1).
    #[tokio::test]
    async fn the_module_cloud_forgets_the_account_before_or_the_switch_waits() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        let db = &device.core.db;
        device.on_cloud(Some(A)).await;
        device.module.fails.store(true, Ordering::SeqCst);
        device.module.signs_as(B, Some(1));

        assert!(device.cycle().await.is_err(), "the forget of the module failed");
        assert!(device.all_there().await, "nothing went before the module forgot");
        assert!(load_binding(db).await.is_some());
        assert!(settings::get_json::<Switch>(db, SWITCH_KEY).await.is_some(), "the switch is begun");
        assert!(check_own(db, &Account { pubkey: B.into(), since: Some(1) }).await.is_err(), "the escrow waits");

        device.module.fails.store(false, Ordering::SeqCst);
        device.cycle().await.expect("the switch ends");
        assert!(device.nothing_of_before().await);
        assert_eq!(device.module.forgot.load(Ordering::SeqCst), 1);
        assert_eq!(settings::get(db, SWITCH_KEY).await, None);
        device.done().await;
    }

    /// A row of the account before that cannot go now (a browser profile
    /// whose browser runs) holds the switch: the rest goes, the device
    /// stays bound to the vault before and joins nothing, the escrow waits;
    /// each cycle tries again and the one that finds it free ends the
    /// switch. With sync off the scheduler tries at its pause.
    #[tokio::test]
    async fn the_next_account_is_never_joined_while_a_row_of_the_account_before_is_left() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        let db = &device.core.db;
        device.run("INSERT INTO tags (id, name) VALUES ('g-2', 'running')").await;
        device.on_cloud(Some(A)).await;
        device.module.signs_as(B, Some(1));

        let refused = device.cycle().await.expect_err("the switch waits");
        assert!(refused.to_string().starts_with(&format!("{WORD_SWITCH_WAITS}: {WAITS_IN_USE}")), "{refused}");
        assert!(device.rows("things").await.is_empty());
        assert_eq!(device.rows("tags").await, pairs(&[("g-2", "running")]));
        assert!(load_binding(db).await.is_some(), "the vault before is not left");
        assert!(pending(db).await.is_none(), "nothing is joined");
        let begun: Switch = settings::get_json(db, SWITCH_KEY).await.expect("the marker stays");
        assert_eq!(begun.account, B);
        assert!(begun.tried > 0);
        assert!(check_own(db, &Account { pubkey: B.into(), since: Some(1) }).await.is_err());
        assert!(!owed(db).await, "sync on: the cycles go on with it");
        assert!(device.cycle().await.is_err(), "still in use");

        settings::set(db, "sync_enabled", "0").await.unwrap();
        assert!(!owed(db).await, "sync off: not before the pause");
        settings::set_json(db, SWITCH_KEY, &Switch { tried: 1, ..begun }).await.unwrap();
        assert!(owed(db).await);
        settings::set(db, "sync_enabled", "1").await.unwrap();

        device.run("UPDATE tags SET name = 'closed' WHERE id = 'g-2'").await;
        device.cycle().await.expect("the switch ends");
        assert!(device.nothing_of_before().await);
        assert!(load_binding(db).await.is_none());
        assert_eq!(settings::get(db, SWITCH_KEY).await, None);
        assert_eq!(pending(db).await.map(|p| p.account).as_deref(), Some(B));
        device.done().await;
    }

    /// The key that left is the one that comes back (platform-spec 9.9):
    /// nothing is removed — bound to its vault, or after its binding was
    /// left at the removal (no account of Veydan Cloud) — whatever the
    /// storage answers.
    #[tokio::test]
    async fn the_same_key_coming_back_finds_everything() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        let db = &device.core.db;
        device.on_cloud(None).await;
        remember_left(db, A).await.unwrap();
        settings::set(db, "sync_last_run", "2020-01-01T00:00:00Z").await.unwrap();
        // Put here again after the last cycle: without the record of the key
        // that left, a storage with no vault would take it for another one.
        device.module.signs_as(A, Some(chrono::Utc::now().timestamp()));
        assert!(device.cycle().await.is_err(), "the storage does not answer");
        let host = Host::States(&NoStates);
        let no_vault = AppError::other(SyncError::NoVault);
        assert!(on_mismatch(&host, &device.core, &device.sync, &no_vault).await.unwrap().is_none());
        assert!(device.all_there().await);
        assert!(load_binding(db).await.is_some());

        join::leave(db, device.sync.registry()).await.unwrap();
        assert!(!owed(db).await);
        device.settle().await.unwrap();
        assert!(device.all_there().await);
        assert_eq!(settings::get(db, PREV_ACCOUNT_KEY).await.as_deref(), Some(A));
        device.done().await;
    }

    /// The device remembers whose key left it: another key that comes
    /// switches before the storage is read — with no record of the binding
    /// (a build before it), with a key older than the last cycle, with a
    /// storage that holds no vault or answers `no_account` — and without a
    /// binding at all the scheduler does it. The record goes with the data.
    #[tokio::test]
    async fn the_key_that_left_decides_whatever_the_storage_answers() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        let db = &device.core.db;
        device.on_cloud(None).await;
        remember_left(db, A).await.unwrap();
        settings::set(db, "sync_last_run", &chrono::Utc::now().to_rfc3339()).await.unwrap();
        device.module.signs_as(B, Some(1));
        assert!(check_own(db, &Account { pubkey: B.into(), since: Some(1) }).await.is_err());
        let lines = device.cycle().await.expect("switched before the storage is read");
        assert!(lines.iter().any(|l| l.contains("went from it")), "{lines:?}");
        assert!(device.nothing_of_before().await);
        assert_eq!(settings::get(db, PREV_ACCOUNT_KEY).await, None, "the record goes with the data");
        assert!(pending(db).await.is_some());
        device.done().await;

        // No binding: the scheduler switches; the storage that answers
        // `no_account` makes the join the person's step.
        let device = Device::synced().await;
        let db = &device.core.db;
        device.on_cloud(Some(A)).await;
        settings::set(db, CLOUD_HOSTS_KEY, &serde_json::to_string(&[refusing_host()]).unwrap()).await.unwrap();
        join::leave(db, device.sync.registry()).await.unwrap();
        remember_left(db, A).await.unwrap();
        assert!(!owed(db).await, "the key that left is still the one that signs");
        device.module.signs_as(B, Some(chrono::Utc::now().timestamp()));
        assert!(owed(db).await);
        device.settle().await.unwrap();
        assert!(device.nothing_of_before().await);
        let owed_join = pending(db).await.expect("the join is owed");
        assert_eq!((owed_join.account.as_str(), owed_join.step.as_deref()), (B, Some(STEP_NO_ACCOUNT)));
        assert!(!owed(db).await, "the person's step");
        device.done().await;
    }

    /// The preferences of the device a switch kept reach the vault of the
    /// next account only when they change on the device: the first cycle of
    /// the next binding takes them as synced. One changed since the switch
    /// goes out.
    #[tokio::test]
    async fn a_preference_of_the_device_is_kept_and_not_sent_to_the_next_vault() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        for changed in [false, true] {
            let device = Device::synced().await;
            let db = &device.core.db;
            device.on_cloud(Some(A)).await;
            device.module.signs_as(B, Some(1));
            device.cycle().await.unwrap();
            assert!(device.nothing_of_before().await);
            if changed {
                settings::set(db, LOCALE, "de").await.unwrap();
            }
            // A vault of the account of now, made here.
            join::bind(db, device.sync.registry(), "v-of-b", &Vmk([9; 32])).await.unwrap();
            assert_eq!(settings::get(db, config::VAULT_ACCOUNT_KEY).await.as_deref(), Some(B));
            let host = Host::States(&NoStates);
            assert!(matches!(before(&host, &device.core, &device.sync).await.unwrap(), Before::Go));
            assert_eq!(settings::get(db, HOLD_KEY).await, None);
            let table = device.sync.registry().table_of(SETTING_ENTITY).unwrap();
            assert_eq!(crate::rows::unsent(db, table).await.unwrap(), changed, "changed: {changed}");
            device.done().await;
        }
    }

    /// A device that switched before the record (the iPhone of 2026-12-10):
    /// no record, a key put here after its last cycle that went through,
    /// and the storage holds another vault — the switch is made. Without
    /// the mismatch, or with a key older than the last cycle, nothing.
    #[tokio::test]
    async fn a_device_stuck_on_the_vault_of_the_key_before_switches_at_the_mismatch() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        device.on_cloud(None).await;
        let host = Host::States(&NoStates);
        let (core, sync) = (&device.core, &device.sync);
        let mismatch = AppError::other(SyncError::VaultMismatch);
        let ran = chrono::DateTime::parse_from_rfc3339(&settings::get(&core.db, "sync_last_run").await.unwrap_or_else(
            || chrono::Utc::now().to_rfc3339(),
        ))
        .map(|t| t.timestamp())
        .unwrap_or_default();
        settings::set(&core.db, "sync_last_run", &chrono::Utc::now().to_rfc3339()).await.unwrap();

        device.module.signs_as(B, Some(ran - 60));
        assert!(on_mismatch(&host, core, sync, &mismatch).await.unwrap().is_none(), "a key older than the last cycle");
        device.module.signs_as(B, Some(chrono::Utc::now().timestamp() + 60));
        let other = AppError::other(SyncError::ForeignStorage);
        assert!(on_mismatch(&host, core, sync, &other).await.unwrap().is_none(), "no mismatch");
        assert_eq!(absent(&mismatch), Some(Absent::Other));
        assert_eq!(absent(&AppError::other(SyncError::NoVault)), Some(Absent::None));
        assert_eq!(absent(&other), None);
        assert_eq!(device.rows("things").await.len(), 2);

        let lines = on_mismatch(&host, core, sync, &mismatch).await.unwrap().expect("switched");
        assert!(!lines.is_empty());
        assert!(device.nothing_of_before().await);
        assert!(load_binding(&core.db).await.is_none());
        assert!(pending(&core.db).await.is_some());
        device.done().await;
    }

    /// A device with neither record (bound by a build before them) whose
    /// storage holds no vault at all, for a key put here after its last
    /// cycle: another account that has none yet cannot be told from the
    /// same account whose vault was deleted since, and the owner's rule
    /// wins over the risk to what that one did not sync (2026-12-10) —
    /// everything of before goes, as at any switch. A switch of a restore
    /// of the same account (`keep`) cut short goes on as it was begun.
    #[tokio::test]
    async fn a_device_with_no_record_and_no_vault_in_the_storage_forgets_as_any_switch() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        device.on_cloud(None).await;
        let (host, core, sync) = (Host::States(&NoStates), &device.core, &device.sync);
        settings::set(&core.db, "sync_last_run", "2020-01-01T00:00:00Z").await.unwrap();
        device.module.signs_as(B, Some(chrono::Utc::now().timestamp()));
        let before = FORGETS.load(Ordering::SeqCst);
        let lines = on_mismatch(&host, core, sync, &AppError::other(SyncError::NoVault)).await.unwrap().expect("switched");
        assert!(lines.iter().any(|l| l.contains("went from it")), "{lines:?}");
        assert!(device.nothing_of_before().await);
        assert_eq!(FORGETS.load(Ordering::SeqCst), before + 1);
        assert!(load_binding(&core.db).await.is_none());
        assert_eq!(device.left().await.len(), 2, "the vault left can be joined again");
        assert_eq!(pending(&core.db).await.map(|p| p.account).as_deref(), Some(B));
        device.done().await;

        let device = Device::synced().await;
        let (core, sync) = (&device.core, &device.sync);
        device.on_cloud(None).await;
        join::leave(&core.db, sync.registry()).await.unwrap();
        settings::set_json(&core.db, SWITCH_KEY, &Switch { from: device.vault.clone(), account: A.into(), at: 7, keep: true, tried: 0 })
            .await
            .unwrap();
        device.settle().await.unwrap();
        assert!(device.all_there().await, "the restore of the same account keeps it");
        assert_eq!(pending(&core.db).await.map(|p| p.at), Some(7));
        device.done().await;
    }

    /// The refusal of vstore when the identity has no account of Veydan
    /// Cloud, as the storage carries it into a cycle.
    fn no_account_refusal() -> AppError {
        AppError::other(SyncError::Auth(
            "get: 403 Forbidden no_account: the signer has no account of Veydan Cloud (request a0390133497e899c)".into(),
        ))
    }

    /// A device with neither record whose key, put here after its last
    /// cycle, has no account of Veydan Cloud (QA 2026-12-10, F11: `403
    /// no_account` every cycle, the notes of the account before shown under
    /// the new one): it switches as with no vault — everything of before
    /// goes —, the binding is left and the join is the person's step of a
    /// first start. A key older than the last cycle is the account's own:
    /// nothing, the cycle ends with the refusal.
    #[tokio::test]
    async fn no_account_of_veydan_cloud_for_a_key_newer_than_the_last_cycle_switches() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        device.on_cloud(None).await;
        let (host, core, sync) = (Host::States(&NoStates), &device.core, &device.sync);
        let refused = no_account_refusal();
        assert_eq!(absent(&refused), Some(Absent::NoAccount));
        settings::set(&core.db, "sync_last_run", &chrono::Utc::now().to_rfc3339()).await.unwrap();
        device.module.signs_as(B, Some(chrono::Utc::now().timestamp() - 3600));
        assert!(on_mismatch(&host, core, sync, &refused).await.unwrap().is_none(), "a key older than the last cycle");
        assert!(load_binding(&core.db).await.is_some());
        assert!(device.all_there().await);

        settings::set(&core.db, "sync_last_run", "2020-01-01T00:00:00Z").await.unwrap();
        device.module.signs_as(B, Some(chrono::Utc::now().timestamp()));
        on_mismatch(&host, core, sync, &refused).await.unwrap().expect("switched");
        assert!(device.nothing_of_before().await);
        assert!(load_binding(&core.db).await.is_none());
        assert_eq!(pending(&core.db).await.map(|p| p.account).as_deref(), Some(B));
        device.done().await;
    }

    /// A host of Veydan Cloud that refuses every request as vstore refuses
    /// a signer with no account there (`403 no_account`, spec/vstore.md §2).
    fn refusing_host() -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                std::thread::spawn(move || {
                    let (mut seen, mut buf) = (Vec::new(), [0u8; 4096]);
                    while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => seen.extend_from_slice(&buf[..n]),
                        }
                    }
                    let body = br#"{"error":{"code":"no_account","message":"the signer has no account of Veydan Cloud"},"request_id":"r1"}"#;
                    let head = format!(
                        "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\nx-veydan-error: no_account\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                });
            }
        });
        url
    }

    /// The same through a cycle, the storage answering as vstore does: the
    /// device heals, takes away what the account before left and the join
    /// is the step `no_account` of the person, the step of sync of a first
    /// start.
    #[tokio::test]
    async fn a_cycle_that_meets_no_account_heals_into_the_step_of_a_first_start() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        device.on_cloud(None).await;
        let db = &device.core.db;
        settings::set(db, CLOUD_HOSTS_KEY, &serde_json::to_string(&[refusing_host()]).unwrap()).await.unwrap();
        settings::set(db, "sync_last_run", "2020-01-01T00:00:00Z").await.unwrap();
        device.module.signs_as(B, Some(chrono::Utc::now().timestamp()));
        let lines = device.cycle().await.expect("the switch ends the cycle");
        assert!(lines.iter().any(|l| l.contains("went from it")), "{lines:?}");
        assert!(device.nothing_of_before().await);
        assert!(load_binding(db).await.is_none());
        let owed_join = pending(db).await.expect("the join is owed");
        assert_eq!((owed_join.account.as_str(), owed_join.step.as_deref()), (B, Some(STEP_NO_ACCOUNT)));
        assert!(!owed(db).await, "the person's step: no try by itself");
        device.done().await;
    }

    /// The word `no_account` is read as a whole wherever the refusal
    /// carries it; a join by itself that meets it is the person's step.
    #[test]
    fn no_account_is_the_step_of_a_first_start() {
        assert!(no_account(&no_account_refusal().to_string()));
        assert!(no_account("join: auth: get: 403 Forbidden no_account"));
        assert!(!no_account("auth: get: 403 Forbidden suspended: the account is suspended"));
        assert!(!no_account("storage: no_accounts_here"));
        assert!(matches!(classify(no_account_refusal()), Joined::Step(step) if step == STEP_NO_ACCOUNT));
        assert!(matches!(classify(AppError::other("storage: get: connection refused")), Joined::Later(_)));
        assert!(matches!(classify(AppError::other(SyncError::Auth("get: 403 Forbidden suspended".into()))), Joined::Step(_)));
    }

    /// The removal of the key of an account whose account of Veydan Cloud
    /// was deleted on another device (its vault with it): the last sync
    /// meets `no_account`, has nothing to wait for and leaves the binding
    /// right there, removing nothing, and the device remembers whose key
    /// left. The next key, another account's, takes it all from the device
    /// (whatever its storage answers); the same key coming back would find
    /// it. Any other refusal is the person's to decide, the binding kept.
    #[tokio::test]
    async fn the_last_sync_that_meets_no_account_leaves_the_rows_for_the_next_key_to_decide() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        device.on_cloud(Some(A)).await;
        let db = &device.core.db;
        settings::set(db, CLOUD_HOSTS_KEY, &serde_json::to_string(&[refusing_host()]).unwrap()).await.unwrap();
        let met = device.cycle().await.expect_err("the storage of the account refuses it");
        assert!(no_account(&met.to_string()), "{met}");
        assert!(load_binding(db).await.is_some(), "a cycle of the account of the binding leaves nothing");

        for why in ["storage: get: connection refused", "the last sync did not end in time"] {
            let refused = unsynced(&device.core, device.sync.registry(), why.into()).await.expect_err(why);
            assert!(refused.to_string().starts_with(WORD_UNSYNCED), "{refused}");
            assert!(load_binding(db).await.is_some(), "the person decides: {why}");
        }
        assert_eq!(settings::get(db, PREV_ACCOUNT_KEY).await, None);

        unsynced(&device.core, device.sync.registry(), met.to_string()).await.expect("nothing to wait for: the key goes");
        assert!(load_binding(db).await.is_none(), "the binding is left");
        assert_eq!(settings::get(db, config::VAULT_ACCOUNT_KEY).await, None, "and its record");
        assert_eq!(settings::get(db, PREV_ACCOUNT_KEY).await.as_deref(), Some(A), "whose key leaves is remembered");
        assert!(device.all_there().await);
        assert_eq!(device.left().await.len(), 2, "the vault left can be joined again");
        unsynced(&device.core, device.sync.registry(), met.to_string()).await.expect("left once");

        // The key is gone; the next one signs, with no account of Veydan
        // Cloud either: the scheduler takes the data of before away.
        let before = FORGETS.load(Ordering::SeqCst);
        device.module.signs_as(B, Some(chrono::Utc::now().timestamp()));
        assert!(owed(db).await);
        device.settle().await.unwrap();
        assert!(device.nothing_of_before().await);
        assert_eq!(FORGETS.load(Ordering::SeqCst), before + 1);
        assert!(settings::get(db, SWITCH_KEY).await.is_none());
        assert_eq!(pending(db).await.and_then(|p| p.step).as_deref(), Some(STEP_NO_ACCOUNT));
        assert!(!owed(db).await);
        device.done().await;
    }

    /// What names the vault of the binding outside the device (the escrow
    /// of the twelve words, a link) waits while the binding is not of the
    /// account of now, or may not be, or a switch is under way.
    #[tokio::test]
    async fn the_vault_of_another_account_is_named_nowhere() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        let db = &device.core.db;
        let b = Account { pubkey: B.into(), since: Some(1) };
        check_own(db, &b).await.expect("a storage of the person's own is of no account");
        device.on_cloud(Some(A)).await;
        let refused = check_own(db, &b).await.expect_err("another account's");
        assert!(refused.to_string().starts_with(WORD_SWITCHING), "{refused}");
        device.on_cloud(Some(B)).await;
        check_own(db, &b).await.expect("its own");
        device.on_cloud(None).await;
        settings::set(db, "sync_last_run", "2020-01-01T00:00:00Z").await.unwrap();
        let later = Account { pubkey: B.into(), since: Some(chrono::Utc::now().timestamp()) };
        assert!(check_own(db, &later).await.is_err(), "a key newer than the last cycle waits for it");
        check_own(db, &b).await.expect("a key older than the last cycle");
        settings::set_json(db, PENDING_KEY, &Pending { account: B.into(), at: 1, forgot: Forgot::default(), step: None, tried: 0 })
            .await
            .unwrap();
        assert!(check_own(db, &b).await.is_err(), "a join owed beside a binding (the moment it is made)");
        settings::delete(db, PENDING_KEY).await.unwrap();
        let begun = Switch { from: device.vault.clone(), account: B.into(), at: 1, keep: false, tried: 0 };
        settings::set_json(db, SWITCH_KEY, &begun).await.unwrap();
        assert!(check_own(db, &b).await.is_err(), "a switch begun, the binding not left yet");
        // The binding left, a join owed that waits for the person (no vault
        // in the storage, the step skipped): nothing to name, nothing held.
        join::leave(db, device.sync.registry()).await.unwrap();
        settings::delete(db, SWITCH_KEY).await.unwrap();
        settings::set_json(db, PENDING_KEY, &Pending { account: B.into(), at: 1, forgot: Forgot::default(), step: Some(STEP_NO_VAULT.into()), tried: 3 })
            .await
            .unwrap();
        check_own(db, &b).await.expect("no binding: no vault to name");
        settings::set_json(db, SWITCH_KEY, &begun).await.unwrap();
        check_own(db, &b).await.expect("no binding, a switch cut short after the leave");
        device.done().await;
    }

    /// A binding made on Veydan Cloud is of the account that signs; a leave
    /// forgets whose it was; a binding ends the join owed after a switch.
    #[tokio::test]
    async fn a_binding_records_its_account_and_ends_the_join_owed() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        let db = &device.core.db;
        assert_eq!(settings::get(db, config::VAULT_ACCOUNT_KEY).await, None, "a folder is of no account");
        remember_left(db, B).await.unwrap();
        assert_eq!(settings::get(db, PREV_ACCOUNT_KEY).await, None, "a key that leaves a folder is of no account");
        device.on_cloud(None).await;
        settings::set_json(db, PENDING_KEY, &Pending { account: A.into(), at: 1, forgot: Forgot::default(), step: None, tried: 0 })
            .await
            .unwrap();
        let vmk = Vmk([3; 32]);
        device.bind(&vmk).await;
        assert_eq!(settings::get(db, config::VAULT_ACCOUNT_KEY).await.as_deref(), Some(A));
        assert!(pending(db).await.is_none());
        join::leave(db, device.sync.registry()).await.unwrap();
        assert_eq!(settings::get(db, config::VAULT_ACCOUNT_KEY).await, None);
        device.done().await;
    }

    /// Sync is off, so no cycle runs to switch: the scheduler switches a
    /// binding of another account all the same; its own it leaves alone.
    #[tokio::test]
    async fn with_sync_off_the_scheduler_switches_a_binding_of_another_account() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        let db = &device.core.db;
        device.on_cloud(Some(A)).await;
        settings::set(db, "sync_enabled", "0").await.unwrap();
        assert!(!owed(db).await, "its own account");
        device.module.signs_as(B, Some(1));
        assert!(owed(db).await);
        device.settle().await.unwrap();
        assert!(load_binding(db).await.is_none());
        assert!(device.nothing_of_before().await);
        assert_eq!(pending(db).await.map(|p| p.account).as_deref(), Some(B));
        settings::set(db, "sync_enabled", "1").await.unwrap();
        device.done().await;
    }

    /// A switch cut short (the app stopped) is ended by the scheduler, which
    /// has no binding to cycle: what is left of the account before goes, and
    /// the join is owed.
    #[tokio::test]
    async fn a_switch_cut_short_is_ended_without_a_binding() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::synced().await;
        let db = &device.core.db;
        device.on_cloud(Some(A)).await;
        join::leave(db, device.sync.registry()).await.unwrap();
        settings::set_json(db, SWITCH_KEY, &Switch { from: device.vault.clone(), account: B.into(), at: 5, keep: false, tried: 0 })
            .await
            .unwrap();
        assert!(owed(db).await);
        device.module.signs_as(B, Some(1));
        device.settle().await.unwrap();
        assert_eq!(settings::get(db, SWITCH_KEY).await, None);
        let pending = pending(db).await.expect("the join is owed");
        assert_eq!((pending.account.as_str(), pending.at), (B, 5));
        assert!(device.nothing_of_before().await);
        device.done().await;
    }

    /// A restore or a link on a device whose key was removed (`leave_for`):
    /// the caller's word that the binding is of the account that comes
    /// keeps what the device holds only when the device knows it — the key
    /// that left was that account's, or, with no record of it, the binding
    /// is recorded as its —; with neither record everything goes. The
    /// record of the key that left goes either way.
    #[tokio::test]
    async fn a_restore_keeps_the_data_only_of_the_account_the_device_knows_it_for() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let host = Host::States(&NoStates);
        let cases = [
            (Some(A), None, true),
            (Some(B), None, false),
            (Some(B), Some(A), false),
            (None, Some(A), true),
            (None, Some(B), false),
            (None, None, false),
        ];
        for (left, recorded, kept) in cases {
            let device = Device::synced().await;
            let db = &device.core.db;
            device.on_cloud(recorded).await;
            if let Some(left) = left {
                remember_left(db, left).await.unwrap();
            }
            let forgot = leave_for(&host, &device.core, device.sync.registry(), A, true).await.unwrap();
            assert_eq!(device.all_there().await, kept, "left {left:?}, recorded {recorded:?}");
            assert_eq!(forgot.removed > 0, !kept);
            assert_eq!(device.module.forgot.load(Ordering::SeqCst), usize::from(!kept), "the module with the rest");
            assert!(load_binding(db).await.is_none());
            assert_eq!(settings::get(db, PREV_ACCOUNT_KEY).await, None);
            assert_eq!(settings::get(db, SWITCH_KEY).await, None);
            device.done().await;
        }
        // The caller's word that it is another account's is never overruled.
        let device = Device::synced().await;
        device.on_cloud(Some(A)).await;
        remember_left(&device.core.db, A).await.unwrap();
        leave_for(&host, &device.core, device.sync.registry(), A, false).await.unwrap();
        assert!(device.nothing_of_before().await);
        device.done().await;
    }

    /// QA 2026-12-10, R4: a device bound to no vault whose key left — its
    /// last sync met `no_account` and left the binding, or its sync was
    /// never on — owes a switch by its records alone; a restore or a link
    /// for another account ends it (`leave_for`): everything of before
    /// goes, the join pending for the key that left with it, and no record
    /// is left for the first cycle of the account that comes to switch
    /// again over what the restore put in place. The same key coming back
    /// keeps everything, and its own join pending.
    #[tokio::test]
    async fn a_restore_on_a_device_bound_to_no_vault_ends_the_switch_its_records_owe() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let host = Host::States(&NoStates);
        for (comes, kept) in [(A, true), (B, false)] {
            let device = Device::synced().await;
            let db = &device.core.db;
            device.on_cloud(Some(A)).await;
            unsynced(&device.core, device.sync.registry(), format!("auth: get: 403 Forbidden {STEP_NO_ACCOUNT}: none"))
                .await
                .expect("the binding left, the key remembered");
            let step = Pending { account: A.into(), at: 1, forgot: Forgot::default(), step: Some(STEP_NO_ACCOUNT.into()), tried: 1 };
            settings::set_json(db, PENDING_KEY, &step).await.unwrap();
            assert!(load_binding(db).await.is_none());
            assert!(unfinished(db).await, "the key that left owes the switch");

            let forgot = leave_for(&host, &device.core, device.sync.registry(), comes, true).await.unwrap();
            assert!(!unfinished(db).await, "nothing owes a switch any more");
            assert_eq!(settings::get(db, PREV_ACCOUNT_KEY).await, None);
            assert_eq!(settings::get(db, SWITCH_KEY).await, None);
            assert_eq!(pending(db).await.is_some(), kept, "the join pending is the account's that comes, or goes");
            assert_eq!(device.all_there().await, kept, "comes {comes}");
            assert_eq!(forgot.removed > 0, !kept);
            assert_eq!(device.left().await.len(), 2, "what was synced with the vault left stays for a join of it");

            // The first cycle under the account that comes makes no switch.
            device.module.signs_as(comes, Some(chrono::Utc::now().timestamp()));
            let forgets = device.module.forgot.load(Ordering::SeqCst);
            assert!(!owed(db).await, "the scheduler owes nothing");
            let e = device.cycle().await.expect_err("no vault joined");
            assert!(!e.to_string().contains(WORD_SWITCH_WAITS), "{e}");
            assert_eq!(device.module.forgot.load(Ordering::SeqCst), forgets, "nothing forgotten again");
            device.done().await;
        }
        // A switch begun and not ended owes it too, with no key that left.
        let device = Device::synced().await;
        let db = &device.core.db;
        device.on_cloud(Some(A)).await;
        settings::set_json(db, SWITCH_KEY, &Switch { from: device.vault.clone(), account: B.into(), at: 1, keep: false, tried: 1 })
            .await
            .unwrap();
        assert!(unfinished(db).await);
        settings::delete(db, SWITCH_KEY).await.unwrap();
        settings::set_json(db, PENDING_KEY, &Pending { account: B.into(), at: 1, forgot: Forgot::default(), step: None, tried: 0 })
            .await
            .unwrap();
        assert!(!unfinished(db).await, "a join pending owes no switch: what is here is the account's it waits for");
        device.done().await;
    }

    /// The key row of the lock on a device: its key, and the hash of its
    /// lock (none: no lock).
    async fn key_row(device: &Device) -> Option<(String, Option<String>)> {
        sqlx::query_as("SELECT vault_id, lock_hash FROM password_vault")
            .fetch_optional(&device.core.db)
            .await
            .unwrap()
    }

    /// A lock of PIN `pin` on the device, the key of the account of now in
    /// the box of the messenger, and a cycle that sends the key row.
    async fn with_lock(device: &Device, pin: &str) {
        device.lock().set(Some(pin.into()), None, Some("pin".into()), None).await.unwrap();
        device.lock().secret_box("messenger").put("identity.nsec", b"the key of now").await.unwrap();
        device.cycle().await.unwrap();
        assert!(key_row(device).await.is_some_and(|(_, hash)| hash.is_some()));
    }

    /// What the box of the messenger holds under the key in use.
    async fn key_of_now(device: &Device) -> Vec<u8> {
        device.lock().secret_box("messenger").get("identity.nsec").await.unwrap().expect("the key").to_vec()
    }

    /// The lock is the account's (platform-spec 9.9, the owner 2026-12-10):
    /// a switch to another account takes it from the device with every row
    /// — the key row gives way to a fresh key with no lock, and the key of
    /// the account of now in the messenger's box moves to it —, and the
    /// vault of the next account, which has a lock of its own, is joined as
    /// by a new device: its lock comes, and no lock of this device refuses
    /// the join.
    #[tokio::test]
    async fn a_switch_takes_the_lock_and_the_next_vault_brings_its_own() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let next = Device::locked().await;
        with_lock(&next, "9999").await;
        let device = Device::locked().await;
        with_lock(&device, "1234").await;
        let (before, _) = key_row(&device).await.unwrap();
        device.on_cloud(Some(A)).await;
        device.module.signs_as(B, Some(1));

        device.cycle().await.expect("the switch ends the cycle");
        assert!(device.nothing_of_before().await);
        let (after, hash) = key_row(&device).await.expect("a key row of no lock");
        assert_ne!(after, before, "a fresh key: no key of the account before is left");
        assert_eq!(hash, None);
        let status = device.lock().status().await;
        assert!(!status.enabled && !status.locked && !status.has_recovery);
        assert_eq!(key_of_now(&device).await, b"the key of now");
        let owed_join = pending(&device.core.db).await.expect("the join is owed");
        assert_eq!(
            owed_join.forgot,
            Forgot { removed: 6, kept: 0 },
            "the item of the handler, t-1, t-2, g-1, the setting of the account and the lock"
        );

        // The vault of the next account (a folder here) holds its lock.
        let cfg = SyncConfig {
            enabled: true,
            backend: "folder".into(),
            folder_path: next.folder.path().to_string_lossy().into_owned(),
            ..SyncConfig::default()
        };
        config::save_config(&device.core.db, &cfg).await.unwrap();
        join::join(&device.host(), &device.core, device.sync.registry(), "a passphrase")
            .await
            .expect("joined: no lock of this device stands in the way");
        assert_eq!(key_row(&device).await, key_row(&next).await, "the key row of the vault");
        let lock = device.lock();
        lock.refresh_after_sync().await;
        assert!(lock.status().await.enabled && lock.is_locked().await, "the lock of the vault");
        assert!(lock.unlock("1234").await.is_err(), "the lock of before is gone");
        assert!(lock.unlock("9999").await.unwrap());
        assert_eq!(key_of_now(&device).await, b"the key of now", "moved to the key of the vault");
        next.core.db.close().await;
        device.done().await;
    }

    /// The same key coming back finds its lock as it was, with everything.
    #[tokio::test]
    async fn the_same_key_coming_back_keeps_the_lock() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::locked().await;
        with_lock(&device, "1234").await;
        let before = key_row(&device).await;
        device.on_cloud(None).await;
        remember_left(&device.core.db, A).await.unwrap();
        device.module.signs_as(A, Some(chrono::Utc::now().timestamp()));
        assert!(device.cycle().await.is_err(), "the storage does not answer");
        assert!(device.all_there().await);
        assert_eq!(key_row(&device).await, before);
        device.lock().lock();
        assert!(device.lock().status().await.enabled);
        assert!(device.lock().unlock("1234").await.unwrap());
        assert_eq!(key_of_now(&device).await, b"the key of now");
        device.done().await;
    }

    /// The lock of the account before closed: the rows go, the lock waits
    /// for the unlock — what is under its key, the key of the account of
    /// now among it, would go unread —, and the switch with it: the vault
    /// before is not left, nothing is joined. The unlock lets it end.
    #[tokio::test]
    async fn a_closed_lock_of_the_account_before_holds_the_switch_until_the_unlock() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let device = Device::locked().await;
        let db = &device.core.db;
        with_lock(&device, "1234").await;
        device.on_cloud(Some(A)).await;
        device.module.signs_as(B, Some(1));
        device.lock().lock();

        let refused = device.cycle().await.expect_err("the switch waits");
        assert!(refused.to_string().starts_with(&format!("{WORD_SWITCH_WAITS}: {WAITS_LOCKED}")), "{refused}");
        assert!(device.rows("things").await.is_empty());
        assert!(device.lock().status().await.enabled);
        assert!(load_binding(db).await.is_some(), "the vault before is not left");
        assert!(pending(db).await.is_none(), "nothing is joined");

        assert!(device.lock().unlock("1234").await.unwrap());
        device.cycle().await.expect("the switch ends");
        assert!(!device.lock().status().await.enabled);
        assert_eq!(key_of_now(&device).await, b"the key of now");
        assert!(load_binding(db).await.is_none());
        assert_eq!(pending(db).await.map(|p| p.account).as_deref(), Some(B));
        device.done().await;
    }
}
