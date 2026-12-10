// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The key row: one random key wrapped by the secret of the lock and,
//! optionally, by a recovery code, with the parameters of the lock next to
//! the wrap they match; and the wraps of keys that a synced row replaced.

use crate::attempts::Scope;
use crate::crypto::{
    decrypt, derive_kek, encrypt, field_aad, random_salt, unwrap_key, wrap_key, CryptoError,
    KdfParams, SecretKey, KDF_ITERATIONS, KDF_MEMORY_KIB, KDF_PARALLELISM,
};
use crate::error::{Error, Result};
use crate::state::MemoryUpdate;
use crate::{recovery, secrets, Event, KeyUser, Lock, Rekey};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite, SqliteConnection, SqliteExecutor, Transaction};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Id of the only `password_vault` row.
pub const ROW_ID: &str = "default";
/// Wraps the vault while no PIN or password is set. Known from the sources:
/// it only keeps the storage format uniform, it does not protect the data.
pub const DEFAULT_SECRET: &str = "veydan-no-lock";
/// `lock_kind` value marking a row wrapped with `DEFAULT_SECRET`.
pub(crate) const KIND_NONE: &str = "none";

/// `app_settings` key of the key wraps that a synced row took the place of. Not synced.
pub(crate) const REPLACED_KEYS: &str = "vault_replaced_keys";
/// `lock_state` key of a number that grows with every write of
/// [`REPLACED_KEYS`], in the same transaction: a read of a box tells by it
/// that the replaced keys changed while it read (`SecretBox::read`). Local,
/// never synced; in the lock's own table, not among the settings of the app.
pub(crate) const REPLACED_GEN: &str = "vault_replaced_gen";
/// A write bound to the key of the row found another key there: a synced
/// row took its place since the write was prepared. Nothing was written.
pub(crate) const ERR_ROW_CHANGED: &str = "the key row changed since the wrap was prepared";
/// A wrap handed back to be stored has not the shape of one: nothing was
/// written.
pub(crate) const ERR_WRAP_MALFORMED: &str = "the recovery wrap kept is not a wrap";
/// A reset found the key row or the replaced keys changed since it judged
/// what the boxes hold ([`Lock::reset`]); [`Lock::give_up_unread`] found
/// another key row than the one in memory. Nothing was removed.
pub(crate) const ERR_KEYS_CHANGED: &str =
    "the keys of the vault changed in the meantime; try again";
/// [`Lock::open_replaced_keys`] could not try the secret: the key row
/// changed under it again and again. Nothing was judged and nothing counted.
pub(crate) const ERR_NOT_TRIED: &str =
    "the keys of the vault changed while the secret was tried; try again";
/// A key could not be derived to try a secret with (the derivation failed
/// on this device now: memory, a task that died). Says nothing of the
/// secret or of the wrap: [`Lock::give_up_unread`] gives nothing up on it.
pub(crate) const ERR_KDF_FAILED: &str =
    "the key could not be derived on this device now; try again";
/// The list of replaced keys is not JSON at all (cut short, written over):
/// the entries of it that still read are tried, the rest nothing reads.
/// A list that is JSON of another shape is a newer app's
/// ([`Error::RowUnsupported`]).
pub(crate) const ERR_LIST_DAMAGED: &str = "the list of replaced keys of the vault does not read";
/// The word [`Lock::give_up_unread`] takes as the consent of the person:
/// the screen has them type it.
pub const GIVE_UP_WORD: &str = "DELETE";
/// [`Lock::give_up_unread`] was called without [`GIVE_UP_WORD`].
pub const ERR_NOT_CONFIRMED: &str = "The confirmation word does not match";
/// [`Lock::reset`] was asked of a vault the lock opens — open in memory,
/// or behind a closed lock whose secret opens the key row: the reset is
/// only the way out of a vault the lock does not open (a mismatch), never
/// a way to empty one. Nothing was removed.
pub const ERR_NOT_MISMATCH: &str =
    "The lock opens the vault, so it is not reset; nothing was removed";
/// [`Lock::reset`] found no key row: nothing to reset (the row went while
/// the person confirmed). Nothing was removed.
pub const ERR_NO_VAULT: &str =
    "This device has no key row of the vault, so there is nothing to reset; nothing was removed";
/// [`Lock::give_up_unread`] found nothing to give up: no replaced key
/// waits and the lock opens the key of the row.
pub const ERR_NOTHING_WAITS: &str = "Nothing on this device waits for an earlier key";
/// Why a device is not let into a vault: see [`Lock::check_replaceable`].
pub const ERR_JOIN_OWN_LOCK: &str = "Passwords or messenger keys on this device are behind the lock it has now: one set here, or that of a vault it was connected to before. Turn the lock off on this device, then connect to the vault again.";

pub(crate) struct VaultRow {
    vault_id: String,
    crypto_version: i64,
    kdf_memory: i64,
    kdf_iterations: i64,
    kdf_parallelism: i64,
    kdf_salt: String,
    wrapped_key: String,
    recovery_salt: Option<String>,
    recovery_wrapped_key: Option<String>,
    /// What the second wrap is made from: 1 a code, 2 the Recovery Key
    /// (platform-spec 8.1). Meaningful while `recovery_wrapped_key` is set.
    recovery_version: i64,
    lock_hash: Option<String>,
    lock_kind: Option<String>,
    lock_hint: Option<String>,
}

/// The lock as the key row carries it, so every device checks the same secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockMeta {
    /// PHC string of Argon2, as 4.0.7 writes and checks it.
    pub hash: String,
    /// `pin` | `password`; missing means `password`.
    pub kind: Option<String>,
    pub hint: Option<String>,
}

/// What the key row says about the lock: the three forms 4.0.7 writes, or no row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncedLock {
    /// No key row yet.
    NoRow,
    /// Row without lock fields: 4.0.7 creates the row so (`ensure_key`) and
    /// fills the fields later, and only while the vault is open. Says nothing
    /// about the lock: the default secret is tried, and a key it does not
    /// open is behind a lock.
    Unstated,
    /// Wrapped with `DEFAULT_SECRET`: no PIN on any device.
    Default,
    Meta(LockMeta),
}

fn decode_salt(b64: &str) -> std::result::Result<[u8; 16], CryptoError> {
    let raw = B64.decode(b64).map_err(|_| CryptoError::Kdf)?;
    raw.try_into().map_err(|_| CryptoError::Kdf)
}

fn kdf_params(
    memory: i64,
    iterations: i64,
    parallelism: i64,
    salt: &str,
) -> std::result::Result<KdfParams, CryptoError> {
    Ok(KdfParams {
        memory_kib: u32::try_from(memory).unwrap_or(u32::MAX),
        iterations: u32::try_from(iterations).unwrap_or(u32::MAX),
        parallelism: u32::try_from(parallelism).unwrap_or(u32::MAX),
        salt: decode_salt(salt)?,
    })
}

/// What a wrap of the vault key — the key row, or one kept of an earlier
/// row — is to this build.
enum Wrap {
    /// This build opens such a wrap, with these parameters.
    Ours(KdfParams),
    /// `crypto_version` 1 and a salt that does not decode or parameters
    /// that are none (zero, negative): damage, not a newer app. No secret
    /// opens it.
    Damaged,
    /// Another `crypto_version`, or parameters over this build's maxima:
    /// a newer app wrote it ([`Error::RowUnsupported`]).
    Newer,
}

fn wrap_kind(version: i64, memory: i64, iterations: i64, parallelism: i64, salt: &str) -> Wrap {
    if version != 1 || crate::crypto::kdf_over_maxima(memory, iterations, parallelism) {
        return Wrap::Newer;
    }
    match kdf_params(memory, iterations, parallelism, salt) {
        Ok(params) if params.supported() => Wrap::Ours(params),
        _ => Wrap::Damaged,
    }
}

/// Whether the key row is one this build may judge: not one a newer app
/// wrote (another `crypto_version`, key-derivation parameters over this
/// build's maxima). A lock that does not open such a row says nothing of
/// the secret given. A row of this version that is damaged — a salt that
/// does not decode — is this build's: nothing opens it but its recovery
/// key, and it is a mismatch.
fn row_supported(row: &VaultRow) -> bool {
    !matches!(
        wrap_kind(
            row.crypto_version,
            row.kdf_memory,
            row.kdf_iterations,
            row.kdf_parallelism,
            &row.kdf_salt,
        ),
        Wrap::Newer
    )
}

/// What of the key row a judgement stands on: its key, the wrap of it, the
/// lock it names and its second wrap (the recovery key). A row with the
/// same vault id and another wrap or lock (a PIN changed on another device
/// came by sync) is not the row that was judged; nor is one whose second
/// wrap came or changed since (a recovery key set on another device, the
/// words of the Cloud stored: [`store_recovery`] touches only those
/// columns) — what a reset or a give-up deletes in a true mismatch that
/// recovery key may read, and the word of the person about it
/// ([`Error::RecoveryUnused`]) was asked of the row judged.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RowPrint {
    vault_id: String,
    crypto_version: i64,
    kdf: (i64, i64, i64),
    kdf_salt: String,
    wrapped_key: String,
    lock_hash: Option<String>,
    recovery_salt: Option<String>,
    recovery_wrapped_key: Option<String>,
    recovery_version: i64,
}

impl RowPrint {
    fn of(row: &VaultRow) -> Self {
        Self {
            vault_id: row.vault_id.clone(),
            crypto_version: row.crypto_version,
            kdf: (row.kdf_memory, row.kdf_iterations, row.kdf_parallelism),
            kdf_salt: row.kdf_salt.clone(),
            wrapped_key: row.wrapped_key.clone(),
            lock_hash: row.lock_hash.clone(),
            recovery_salt: row.recovery_salt.clone(),
            recovery_wrapped_key: row.recovery_wrapped_key.clone(),
            recovery_version: row.recovery_version,
        }
    }
}

/// Whether what a reset or a give-up deletes in a true mismatch may be
/// read by the recovery key of the row: the row has one, and the key of
/// the row is not at hand (`row_key_at_hand`: carried by the reset, read by
/// the give-up). Both ask the person's word then ([`Error::RecoveryUnused`]),
/// and the status tells the screen by the same rule
/// ([`Lock::asks_recovery`]).
fn recovery_reads_what_goes(row: &VaultRow, row_key_at_hand: bool) -> bool {
    !row_key_at_hand && row.recovery_wrapped_key.is_some()
}

fn kdf_from_row(row: &VaultRow) -> std::result::Result<KdfParams, CryptoError> {
    kdf_params(
        row.kdf_memory,
        row.kdf_iterations,
        row.kdf_parallelism,
        &row.kdf_salt,
    )
}

type RawRow = (
    String,
    i64,
    i64,
    i64,
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The vault id of the key row and the hash of the lock it states.
pub(crate) async fn lock_of_row(
    executor: impl SqliteExecutor<'_>,
) -> Result<Option<(String, Option<String>)>> {
    sqlx::query_as("SELECT vault_id, lock_hash FROM password_vault WHERE id = ?")
        .bind(ROW_ID)
        .fetch_optional(executor)
        .await
        .map_err(Error::db)
}

pub(crate) async fn load_row(executor: impl SqliteExecutor<'_>) -> Result<Option<VaultRow>> {
    let row = sqlx::query_as::<_, RawRow>(
        "SELECT vault_id, crypto_version, kdf_memory, kdf_iterations, kdf_parallelism, kdf_salt,
                wrapped_key, recovery_salt, recovery_wrapped_key, recovery_version,
                lock_hash, lock_kind, lock_hint
         FROM password_vault WHERE id = ?",
    )
    .bind(ROW_ID)
    .fetch_optional(executor)
    .await
    .map_err(Error::db)?;
    Ok(row.map(|r| VaultRow {
        vault_id: r.0,
        crypto_version: r.1,
        kdf_memory: r.2,
        kdf_iterations: r.3,
        kdf_parallelism: r.4,
        kdf_salt: r.5,
        wrapped_key: r.6,
        recovery_salt: r.7,
        recovery_wrapped_key: r.8,
        recovery_version: r.9,
        lock_hash: r.10,
        lock_kind: r.11,
        lock_hint: r.12,
    }))
}

fn form_of(row: Option<VaultRow>) -> SyncedLock {
    let Some(row) = row else {
        return SyncedLock::NoRow;
    };
    match (row.lock_hash, row.lock_kind) {
        (Some(hash), kind) => SyncedLock::Meta(LockMeta {
            hash,
            kind,
            hint: row.lock_hint,
        }),
        (None, Some(kind)) if kind == KIND_NONE => SyncedLock::Default,
        (None, _) => SyncedLock::Unstated,
    }
}

/// The form of the key row.
pub async fn synced_lock(executor: impl SqliteExecutor<'_>) -> Result<SyncedLock> {
    Ok(form_of(load_row(executor).await?))
}

/// Write the lock into the key row of the key `vault_id`; `None` marks it
/// as wrapped with `DEFAULT_SECRET`. The lock belongs to the wrap it was
/// checked against: a row of another key (a synced row came since) is
/// left alone, and the error is [`ERR_ROW_CHANGED`]; so is no row.
pub async fn store_lock_meta(
    executor: impl SqliteExecutor<'_>,
    vault_id: &str,
    meta: Option<&LockMeta>,
) -> Result<()> {
    let (hash, kind, hint) = match meta {
        Some(m) => (Some(m.hash.as_str()), m.kind.as_deref(), m.hint.as_deref()),
        None => (None, Some(KIND_NONE), None),
    };
    let written = sqlx::query(
        "UPDATE password_vault
         SET lock_hash = ?, lock_kind = ?, lock_hint = ?, updated_at = ?
         WHERE id = ? AND vault_id = ?",
    )
    .bind(hash)
    .bind(kind)
    .bind(hint)
    .bind(Utc::now().to_rfc3339())
    .bind(ROW_ID)
    .bind(vault_id)
    .execute(executor)
    .await
    .map_err(Error::db)?;
    row_written(written.rows_affected())
}

/// A statement bound to the key of the row wrote it, or the row is another
/// key's now: [`ERR_ROW_CHANGED`], and the caller's transaction rolls back.
fn row_written(rows: u64) -> Result<()> {
    if rows == 0 {
        return Err(Error::other(ERR_ROW_CHANGED));
    }
    Ok(())
}

/// A transaction that holds the write lock of the data file from its first
/// statement: one that reads and then writes would otherwise ask for the
/// lock at its first write and fail at once with «database is locked» when
/// another writer holds it (the data file of a product is in rollback
/// journal mode, `veydan_core::db`).
pub(crate) async fn begin_write(db: &Pool<Sqlite>) -> Result<Transaction<'static, Sqlite>> {
    db.begin_with("BEGIN IMMEDIATE").await.map_err(Error::db)
}

/// A new key row wrapped by `wrapped`, with the lock of `meta` or, without
/// one, marked as wrapped with `DEFAULT_SECRET`: 5.0 never writes a row that
/// says nothing about the lock.
async fn insert_row(
    executor: impl SqliteExecutor<'_>,
    vault_id: &str,
    salt: [u8; 16],
    wrapped: &str,
    meta: Option<&LockMeta>,
) -> std::result::Result<(), sqlx::Error> {
    let (hash, kind, hint) = match meta {
        Some(m) => (Some(m.hash.as_str()), m.kind.as_deref(), m.hint.as_deref()),
        None => (None, Some(KIND_NONE), None),
    };
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO password_vault (
            id, vault_id, crypto_version, kdf_algorithm, kdf_salt,
            kdf_memory, kdf_iterations, kdf_parallelism, wrapped_key, created_at, updated_at,
            lock_hash, lock_kind, lock_hint
         ) VALUES (?, ?, 1, 'argon2id', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(ROW_ID)
    .bind(vault_id)
    .bind(B64.encode(salt))
    .bind(i64::from(KDF_MEMORY_KIB))
    .bind(i64::from(KDF_ITERATIONS))
    .bind(i64::from(KDF_PARALLELISM))
    .bind(wrapped)
    .bind(&now)
    .bind(&now)
    .bind(hash)
    .bind(kind)
    .bind(hint)
    .execute(executor)
    .await?;
    Ok(())
}

pub(crate) async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> std::result::Result<T, CryptoError> + Send + 'static,
) -> std::result::Result<T, CryptoError> {
    match tokio::task::spawn_blocking(job).await {
        Ok(r) => r,
        Err(_) => Err(CryptoError::Kdf),
    }
}

/// Whether `secret` unwraps the key of the row. False without a row.
pub(crate) async fn opens_row(db: &Pool<Sqlite>, secret: &str) -> Result<bool> {
    let Some(row) = load_row(db).await? else {
        return Ok(false);
    };
    if row.crypto_version != 1 {
        return Ok(false);
    }
    let Ok(params) = kdf_from_row(&row) else {
        return Ok(false);
    };
    let secret = secret.to_string();
    let (wrapped, vault_id) = (row.wrapped_key, row.vault_id);
    let opened = blocking(move || {
        let kek = derive_kek(&secret, &params)?;
        unwrap_key(&wrapped, &kek, &vault_id)
    })
    .await;
    Ok(opened.is_ok())
}

/// The value of an `app_settings` key of the lock. The lock keeps one key
/// there, `vault_replaced_keys`, and reads those an older data file left.
pub(crate) async fn read_setting(
    executor: impl SqliteExecutor<'_>,
    key: &str,
) -> Result<Option<String>> {
    sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
        .bind(key)
        .fetch_optional(executor)
        .await
        .map_err(Error::db)
}

async fn write_setting(executor: impl SqliteExecutor<'_>, key: &str, value: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO app_settings (key, value) VALUES (?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(executor)
    .await
    .map_err(Error::db)?;
    Ok(())
}

pub(crate) async fn delete_setting(executor: impl SqliteExecutor<'_>, key: &str) -> Result<()> {
    sqlx::query("DELETE FROM app_settings WHERE key = ?")
        .bind(key)
        .execute(executor)
        .await
        .map_err(Error::db)?;
    Ok(())
}

/// The wrap of a vault key whose row a synced row replaced. Kept on this
/// device until what the key encrypted has moved to the key in use.
#[derive(Serialize, Deserialize)]
pub(crate) struct ReplacedKey {
    vault_id: String,
    kdf_salt: String,
    kdf_memory: i64,
    kdf_iterations: i64,
    kdf_parallelism: i64,
    wrapped_key: String,
    /// The recovery wrap goes along: nothing else holds it.
    #[serde(default)]
    recovery_salt: Option<String>,
    #[serde(default)]
    recovery_wrapped_key: Option<String>,
    /// The version of the recovery wrap; a wrap kept before the column
    /// existed is one by a code.
    #[serde(default = "version_code")]
    recovery_version: i64,
    /// The row named a lock: its wrap is not one by the built-in secret,
    /// which is then not tried.
    #[serde(default)]
    behind_lock: bool,
    /// The key opened and every value of the secret boxes under it moved
    /// to the key in use, in the transaction that set this; it stays kept
    /// only for an entry of a module that did not move. No box value comes
    /// under it again (a box is written under the key of the row alone),
    /// so a box value no key opens is not waiting for it (review round 9,
    /// F3).
    #[serde(default)]
    boxes_moved: bool,
    /// The `crypto_version` of the row the wrap was of. Written only when
    /// it is not 1, so the stored form of every wrap this build can open
    /// is as it was; a wrap of another version is a newer app's
    /// ([`Error::RowUnsupported`]), never one that «does not open».
    #[serde(default = "version_one", skip_serializing_if = "is_version_one")]
    crypto_version: i64,
}

fn version_code() -> i64 {
    i64::from(recovery::VERSION_CODE)
}

fn version_one() -> i64 {
    1
}

fn is_version_one(version: &i64) -> bool {
    *version == 1
}

impl ReplacedKey {
    fn of(row: &VaultRow) -> Self {
        Self {
            vault_id: row.vault_id.clone(),
            kdf_salt: row.kdf_salt.clone(),
            kdf_memory: row.kdf_memory,
            kdf_iterations: row.kdf_iterations,
            kdf_parallelism: row.kdf_parallelism,
            wrapped_key: row.wrapped_key.clone(),
            recovery_salt: row.recovery_salt.clone(),
            recovery_wrapped_key: row.recovery_wrapped_key.clone(),
            recovery_version: row.recovery_version,
            behind_lock: row.lock_hash.is_some(),
            boxes_moved: false,
            crypto_version: row.crypto_version,
        }
    }

    /// The parameters the wrap is opened with; `None` for a damaged wrap,
    /// which no secret opens; [`Error::RowUnsupported`] for a newer app's
    /// ([`Wrap`]) — one rule for the key row ([`row_supported`]) and for
    /// the wraps kept of earlier rows.
    fn params(&self) -> Result<Option<KdfParams>> {
        match wrap_kind(
            self.crypto_version,
            self.kdf_memory,
            self.kdf_iterations,
            self.kdf_parallelism,
            &self.kdf_salt,
        ) {
            Wrap::Ours(params) => Ok(Some(params)),
            Wrap::Damaged => Ok(None),
            Wrap::Newer => Err(Error::RowUnsupported),
        }
    }

    /// The key itself, if `secret` is what wrapped it.
    async fn open(&self, secret: &str) -> Option<SecretKey> {
        if self.crypto_version != 1 {
            return None;
        }
        let params = kdf_params(
            self.kdf_memory,
            self.kdf_iterations,
            self.kdf_parallelism,
            &self.kdf_salt,
        )
        .ok()?;
        let secret = secret.to_string();
        let wrapped = self.wrapped_key.clone();
        let vault_id = self.vault_id.clone();
        blocking(move || {
            let kek = derive_kek(&secret, &params)?;
            unwrap_key(&wrapped, &kek, &vault_id)
        })
        .await
        .ok()
    }

    /// [`Self::open`] with its three answers told apart: the key and the
    /// key-encryption key of `secret`; `None` when the wrap does not open
    /// with it, or with anything (a damaged wrap); an error when it could
    /// not be tried — a wrap a newer app wrote ([`Self::params`]:
    /// [`Error::RowUnsupported`]) or a derivation that failed now
    /// ([`ERR_KDF_FAILED`]). What is given up is judged by this, never by
    /// `open`: a key that could not be tried is not a key nothing opens.
    async fn try_open(&self, secret: &str) -> Result<Option<(SecretKey, SecretKey)>> {
        let Some(params) = self.params()? else {
            return Ok(None);
        };
        let secret = secret.to_string();
        let wrapped = self.wrapped_key.clone();
        let vault_id = self.vault_id.clone();
        blocking(move || {
            let kek = derive_kek(&secret, &params)?;
            Ok(unwrap_key(&wrapped, &kek, &vault_id)
                .ok()
                .map(|key| (kek, key)))
        })
        .await
        .map_err(|_| Error::other(ERR_KDF_FAILED))
    }

    /// The key itself, if `code` is the recovery key of the replaced row:
    /// the code or the words of the version the row's wrap was made with.
    async fn open_with_recovery(&self, code: &str) -> Option<SecretKey> {
        if self.crypto_version != 1 {
            return None;
        }
        let normalized = recovery::normalize(code)?;
        if i64::from(normalized.version) != self.recovery_version {
            return None;
        }
        let salt_b64 = self.recovery_salt.clone()?;
        let wrapped = self.recovery_wrapped_key.clone()?;
        let vault_id = self.vault_id.clone();
        blocking(move || {
            let salt = decode_salt(&salt_b64)?;
            let kek = derive_kek(&normalized.canonical, &KdfParams::production(salt))?;
            unwrap_key(&wrapped, &kek, &vault_id)
        })
        .await
        .ok()
    }
}

/// The list of replaced keys as stored. JSON of another shape than this
/// build's is a list a newer app wrote ([`Error::RowUnsupported`]); what
/// is not JSON at all is damaged ([`ERR_LIST_DAMAGED`],
/// [`salvage_replaced`]).
fn parse_replaced(json: &str) -> Result<Vec<ReplacedKey>> {
    match serde_json::from_str::<Vec<ReplacedKey>>(json) {
        Ok(kept) => Ok(kept),
        Err(_) if serde_json::from_str::<serde_json::Value>(json).is_ok() => {
            Err(Error::RowUnsupported)
        }
        Err(_) => Err(Error::other(ERR_LIST_DAMAGED)),
    }
}

/// The entries of a damaged list ([`ERR_LIST_DAMAGED`]) that still read,
/// one by one up to where the text stops being JSON. An entry that is
/// JSON of another shape is a newer app's ([`Error::RowUnsupported`]).
fn salvage_replaced(json: &str) -> Result<Vec<ReplacedKey>> {
    let mut found = Vec::new();
    let Some(start) = json.find('[') else {
        return Ok(found);
    };
    let mut rest = &json[start + 1..];
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        let mut values = serde_json::Deserializer::from_str(rest).into_iter::<serde_json::Value>();
        let Some(Ok(value)) = values.next() else {
            return Ok(found);
        };
        let read = values.byte_offset();
        found.push(serde_json::from_value(value).map_err(|_| Error::RowUnsupported)?);
        rest = &rest[read..];
    }
}

/// No wrap of the list is a newer app's ([`Error::RowUnsupported`],
/// [`ReplacedKey::params`]).
fn supported_wraps(kept: &[ReplacedKey]) -> Result<()> {
    kept.iter().try_for_each(|k| k.params().map(|_| ()))
}

async fn load_replaced(executor: impl SqliteExecutor<'_>) -> Result<Vec<ReplacedKey>> {
    match read_setting(executor, REPLACED_KEYS).await? {
        Some(json) => parse_replaced(&json),
        None => Ok(Vec::new()),
    }
}

/// Change the replaced keys as they stand now: `change` gets the key row
/// and the list read inside one write transaction (`BEGIN IMMEDIATE`, so no
/// other writer changes either in between) and says whether it changed the
/// list. A list read before and saved whole would drop a key another writer
/// kept meanwhile — and with it what that key encrypted. Returns the list
/// as it stands after.
async fn update_replaced(
    db: &Pool<Sqlite>,
    change: impl FnOnce(Option<&VaultRow>, &mut Vec<ReplacedKey>) -> bool,
) -> Result<Vec<ReplacedKey>> {
    let mut tx = begin_write(db).await?;
    let row = load_row(&mut *tx).await?;
    let mut keys = load_replaced(&mut *tx).await?;
    if !change(row.as_ref(), &mut keys) {
        // Rolled back: nothing changed, the generation stays.
        return Ok(keys);
    }
    bump_replaced_gen(&mut *tx).await?;
    if keys.is_empty() {
        delete_setting(&mut *tx, REPLACED_KEYS).await?;
    } else {
        let json = serde_json::to_string(&keys).map_err(Error::other)?;
        write_setting(&mut *tx, REPLACED_KEYS, &json).await?;
    }
    tx.commit().await.map_err(Error::db)?;
    Ok(keys)
}

/// [`REPLACED_GEN`] one up; written with every change of the replaced keys.
pub(crate) async fn bump_replaced_gen(executor: impl SqliteExecutor<'_>) -> Result<()> {
    sqlx::query(
        "INSERT INTO lock_state (key, value) VALUES (?, 1)
         ON CONFLICT(key) DO UPDATE SET value = value + 1",
    )
    .bind(REPLACED_GEN)
    .execute(executor)
    .await
    .map_err(Error::db)?;
    Ok(())
}

/// The kept wrap of the row's own key, if sync kept one before a row it
/// has not written yet, made the row's wrap again: called last in every
/// transaction that rewraps the row or stores its second wrap. A wrap kept
/// as it was would open the key with a PIN or a Recovery Key the user has
/// already changed (review round 8, item 3).
pub(crate) async fn own_wrap_follows(conn: &mut SqliteConnection) -> Result<()> {
    let Some(row) = load_row(&mut *conn).await? else {
        return Ok(());
    };
    let mut keys = load_replaced(&mut *conn).await?;
    let Some(own) = keys.iter_mut().find(|k| k.vault_id == row.vault_id) else {
        return Ok(());
    };
    let now = ReplacedKey::of(&row);
    let as_json = |k: &ReplacedKey| serde_json::to_string(k).map_err(Error::other);
    if as_json(own)? == as_json(&now)? {
        return Ok(());
    }
    *own = now;
    let json = serde_json::to_string(&keys).map_err(Error::other)?;
    write_setting(&mut *conn, REPLACED_KEYS, &json).await?;
    bump_replaced_gen(&mut *conn).await
}

/// [`own_wrap_follows`] in a write transaction of its own: after sync
/// wrote the key row (review round 11, 1.1).
pub(crate) async fn own_wrap_follows_row(db: &Pool<Sqlite>) -> Result<()> {
    let mut tx = begin_write(db).await?;
    own_wrap_follows(&mut tx).await?;
    tx.commit().await.map_err(Error::db)
}

async fn replaced_gen(executor: impl SqliteExecutor<'_>) -> Result<u64> {
    let value: Option<i64> =
        match sqlx::query_scalar("SELECT value FROM lock_state WHERE key = ?")
            .bind(REPLACED_GEN)
            .fetch_optional(executor)
            .await
        {
            Ok(value) => value,
            // A data file the app has not moved to step 4 of the schema yet
            // (the share extension never migrates one): nothing was counted.
            Err(sqlx::Error::Database(e)) if e.message().contains("no such table") => None,
            Err(e) => return Err(Error::db(e)),
        };
    Ok(value.and_then(|v| u64::try_from(v).ok()).unwrap_or(0))
}

/// Whether this device holds anything encrypted with the key of `vault_id`:
/// something a module keeps under that key, or, with `boxes`, any value of
/// a secret box (those do not name their key). A key whose box values all
/// moved ([`ReplacedKey::boxes_moved`]) is asked without `boxes` (review
/// round 11, 2.2).
async fn key_in_use(db: &Pool<Sqlite>, users: &[KeyUser], vault_id: &str, boxes: bool) -> Result<bool> {
    let mut conn = db.acquire().await.map_err(Error::db)?;
    for user in users {
        if (user.holds)(&mut conn, vault_id).await? {
            return Ok(true);
        }
    }
    if !boxes {
        return Ok(false);
    }
    let used: Option<i64> = sqlx::query_scalar("SELECT 1 FROM lock_secrets LIMIT 1")
        .fetch_optional(&mut *conn)
        .await
        .map_err(Error::db)?;
    Ok(used.is_some())
}

/// The second wrap of the local row as stored, `(recovery_salt,
/// recovery_wrapped_key)`; `None` without a row. What sync compares an
/// incoming row with to tell whether its wrap changed (platform-spec 8.1).
pub async fn recovery_wrap(
    db: &Pool<Sqlite>,
) -> Result<Option<(Option<String>, Option<String>)>> {
    Ok(load_row(db)
        .await?
        .map(|row| (row.recovery_salt, row.recovery_wrapped_key)))
}

/// Whether the key row is the row of the key `vault_id`. Asked inside a
/// write transaction of a module (`BEGIN IMMEDIATE`), it binds what the
/// module writes under that key next to the row: no other writer changes
/// the row before the commit. False — the key in memory is behind the row
/// ([`crate::Lock::refresh_after_sync`], then write again).
pub async fn key_row_is(executor: impl SqliteExecutor<'_>, vault_id: &str) -> Result<bool> {
    Ok(load_row(executor).await?.is_some_and(|row| row.vault_id == vault_id))
}

/// Vault id of the local row, if there is one.
pub async fn key_id(db: &Pool<Sqlite>) -> Result<Option<String>> {
    Ok(load_row(db).await?.map(|row| row.vault_id))
}

/// [`key_id`] inside a transaction: what the `clear` of a reset asks to
/// tell the entries the reset carried to its new key — theirs to keep —
/// from those under the keys that went ([`crate::Lock::reset`]).
pub async fn key_id_in(executor: impl SqliteExecutor<'_>) -> Result<Option<String>> {
    Ok(load_row(executor).await?.map(|row| row.vault_id))
}

/// The key row and the replaced keys as a reset saw them when it judged
/// what the boxes hold ([`Lock::judge_reset`]).
pub(crate) struct Judged {
    row: Option<RowPrint>,
    kept: Option<String>,
}

/// What a reset stands on: the row and the list it judged by, and the
/// replaced keys at hand whose values it carries to its new key instead
/// of removing them ([`Lock::judge_reset`]; none but in a mismatch).
pub(crate) struct ResetPlan {
    pub(crate) judged: Judged,
    pub(crate) carried: Vec<(String, SecretKey)>,
}

/// Whether the key row and the replaced keys are still those of `judged`,
/// asked in the write transaction of the reset — the row by its key, its
/// wrap, its lock and its second wrap ([`RowPrint`]) — and whether a
/// module still keeps no entry under a replaced key, asked there again:
/// one written since the judgement (a batch of sync that brought an entry
/// under the key its row replaced) would be cleared unread
/// ([`Error::SecretsUnread`]). The keys of `carried` are not asked: their
/// entries move to the new key.
pub(crate) async fn still_as_judged(
    tx: &mut Transaction<'_, Sqlite>,
    judged: &Judged,
    users: &[KeyUser],
    carried: &[(String, SecretKey)],
) -> Result<()> {
    let row = load_row(&mut **tx).await?;
    let kept = read_setting(&mut **tx, REPLACED_KEYS).await?;
    if row.as_ref().map(RowPrint::of) != judged.row || kept != judged.kept {
        return Err(Error::other(ERR_KEYS_CHANGED));
    }
    let row = row.map(|row| row.vault_id);
    let kept: Vec<ReplacedKey> = match &kept {
        Some(json) => parse_replaced(json)?,
        None => Vec::new(),
    };
    let waits = |k: &&ReplacedKey| {
        Some(&k.vault_id) != row.as_ref() && !carried.iter().any(|(id, _)| *id == k.vault_id)
    };
    for old in kept.iter().filter(waits) {
        for user in users {
            if (user.holds)(tx, &old.vault_id).await? {
                return Err(Error::SecretsUnread);
            }
        }
    }
    Ok(())
}

/// The value of a box as one of the keys of `carried` reads it, for a
/// reset to write it again under its new key; `None` when none of them
/// does.
pub(crate) fn carry_value(
    carried: &[(String, SecretKey)],
    name: &str,
    key: &str,
    value: &str,
) -> Option<Zeroizing<String>> {
    let aad = secrets::aad(name, key);
    carried
        .iter()
        .find_map(|(_, old)| decrypt_field(old, &aad, secrets::FIELD, value).ok())
        .map(Zeroizing::new)
}

/// What is at hand for the replaced keys, beside the keys this session
/// holds in memory and the built-in secret.
#[derive(Clone, Copy)]
pub(crate) enum Offer<'a> {
    /// The secret that opened the vault; the built-in one offers nothing.
    Unlock(&'a str),
    /// A secret the user names for the replaced keys: the PIN or password
    /// this device had, or the recovery key that went with it.
    Named(&'a str),
    /// The recovery key that has just opened the key row ([`Lock::recover`],
    /// [`Lock::recover_keep`]): tried on the recovery wraps alone.
    Recovery(&'a str),
}

impl<'a> Offer<'a> {
    /// What is tried on the wrap of a kept key under its PIN or password.
    fn secret(self) -> Option<&'a str> {
        match self {
            Self::Unlock(secret) | Self::Named(secret) if secret != DEFAULT_SECRET => Some(secret),
            _ => None,
        }
    }

    /// What is tried on the recovery wrap of a kept key.
    fn recovery(self) -> Option<&'a str> {
        match self {
            Self::Named(secret) | Self::Recovery(secret) => Some(secret),
            Self::Unlock(_) => None,
        }
    }

    /// The user named it for the replaced keys: it is judged right or wrong.
    fn named(self) -> Option<&'a str> {
        match self {
            Self::Named(secret) => Some(secret),
            _ => None,
        }
    }
}

/// What became of the replaced keys this device kept.
#[derive(Debug, Default, PartialEq, Eq)]
struct ReplacedKeys {
    /// Keys that opened and moved, and keys the named secret opened: what
    /// they encrypted is under the key in use now, but for an entry a
    /// module could not read (the key then stays kept, and is counted in
    /// `closed` as well). A key opened otherwise (held in memory, the
    /// built-in secret) that left an entry is not counted: it proves
    /// nothing of the secret.
    opened: usize,
    /// Keys that did not open and hold nothing on this device any more:
    /// given up. Not opened — a secret named for them was not theirs.
    given_up: usize,
    /// Keys nothing at hand opens. They stay kept.
    closed: usize,
    /// Of `closed`: keys without a PIN (the built-in secret opens them)
    /// that stay for an entry a module could not read. No secret is right
    /// or wrong for them; only [`Lock::open_replaced_keys`] counts them.
    no_pin: usize,
    /// Keys whose wrap the secret at hand opened itself: only these say
    /// the secret is right (a key held in memory or opened by the built-in
    /// secret says nothing of it).
    by_secret: usize,
    /// The pass ran to its end under the key of the row: what was at hand
    /// was tried on every kept key. False when it was not (the vault is
    /// not open, the key row kept changing, a lock that adopts nothing):
    /// then nothing is said of the secret, right or wrong.
    tried: bool,
}

/// Re-encrypt what the modules keep and the secret boxes of this device from
/// one vault key to another. False when something of a module could not be
/// read and stays under the old key; `None` when the key row is not the one
/// of `new_id` (a synced row took its place): nothing moved, since values
/// under a key nothing will open any more are lost.
async fn reencrypt(
    db: &Pool<Sqlite>,
    users: &[KeyUser],
    old_key: &SecretKey,
    old_id: &str,
    new_key: &SecretKey,
    new_id: &str,
    boxes: bool,
) -> Result<Option<bool>> {
    let mut tx = begin_write(db).await?;
    if load_row(&mut *tx).await?.map(|row| row.vault_id).as_deref() != Some(new_id) {
        return Ok(None);
    }
    let mut complete = true;

    let rekey = Rekey {
        from: old_key,
        from_id: old_id,
        to: new_key,
        to_id: new_id,
    };
    for user in users {
        if !(user.rekey)(&mut tx, rekey).await? {
            complete = false;
        }
    }

    // A key whose box values all moved has none left: no scan (review
    // round 11, 2.2).
    let stored: Vec<(String, String, String)> = if boxes {
        sqlx::query_as("SELECT box, key, value FROM lock_secrets")
            .fetch_all(&mut *tx)
            .await
            .map_err(Error::db)?
    } else {
        Vec::new()
    };
    for (name, key, value) in stored {
        let aad = secrets::aad(&name, &key);
        // Not under the old key: another replaced key, or the open one already.
        let Ok(plain) = decrypt_field(old_key, &aad, secrets::FIELD, &value) else {
            continue;
        };
        let plain = Zeroizing::new(plain);
        let moved = encrypt_field(new_key, &aad, secrets::FIELD, &plain)?;
        sqlx::query("UPDATE lock_secrets SET value = ? WHERE box = ? AND key = ?")
            .bind(moved)
            .bind(&name)
            .bind(&key)
            .execute(&mut *tx)
            .await
            .map_err(Error::db)?;
    }
    // The boxes hold nothing under the old key from here: its entry says
    // so, and the generation moves, so a read that failed under the key
    // in use while a value moved reads again instead of calling the value
    // undecryptable (review round 9, F3).
    let mut kept = load_replaced(&mut *tx).await?;
    if let Some(old) = kept.iter_mut().find(|k| k.vault_id == old_id && !k.boxes_moved) {
        old.boxes_moved = true;
        let json = serde_json::to_string(&kept).map_err(Error::other)?;
        write_setting(&mut *tx, REPLACED_KEYS, &json).await?;
        bump_replaced_gen(&mut *tx).await?;
    }

    tx.commit().await.map_err(Error::db)?;
    Ok(Some(complete))
}

/// New vault wrap, computed without holding a database lock.
/// Argon2 takes seconds; a transaction open that long makes the next write fail with "database is locked".
pub(crate) struct RewrapPrepared {
    pub(crate) memory: MemoryUpdate,
    write: Option<RewrapWrite>,
}

struct RewrapWrite {
    /// The key the wrap is of: written only into the row of this key.
    vault_id: String,
    salt_b64: String,
    wrapped: String,
}

/// Read the key row and derive the new wrap. No transaction. Without a row
/// the result is the pending key of `new_password`.
pub(crate) async fn prepare_rewrap(
    db: &Pool<Sqlite>,
    current: &str,
    new_password: &str,
) -> Result<RewrapPrepared> {
    let new_password = new_password.to_string();
    let Some(row) = load_row(db).await? else {
        let salt = random_salt();
        let params = KdfParams::production(salt);
        let kek = blocking(move || derive_kek(&new_password, &params))
            .await
            .map_err(|_| Error::VaultMismatch)?;
        return Ok(RewrapPrepared {
            memory: MemoryUpdate::Pending { kek, salt },
            write: None,
        });
    };
    if row.crypto_version != 1 {
        return Err(Error::VaultMismatch);
    }
    let current = current.to_string();
    let params = kdf_from_row(&row).map_err(|_| Error::VaultMismatch)?;
    let wrapped = row.wrapped_key.clone();
    let vault_id = row.vault_id.clone();
    let (key, vault_id) = blocking(move || {
        let kek = derive_kek(&current, &params)?;
        let key = unwrap_key(&wrapped, &kek, &vault_id)?;
        Ok((key, vault_id))
    })
    .await
    .map_err(|_| Error::VaultMismatch)?;
    prepare_rewrap_key(key, vault_id, new_password).await
}

/// Wrap an already open vault key. No database access.
pub(crate) async fn prepare_rewrap_key(
    key: SecretKey,
    vault_id: String,
    new_password: String,
) -> Result<RewrapPrepared> {
    let salt = random_salt();
    let new_params = KdfParams::production(salt);
    let key_for_wrap = key.clone_key();
    let vault_for_wrap = vault_id.clone();
    let id_job = vault_id.clone();
    let (kek, wrapped) = blocking(move || {
        let kek = derive_kek(&new_password, &new_params)?;
        let wrapped = wrap_key(&key_for_wrap, &kek, &id_job)?;
        Ok((kek, wrapped))
    })
    .await
    .map_err(|_| Error::VaultMismatch)?;
    Ok(RewrapPrepared {
        memory: MemoryUpdate::Open { kek, key, vault_id },
        write: Some(RewrapWrite {
            vault_id: vault_for_wrap,
            salt_b64: B64.encode(salt),
            wrapped,
        }),
    })
}

impl RewrapPrepared {
    /// The key whose row the wrap goes into; `None` without a row.
    pub(crate) fn vault_id(&self) -> Option<&str> {
        self.write.as_ref().map(|w| w.vault_id.as_str())
    }
}

/// Store a prepared wrap. The statement is the whole critical section: it
/// writes into the row of the key the wrap is of, or nothing
/// ([`ERR_ROW_CHANGED`]: a synced row with another key came meanwhile, and
/// the wrap of this key over it would make that row open nothing).
pub(crate) async fn apply_rewrap(
    tx: &mut Transaction<'_, Sqlite>,
    prepared: &RewrapPrepared,
) -> Result<()> {
    let Some(write) = &prepared.write else {
        return Ok(());
    };
    let written = sqlx::query(
        "UPDATE password_vault
         SET kdf_salt = ?, kdf_memory = ?, kdf_iterations = ?, kdf_parallelism = ?,
             wrapped_key = ?, updated_at = ?
         WHERE id = ? AND vault_id = ?",
    )
    .bind(&write.salt_b64)
    .bind(i64::from(KDF_MEMORY_KIB))
    .bind(i64::from(KDF_ITERATIONS))
    .bind(i64::from(KDF_PARALLELISM))
    .bind(&write.wrapped)
    .bind(Utc::now().to_rfc3339())
    .bind(ROW_ID)
    .bind(&write.vault_id)
    .execute(&mut **tx)
    .await
    .map_err(Error::db)?;
    row_written(written.rows_affected())
}

/// Recovery wrap ready to store: the second wrap of the key under the
/// Recovery Key (version 2). The words are shown once and never written.
pub(crate) struct RecoveryPrepared {
    /// The 12 words, one space between.
    pub(crate) code: Zeroizing<String>,
    /// The key the wrap is of: stored only into the row of this key.
    vault_id: String,
    salt_b64: String,
    wrapped: String,
}

impl RecoveryPrepared {
    /// The wrap alone, as the row stores it — the key it is of, the salt,
    /// the wrapped key — without the words it was made under.
    pub(crate) fn parts(&self) -> (&str, &str, &str) {
        (&self.vault_id, &self.salt_b64, &self.wrapped)
    }

    /// A wrap from its parts ([`Self::parts`]): what [`store_recovery`]
    /// writes. It knows no words.
    pub(crate) fn of_parts(vault_id: String, salt_b64: String, wrapped: String) -> Self {
        Self {
            code: Zeroizing::new(String::new()),
            vault_id,
            salt_b64,
            wrapped,
        }
    }
}

/// Derive a recovery wrap under a fresh Recovery Key. No database access.
pub(crate) async fn prepare_recovery(key: &SecretKey, vault_id: &str) -> Result<RecoveryPrepared> {
    let (entropy, words) = recovery::generate_words();
    let prepared = prepare_recovery_with(key, vault_id, &entropy).await?;
    Ok(RecoveryPrepared {
        code: words,
        ..prepared
    })
}

/// Derive the recovery wrap of version 2 under the Recovery Key `entropy`
/// the caller holds (the reissue flow of the module `cloud`). No database
/// access; `code` of the result is the words of that key.
pub(crate) async fn prepare_recovery_with(
    key: &SecretKey,
    vault_id: &str,
    entropy: &[u8; recovery::RK_LEN],
) -> Result<RecoveryPrepared> {
    let key = key.clone_key();
    let vault_id = vault_id.to_string();
    let id_job = vault_id.clone();
    let canonical = recovery::lock_wrap_input(entropy);
    let words = recovery::words_of(entropy);
    let (salt, wrapped) = blocking(move || {
        let salt = random_salt();
        let kek = derive_kek(&canonical, &KdfParams::production(salt))?;
        let wrapped = wrap_key(&key, &kek, &id_job)?;
        Ok((salt, wrapped))
    })
    .await
    .map_err(|_| Error::DecryptFailed)?;
    Ok(RecoveryPrepared {
        code: words,
        vault_id,
        salt_b64: B64.encode(salt),
        wrapped,
    })
}

/// Store a prepared wrap of version 2 as the second wrap of the row of its
/// key; a row of another key is left alone ([`ERR_ROW_CHANGED`]).
pub(crate) async fn store_recovery(
    executor: impl SqliteExecutor<'_>,
    prepared: &RecoveryPrepared,
) -> Result<()> {
    let written = sqlx::query(
        "UPDATE password_vault
         SET recovery_salt = ?, recovery_wrapped_key = ?, recovery_version = ?, updated_at = ?
         WHERE id = ? AND vault_id = ?",
    )
    .bind(&prepared.salt_b64)
    .bind(&prepared.wrapped)
    .bind(i64::from(recovery::VERSION_WORDS))
    .bind(Utc::now().to_rfc3339())
    .bind(ROW_ID)
    .bind(&prepared.vault_id)
    .execute(executor)
    .await
    .map_err(Error::db)?;
    row_written(written.rows_affected())
}

/// [`store_recovery`] only into a row that has no second wrap: false, and
/// nothing written, when it has one — a wrap in place is replaced only by
/// who holds the secret of the lock (the reissue, a recovery).
pub(crate) async fn store_recovery_where_none(
    conn: &mut SqliteConnection,
    prepared: &RecoveryPrepared,
) -> Result<bool> {
    let wrapped: Option<bool> = sqlx::query_scalar(
        "SELECT recovery_wrapped_key IS NOT NULL FROM password_vault WHERE id = ?",
    )
    .bind(ROW_ID)
    .fetch_optional(&mut *conn)
    .await
    .map_err(Error::db)?;
    if wrapped == Some(true) {
        return Ok(false);
    }
    store_recovery(&mut *conn, prepared).await?;
    Ok(true)
}

/// Wrap `key` under a fresh Recovery Key and store it as the second wrap.
/// Returns the 12 words; they are never stored.
pub(crate) async fn install_recovery(
    db: &Pool<Sqlite>,
    key: &SecretKey,
    vault_id: &str,
) -> Result<Zeroizing<String>> {
    let prepared = prepare_recovery(key, vault_id).await?;
    let mut tx = begin_write(db).await?;
    store_recovery(&mut *tx, &prepared).await?;
    own_wrap_follows(&mut tx).await?;
    tx.commit().await.map_err(Error::db)?;
    Ok(prepared.code)
}

pub(crate) async fn has_recovery(db: &Pool<Sqlite>) -> Result<bool> {
    Ok(recovery_version(db).await?.is_some())
}

/// The version of the second wrap of the row, `None` without one.
pub(crate) async fn recovery_version(db: &Pool<Sqlite>) -> Result<Option<u8>> {
    Ok(load_row(db).await?.and_then(|row| {
        row.recovery_wrapped_key.as_ref()?;
        u8::try_from(row.recovery_version).ok()
    }))
}

/// `recovery_holder` of a row whose recovery is the lock's own, or of
/// which nobody says: every row made before the column was.
pub(crate) const HOLDER_LOCK: i64 = 0;
/// `recovery_holder` of a row whose recovery is held by the Recovery Key
/// of the account (the module `cloud`): the lock issues no words of its
/// own for it (platform-spec 8.1).
pub(crate) const HOLDER_CLOUD: i64 = 1;

/// Whether the recovery of the key row is held by the Recovery Key of the
/// account (`recovery_holder`, platform-spec 8.1). False without a row,
/// and in a data file the app has not moved to step 5 of the schema yet
/// (the share extension never migrates one): nobody said so there.
pub(crate) async fn recovery_held(executor: impl SqliteExecutor<'_>) -> Result<bool> {
    let holder: Option<i64> =
        match sqlx::query_scalar("SELECT recovery_holder FROM password_vault WHERE id = ?")
            .bind(ROW_ID)
            .fetch_optional(executor)
            .await
        {
            Ok(holder) => holder,
            Err(sqlx::Error::Database(e)) if e.message().contains("no such column") => None,
            Err(e) => return Err(Error::db(e)),
        };
    Ok(holder == Some(HOLDER_CLOUD))
}

/// Write who holds the recovery of the key row; the wraps and the lock
/// stay as they are. False, and nothing written, when the row says so
/// already or there is none. Nothing else of the row changes, `updated_at`
/// included: sync tells a row that differs by this column alone from one
/// the person edited (`veydan_sync_host`, `Hooks::quiet`), and never
/// carries the first over a newer row of another device.
pub(crate) async fn set_holder(executor: impl SqliteExecutor<'_>, holder: i64) -> Result<bool> {
    let written = sqlx::query(
        "UPDATE password_vault SET recovery_holder = ?
         WHERE id = ? AND recovery_holder != ?",
    )
    .bind(holder)
    .bind(ROW_ID)
    .bind(holder)
    .execute(executor)
    .await
    .map_err(Error::db)?;
    Ok(written.rows_affected() > 0)
}

/// Whether the second wrap of the row opens under the Recovery Key
/// `entropy`: `None` without a row or a second wrap, false for a wrap of
/// version 1 (a code) and for one under other words. Nothing is counted:
/// the caller holds a key, it does not guess one.
pub(crate) async fn recovery_is_under(
    db: &Pool<Sqlite>,
    entropy: &[u8; recovery::RK_LEN],
) -> Result<Option<bool>> {
    let Some(row) = load_row(db).await? else {
        return Ok(None);
    };
    let (Some(salt_b64), Some(wrapped)) = (row.recovery_salt, row.recovery_wrapped_key) else {
        return Ok(None);
    };
    if row.recovery_version != i64::from(recovery::VERSION_WORDS) {
        return Ok(Some(false));
    }
    let Ok(salt) = decode_salt(&salt_b64) else {
        return Ok(Some(false));
    };
    let canonical = recovery::lock_wrap_input(entropy);
    let vault_id = row.vault_id;
    blocking(move || {
        let kek = derive_kek(&canonical, &KdfParams::production(salt))?;
        Ok(unwrap_key(&wrapped, &kek, &vault_id).is_ok())
    })
    .await
    .map(Some)
    .map_err(|_| Error::other(ERR_KDF_FAILED))
}

/// The second wrap of a row no lock is set on (`Default`), dropped unless
/// it opens under the Recovery Key `entropy`: a wrap left from when a lock
/// was set — the row keeps it when the lock is turned off. One
/// transaction, and only the wrap that was looked at (its salt): false,
/// and nothing written, with a lock set, without a row or a second wrap,
/// for a wrap under `entropy`, and when the row changed meanwhile. The
/// first wrap, the lock fields and who holds the recovery stay.
pub(crate) async fn drop_recovery_not_under(
    db: &Pool<Sqlite>,
    entropy: &[u8; recovery::RK_LEN],
) -> Result<bool> {
    let Some(row) = load_row(db).await? else {
        return Ok(false);
    };
    let Some(salt) = row.recovery_salt.filter(|_| row.recovery_wrapped_key.is_some()) else {
        return Ok(false);
    };
    if recovery_is_under(db, entropy).await? != Some(false) {
        return Ok(false);
    }
    let mut tx = begin_write(db).await?;
    if synced_lock(&mut *tx).await? != SyncedLock::Default {
        return Ok(false);
    }
    let written = sqlx::query(
        "UPDATE password_vault
         SET recovery_salt = NULL, recovery_wrapped_key = NULL, updated_at = ?
         WHERE id = ? AND recovery_salt = ?",
    )
    .bind(Utc::now().to_rfc3339())
    .bind(ROW_ID)
    .bind(&salt)
    .execute(&mut *tx)
    .await
    .map_err(Error::db)?;
    if written.rows_affected() == 0 {
        return Ok(false);
    }
    own_wrap_follows(&mut tx).await?;
    tx.commit().await.map_err(Error::db)?;
    Ok(true)
}

/// Unwrap the vault key with a recovery code or the 12 words. The version
/// is the row's: words to a row of version 1 and a code to one of version 2
/// fail like a wrong code, before any KDF (platform-spec 8.1).
pub(crate) async fn open_with_recovery(
    db: &Pool<Sqlite>,
    code: &str,
) -> Result<(SecretKey, String)> {
    let row = load_row(db).await?.ok_or(Error::RecoveryInvalid)?;
    let (Some(salt_b64), Some(wrapped)) = (row.recovery_salt, row.recovery_wrapped_key) else {
        return Err(Error::not_found("recovery key"));
    };
    let normalized = recovery::normalize(code).ok_or(Error::RecoveryInvalid)?;
    if i64::from(normalized.version) != row.recovery_version {
        return Err(Error::RecoveryInvalid);
    }
    let vault_id = row.vault_id;
    let id_job = vault_id.clone();
    let key = blocking(move || {
        let salt = decode_salt(&salt_b64)?;
        let kek = derive_kek(&normalized.canonical, &KdfParams::production(salt))?;
        unwrap_key(&wrapped, &kek, &id_job)
    })
    .await
    .map_err(|_| Error::RecoveryInvalid)?;
    Ok((key, vault_id))
}

/// A new key, wrapped by `secret`: what a reset puts in place of the row.
pub(crate) struct FreshKey {
    pub(crate) kek: SecretKey,
    pub(crate) salt: [u8; 16],
    pub(crate) key: SecretKey,
    pub(crate) vault_id: String,
    pub(crate) wrapped: String,
}

pub(crate) async fn fresh_key(secret: &str) -> Result<FreshKey> {
    fresh_key_of(secret, SecretKey::random(), Uuid::new_v4().to_string()).await
}

/// A given key under its vault id, wrapped by `secret` with a fresh salt:
/// what a restore puts in place of the row when the escrow's key is the one
/// the vault's rows are encrypted with (cloud-recovery.md §7).
pub(crate) async fn fresh_key_of(
    secret: &str,
    key: SecretKey,
    vault_id: String,
) -> Result<FreshKey> {
    let secret = secret.to_string();
    blocking(move || {
        let salt = random_salt();
        let kek = derive_kek(&secret, &KdfParams::production(salt))?;
        let wrapped = wrap_key(&key, &kek, &vault_id)?;
        Ok(FreshKey {
            kek,
            salt,
            key,
            vault_id,
            wrapped,
        })
    })
    .await
    .map_err(|_| Error::DecryptFailed)
}

/// Replace the key row by one of a fresh key, in the caller's transaction.
/// Who holds the recovery goes over to the new row (`recovery_holder`):
/// it is said of the account, not of the key, and a reset must not open
/// the way to words of the lock's own beside the account's.
pub(crate) async fn replace_row(
    tx: &mut Transaction<'_, Sqlite>,
    fresh: &FreshKey,
    meta: Option<&LockMeta>,
) -> Result<()> {
    let held = recovery_held(&mut **tx).await?;
    sqlx::query("DELETE FROM password_vault")
        .execute(&mut **tx)
        .await
        .map_err(Error::db)?;
    insert_row(&mut **tx, &fresh.vault_id, fresh.salt, &fresh.wrapped, meta)
        .await
        .map_err(Error::db)?;
    if held {
        set_holder(&mut **tx, HOLDER_CLOUD).await?;
    }
    Ok(())
}

pub fn encrypt_field(key: &SecretKey, id: &str, field: &str, plaintext: &str) -> Result<String> {
    encrypt(key, &field_aad(id, field), plaintext.as_bytes()).map_err(|_| Error::DecryptFailed)
}

pub fn decrypt_field(key: &SecretKey, id: &str, field: &str, stored: &str) -> Result<String> {
    let bytes = decrypt(key, &field_aad(id, field), stored).map_err(|_| Error::DecryptFailed)?;
    String::from_utf8(bytes).map_err(|_| Error::DecryptFailed)
}

/// The key in memory, as the operations of the lock open, close and move it.
impl Lock {
    /// Before a synced row replaces the local one (`incoming` is its vault id) or
    /// removes it (`None`): keep the wrap of the key of the row. Without it
    /// what this device encrypted under that key could never be read again.
    ///
    /// The wrap is kept whatever the key holds now: the row is written
    /// after this, not in the same transaction, and a value written under
    /// the key in between would be lost with a wrap judged unused here. The
    /// adoption gives up a kept key that holds nothing
    /// (`adopt_replaced_keys`). The row and the list are read and written
    /// in one write transaction.
    pub async fn keep_replaced_key(&self, incoming: Option<&str>) -> Result<()> {
        update_replaced(&self.db, |row, kept| {
            let Some(row) = row else { return false };
            if incoming == Some(row.vault_id.as_str()) {
                return false;
            }
            kept.retain(|k| k.vault_id != row.vault_id);
            kept.push(ReplacedKey::of(row));
            true
        })
        .await?;
        Ok(())
    }

    /// Whether a joining device may give its key row up for the vault's row with
    /// the key `incoming`. It may not while its own key holds data and is wrapped
    /// by a lock: the vault's lock takes over, and nothing could open that key later.
    pub async fn check_replaceable(&self, incoming: &str) -> Result<()> {
        let db = &self.db;
        let Some(row) = load_row(db).await? else {
            return Ok(());
        };
        if row.vault_id == incoming || !key_in_use(db, &self.key_users, &row.vault_id, true).await? {
            return Ok(());
        }
        match ReplacedKey::of(&row).open(DEFAULT_SECRET).await {
            Some(_) => Ok(()),
            None => Err(Error::other(ERR_JOIN_OWN_LOCK)),
        }
    }

    /// The account whose lock this is left the device, and another one
    /// signs (platform-spec 9.9): the lock goes, without its secret. The
    /// key row gives way to a fresh key wrapped by the built-in secret — no
    /// lock — and what the boxes and the modules keep under a key at hand
    /// moves to it: the key of the row open in memory (it stands for the
    /// secret), the replaced keys this session holds or the built-in secret
    /// opens. So the key of the account of now in the messenger's box stays
    /// readable, and no key or wrap of the account before is left to reach
    /// the vault of the next one. What none of them reads goes, with the
    /// kept wraps of the replaced keys, the second wrap of the row, the
    /// word of who holds its recovery, the session, the count of wrong
    /// secrets and the lock of an earlier build. Without a key row only the
    /// memory goes. Returns whether a key row was replaced.
    ///
    /// Refused with [`Error::VaultLocked`] while the key of the row is not
    /// open in memory (the lock closed, a mismatch), nothing touched: what
    /// is under it would go unread. The switch waits for the unlock.
    pub async fn release(&self) -> Result<bool> {
        if self.not_taken_over.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(Error::other(crate::ERR_NOT_TAKEN_OVER));
        }
        let Some(row) = load_row(&self.db).await? else {
            self.right(Scope::Lock).await;
            self.right(Scope::Replaced).await;
            self.session.clear();
            self.vault.lock();
            self.drop_legacy().await;
            self.open_default().await?;
            self.emit(Event::Changed);
            return Ok(false);
        };
        let Some((key, vault_id)) = self.vault.open_key().filter(|(_, id)| *id == row.vault_id) else {
            return Err(Error::VaultLocked);
        };
        let mut carried: Vec<(String, SecretKey)> = vec![(vault_id.clone(), key)];
        for old in load_replaced(&self.db).await? {
            if carried.iter().any(|(id, _)| *id == old.vault_id) {
                continue;
            }
            let opened = match self.vault.replaced_key(&old.vault_id) {
                Some(held) => Some(held),
                None if !old.behind_lock => old.open(DEFAULT_SECRET).await,
                None => None,
            };
            if let Some(opened) = opened {
                carried.push((old.vault_id.clone(), opened));
            }
        }
        let fresh = fresh_key(DEFAULT_SECRET).await?;
        let mut tx = begin_write(&self.db).await?;
        if load_row(&mut *tx).await?.map(|row| row.vault_id).as_deref() != Some(vault_id.as_str()) {
            return Err(Error::other(ERR_KEYS_CHANGED));
        }
        let stored: Vec<(String, String, String)> = sqlx::query_as("SELECT box, key, value FROM lock_secrets")
            .fetch_all(&mut *tx)
            .await
            .map_err(Error::db)?;
        let mut moved: Vec<(String, String, String)> = Vec::new();
        for (name, key, value) in stored {
            if let Some(plain) = carry_value(&carried, &name, &key, &value) {
                let value = encrypt_field(&fresh.key, &secrets::aad(&name, &key), secrets::FIELD, &plain)?;
                moved.push((name, key, value));
            }
        }
        for (from_id, from) in &carried {
            for user in &self.key_users {
                (user.rekey)(&mut tx, Rekey { from, from_id, to: &fresh.key, to_id: &fresh.vault_id }).await?;
            }
        }
        sqlx::query("DELETE FROM password_vault").execute(&mut *tx).await.map_err(Error::db)?;
        insert_row(&mut *tx, &fresh.vault_id, fresh.salt, &fresh.wrapped, None).await.map_err(Error::db)?;
        sqlx::query("DELETE FROM lock_secrets").execute(&mut *tx).await.map_err(Error::db)?;
        for (name, key, value) in moved {
            sqlx::query("INSERT INTO lock_secrets (box, key, value) VALUES (?, ?, ?)")
                .bind(name)
                .bind(key)
                .bind(value)
                .execute(&mut *tx)
                .await
                .map_err(Error::db)?;
        }
        delete_setting(&mut *tx, REPLACED_KEYS).await?;
        bump_replaced_gen(&mut *tx).await?;
        tx.commit().await.map_err(Error::db)?;
        self.right(Scope::Lock).await;
        self.right(Scope::Replaced).await;
        self.session.clear();
        self.vault.lock();
        self.drop_legacy().await;
        self.vault.set_open(fresh.kek, fresh.key, fresh.vault_id);
        self.emit(Event::Reset);
        Ok(true)
    }

    /// Open the vault with `password` once the lock accepted it, or stage it
    /// when there is no row yet. A wrong wrap is no error: the phase becomes mismatch.
    pub(crate) async fn open_with_password(&self, password: &str) -> Result<()> {
        self.open_with_password_then(password, true).await
    }

    /// [`Self::open_with_password`]; with `adopt` false the replaced keys
    /// are not moved.
    pub(crate) async fn open_with_password_then(&self, password: &str, adopt: bool) -> Result<()> {
        let row = load_row(&self.db).await?;
        let password = password.to_string();
        match row {
            None => {
                let salt = random_salt();
                let params = KdfParams::production(salt);
                let kek = blocking(move || derive_kek(&password, &params))
                    .await
                    .map_err(|_| Error::VaultMismatch)?;
                self.vault.set_pending(kek, salt);
                Ok(())
            }
            Some(row) => {
                if row.crypto_version != 1 {
                    self.vault.set_mismatch();
                    return Ok(());
                }
                let params = match kdf_from_row(&row) {
                    Ok(p) => p,
                    Err(_) => {
                        self.vault.set_mismatch();
                        return Ok(());
                    }
                };
                let wrapped = row.wrapped_key.clone();
                let vault_id = row.vault_id.clone();
                let secret = password.clone();
                let opened = blocking(move || {
                    let kek = derive_kek(&password, &params)?;
                    let key = unwrap_key(&wrapped, &kek, &vault_id)?;
                    Ok((kek, key, vault_id))
                })
                .await;
                #[cfg(test)]
                self.paused_at(crate::testing::PAUSE_OPEN).await;
                match opened {
                    Ok((kek, key, vault_id)) => {
                        self.vault.set_open(kek, key, vault_id);
                        // The unlock stands even when a replaced key stays closed.
                        if adopt {
                            self.reopen_replaced_keys(&secret).await;
                        }
                    }
                    Err(_) => self.vault.set_mismatch(),
                }
                Ok(())
            }
        }
    }

    /// After the vault opened: what a replaced key encrypted moves to the open
    /// key. A replaced key opens when this session held it, with the built-in
    /// secret, or with what `offer` brings: the secret that opened the vault,
    /// one the user names for the replaced keys, which may also be a recovery
    /// key, or the recovery key that has just opened the key row. A key that
    /// stays closed is kept for a later attempt; one that holds nothing on
    /// this device is given up.
    ///
    /// The key in memory is moved to only while it is the key of the row:
    /// the row is read in the transaction of every move and of the change
    /// of the list. A synced row that came while the key was opened (an
    /// unlock derives its key for seconds) would otherwise have the key of
    /// the gone row taken for the key in use and its wrap dropped — and
    /// with it everything it encrypted. Then nothing changes, memory follows
    /// the row ([`Self::follow_row`]) and the adoption starts again under
    /// the row's key, if it opens.
    ///
    /// A lock made [`Lock::without_adoption`] moves nothing: what it would
    /// leave behind (the entries of a module it does not know) is the
    /// product's to move.
    async fn adopt_replaced_keys(&self, offer: Offer<'_>) -> Result<ReplacedKeys> {
        if self.adopts {
            for _ in 0..3 {
                match self.adopt_under_row(offer).await? {
                    Some(done) => return Ok(done),
                    None => {
                        if !self.follow_row().await {
                            break;
                        }
                    }
                }
            }
        }
        Ok(ReplacedKeys {
            closed: self.closed_keys().await?,
            ..ReplacedKeys::default()
        })
    }

    /// One pass of [`Self::adopt_replaced_keys`]; `None` when the key in
    /// memory is not the key of the row (nothing changed).
    async fn adopt_under_row(&self, offer: Offer<'_>) -> Result<Option<ReplacedKeys>> {
        let mut done = ReplacedKeys::default();
        let kept = load_replaced(&self.db).await?;
        if kept.is_empty() {
            self.vault.retain_replaced(&[]);
            // No key waits: the guesses at one are of nothing any more.
            self.right(Scope::Replaced).await;
            done.tried = true;
            return Ok(Some(done));
        }
        let Some((key, vault_id)) = self.vault.open_key() else {
            // As `closed_keys`: the kept wrap of the row's own key waits
            // for nothing (review round 8, item 4).
            done.closed = self.closed_keys().await?;
            return Ok(Some(done));
        };
        if key_id(&self.db).await?.as_deref() != Some(vault_id.as_str()) {
            return Ok(None);
        }
        // What goes off the list: the keys moved here and the keys that
        // hold nothing. Only these: a key kept meanwhile by another writer
        // stays. The wrap of the key in use stays too: sync keeps it in its
        // own transaction before it writes the incoming row in another, and
        // once that row is written the kept wrap is all that opens what the
        // key encrypted. While it is the key of the row it waits for nothing
        // (`closed_keys` leaves it out).
        let mut gone: Vec<String> = Vec::new();
        for old in kept {
            if old.vault_id == vault_id {
                continue;
            }
            let mut old_key = self.vault.replaced_key(&old.vault_id);
            let from_memory = old_key.is_some();
            // The built-in secret opened it: it has no PIN of its own.
            let mut no_pin = false;
            if old_key.is_none() && !old.behind_lock {
                old_key = old.open(DEFAULT_SECRET).await;
                no_pin = old_key.is_some();
            }
            // Only a key the named secret opened says the secret is right:
            // a key held in memory or opened with the built-in secret says
            // nothing of it (review round 9, F1).
            let mut by_secret = false;
            if let (None, Some(secret)) = (&old_key, offer.secret()) {
                old_key = old.open(secret).await;
                by_secret = old_key.is_some();
            }
            if let (None, Some(recovery)) = (&old_key, offer.recovery()) {
                old_key = old.open_with_recovery(recovery).await;
                by_secret = old_key.is_some();
            }
            let given_up = old_key.is_none();
            let moved = match old_key {
                Some(old_key) => {
                    match reencrypt(
                        &self.db,
                        &self.key_users,
                        &old_key,
                        &old.vault_id,
                        &key,
                        &vault_id,
                        !old.boxes_moved,
                    )
                    .await?
                    {
                        Some(complete) => complete,
                        None => return Ok(None),
                    }
                }
                // Kept whatever it held when its row gave way; nothing of
                // it is here.
                None => !key_in_use(&self.db, &self.key_users, &old.vault_id, !old.boxes_moved).await?,
            };
            // A key that opened without the named secret (from memory, by
            // the built-in secret) and did not move: the secret named for
            // it is checked against its wrap all the same. Right — opened;
            // the key has no PIN — neither right nor wrong (review round
            // 10, item 1). Only for a secret the user names: an unlock
            // derives nothing more.
            if let (Some(secret), false, false, false) = (offer.named(), given_up, moved, by_secret) {
                by_secret = (!no_pin && secret != DEFAULT_SECRET && old.open(secret).await.is_some())
                    || old.open_with_recovery(secret).await.is_some();
                if !by_secret && !no_pin && from_memory && !old.behind_lock {
                    no_pin = old.open(DEFAULT_SECRET).await.is_some();
                }
                if !by_secret && no_pin {
                    done.no_pin += 1;
                }
            }
            if by_secret {
                done.by_secret += 1;
            }
            // Opened: moved with a key that opened, or opened by the named
            // secret even when an entry under it does not move (review
            // round 8, item 2).
            if !given_up && (moved || by_secret) {
                done.opened += 1;
            }
            if moved {
                if given_up {
                    done.given_up += 1;
                }
                gone.push(old.vault_id);
            }
        }
        #[cfg(test)]
        self.paused_at(crate::testing::PAUSE_ADOPT).await;
        let mut row_moved = false;
        let left = update_replaced(&self.db, |row, list| {
            if row.map(|r| r.vault_id.as_str()) != Some(vault_id.as_str()) {
                row_moved = true;
                return false;
            }
            let before = list.len();
            list.retain(|k| !gone.contains(&k.vault_id));
            list.len() != before
        })
        .await?;
        if row_moved {
            return Ok(None);
        }
        let waiting: Vec<&str> = left
            .iter()
            .map(|k| k.vault_id.as_str())
            .filter(|id| *id != vault_id)
            .collect();
        done.closed = waiting.len();
        done.tried = true;
        self.vault.retain_replaced(&waiting);
        if waiting.is_empty() {
            // No key waits: the guesses at one are of nothing any more.
            self.right(Scope::Replaced).await;
        }
        Ok(Some(done))
    }

    /// `adopt_replaced_keys` where the vault key became open by other means than
    /// an unlock, and the caller's work stands whether or not a replaced key opens.
    pub(crate) async fn reopen_replaced_keys(&self, secret: &str) {
        if let Err(e) = self.adopt_replaced_keys(Offer::Unlock(secret)).await {
            eprintln!("vault: {e}");
        }
    }

    /// [`Self::reopen_replaced_keys`] after a recovery: `recovery`, the
    /// code or the words that opened the key row, is tried on the recovery
    /// wraps of the kept keys.
    pub(crate) async fn reopen_replaced_keys_with_recovery(&self, recovery: &str) {
        if let Err(e) = self.adopt_replaced_keys(Offer::Recovery(recovery)).await {
            eprintln!("vault: {e}");
        }
    }

    /// Whether this device keeps something nothing open now reads and a
    /// key of it may still open:
    /// - a replaced key waits for its secret ([`Self::open_replaced_keys`])
    ///   and a module keeps an entry under it, or a value of the secret
    ///   boxes is not read by the key of the row (behind a closed lock,
    ///   where that key is not at hand: any value of the boxes);
    /// - the lock does not open the key of the row (a mismatch) and the
    ///   boxes hold values.
    ///
    /// Deleting such a thing loses what nobody has read; [`Lock::reset`]
    /// refuses to. A box value no key of this device opens — the key of the
    /// row is open and no replaced key waits — is not counted: nothing is
    /// lost with it. Behind an ordinarily closed lock with no replaced key
    /// the answer is false: the lock's own secret reads everything.
    ///
    /// Cheap while no replaced key is kept and the lock opens its key: the
    /// key row and the list are read, no value of a box is.
    pub async fn secrets_unread(&self) -> Result<bool> {
        Ok(self.judge_boxes(None, None).await?.1)
    }

    /// The key row and the replaced keys as they stand, and whether
    /// something is unread ([`Self::secrets_unread`]).
    ///
    /// Only the key of the row counts as a key at hand. A replaced key
    /// that waits holds what was never moved to the key in use, whether
    /// or not a secret given now would open it: its values and the
    /// entries of the modules under it are read by opening it
    /// ([`Self::open_replaced_keys`], an unlock, a recovery), which moves
    /// them — not by a reset that would delete them.
    ///
    /// Also returned: whether the key of the row is at hand
    /// ([`Self::row_key`]). `tried`: the row whose wrap the caller has
    /// just tried with `secret` and the built-in secret, and the key
    /// `secret` opened, if it did — it is not derived for again; a row
    /// that is another one by now is [`ERR_KEYS_CHANGED`].
    async fn judge_boxes(
        &self,
        secret: Option<&str>,
        tried: Option<&(RowPrint, Option<SecretKey>)>,
    ) -> Result<(Judged, bool, bool)> {
        let mut tx = self.db.begin().await.map_err(Error::db)?;
        let row = load_row(&mut *tx).await?;
        let kept_json = read_setting(&mut *tx, REPLACED_KEYS).await?;
        tx.commit().await.map_err(Error::db)?;
        let kept: Vec<ReplacedKey> = match &kept_json {
            Some(json) => parse_replaced(json)?,
            None => Vec::new(),
        };
        let own = row.as_ref().map(|row| row.vault_id.clone());
        let judged = Judged {
            row: row.as_ref().map(RowPrint::of),
            kept: kept_json,
        };
        if tried.is_some_and(|(print, _)| judged.row.as_ref() != Some(print)) {
            return Err(Error::other(ERR_KEYS_CHANGED));
        }
        let replaced: Vec<&ReplacedKey> = kept
            .iter()
            .filter(|k| Some(&k.vault_id) != own.as_ref())
            .collect();
        let key = match (&row, tried) {
            (Some(_), Some((_, Some(key)))) => Some(key.clone_key()),
            (Some(row), Some((_, None))) => self.row_key(row, None).await,
            (Some(row), None) => self.row_key(row, secret).await,
            (None, _) => None,
        };
        let at_hand = key.is_some();
        // An entry of a module under a replaced key: read only by opening
        // that key (the lock does not read the tables of the modules).
        for old in &replaced {
            if key_in_use(&self.db, &self.key_users, &old.vault_id, false).await? {
                return Ok((judged, true, at_hand));
            }
        }
        // A replaced key a value of the boxes may still be under.
        let waiting = replaced.iter().any(|k| !k.boxes_moved);
        let any_value = || async {
            let any: Option<i64> = sqlx::query_scalar("SELECT 1 FROM lock_secrets LIMIT 1")
                .fetch_optional(&self.db)
                .await
                .map_err(Error::db)?;
            Ok::<bool, Error>(any.is_some())
        };
        let unread = match key {
            // What the key of the row does not open, no key will.
            Some(_) if !waiting => false,
            Some(key) => {
                let stored: Vec<(String, String, String)> =
                    sqlx::query_as("SELECT box, key, value FROM lock_secrets")
                        .fetch_all(&self.db)
                        .await
                        .map_err(Error::db)?;
                stored.iter().any(|(name, k, value)| {
                    decrypt_field(&key, &secrets::aad(name, k), secrets::FIELD, value).is_err()
                })
            }
            // The key of the row is not at hand and a replaced key waits:
            // which of them a value is under cannot be told.
            None if waiting => any_value().await?,
            // No key of this device is left for a value to be under.
            None if row.is_none() => false,
            // A reset: its checked secret did not open the key of the row.
            // The status: the session is open and the key is not.
            None if secret.is_some() || self.vault.is_mismatch() => any_value().await?,
            // An ordinarily closed lock: its secret opens the key of the
            // row, and that reads every value.
            None => false,
        };
        Ok((judged, unread, at_hand))
    }

    /// The key of the row, when it is at hand: open in memory, or opened
    /// now by `secret` or by the built-in secret (whatever lock the row
    /// names: a row may name one and be wrapped by the other).
    async fn row_key(&self, row: &VaultRow, secret: Option<&str>) -> Option<SecretKey> {
        if let Some((key, vault_id)) = self.vault.open_key() {
            if vault_id == row.vault_id {
                return Some(key);
            }
        }
        let secret = secret?;
        let wrap = ReplacedKey::of(row);
        if let Some(key) = wrap.open(secret).await {
            return Some(key);
        }
        if secret != DEFAULT_SECRET {
            return wrap.open(DEFAULT_SECRET).await;
        }
        None
    }

    /// Whether the vault holds something this build does not read and a
    /// newer app wrote: a key row of another `crypto_version` or with
    /// key-derivation parameters over this build's maxima, a list of
    /// replaced keys of another shape, a replaced key with such a version
    /// or parameters, a value of the boxes in a later envelope. A reset is
    /// refused then ([`Error::RowUnsupported`]) and the status says so
    /// (`unsupported`): the way on is to update the app. Damage is not
    /// that: a row or a kept key of this version whose salt does not
    /// decode is one nothing opens ([`Wrap::Damaged`]).
    pub(crate) async fn unsupported(&self) -> Result<bool> {
        let mut tx = self.db.begin().await.map_err(Error::db)?;
        let row = load_row(&mut *tx).await?;
        let kept = read_setting(&mut *tx, REPLACED_KEYS).await?;
        let other: Vec<String> =
            sqlx::query_scalar("SELECT value FROM lock_secrets WHERE value NOT LIKE 'v1:%'")
                .fetch_all(&mut *tx)
                .await
                .map_err(Error::db)?;
        tx.commit().await.map_err(Error::db)?;
        if row.as_ref().is_some_and(|row| !row_supported(row)) {
            return Ok(true);
        }
        let kept = match kept.as_deref().map(parse_replaced) {
            Some(Err(Error::RowUnsupported)) => return Ok(true),
            Some(Ok(kept)) => kept,
            // A damaged list is not a newer app's.
            Some(Err(_)) | None => Vec::new(),
        };
        Ok(kept.iter().any(|k| k.params().is_err())
            || other
                .iter()
                .any(|value| crate::crypto::later_envelope(value)))
    }

    /// What a reset with the checked `secret` stands on
    /// ([`crate::Lock::reset`]), or its refusal.
    ///
    /// Only a vault the lock does not open is reset: the reset is the way
    /// out of a mismatch, never a way to empty a vault. A vault open in
    /// memory, a staged key with no row, and a closed lock whose `secret`
    /// opens the wrap of the row (an unlock would open the vault) are
    /// refused with [`ERR_NOT_MISMATCH`], no key row at all with
    /// [`ERR_NO_VAULT`]: nothing removed and nothing opened. Asked here, by the judgement the reset stands
    /// on, not by a status read before it: a vault that opened while the
    /// person confirmed is seen, and the key row judged by is compared
    /// again in the write transaction ([`still_as_judged`]).
    ///
    /// A mismatch in memory that is none: the wrap of the row opens with
    /// `secret` or with the built-in secret (a synced row under another
    /// salt; a row that names a lock and is wrapped by the built-in
    /// secret). The vault is opened, as an unlock would, what the replaced
    /// keys hold moves, and the reset is refused with
    /// [`Error::VaultOpened`], nothing removed: the person asked for a
    /// reset of a vault that would not open, and it is open now. The same
    /// behind a closed lock (a reset called without an unlock) whose row
    /// `secret` does not open and the built-in secret does: an unlock
    /// would have ended in that mismatch. The caller tells the rest of
    /// the app ([`crate::Lock::reset`]).
    ///
    /// A true mismatch — neither memory nor `secret` nor the built-in
    /// secret opens the wrap of the row: nothing can move to a key of the
    /// row nobody has, so the reset itself is the move. The replaced keys
    /// at hand (held by this session, opened by the built-in secret or by
    /// `secret`: also the row's own key by an earlier wrap of it) are
    /// returned whatever the boxes hold, and what they read — the values
    /// of the boxes and the entries of the modules — is carried to the
    /// new key. With something unread the reset goes only when every
    /// value of the boxes is read by one of them and no other replaced
    /// key holds an entry of a module: a value none of them reads may be
    /// under the key of the row, which its recovery key opens
    /// ([`Error::SecretsUnread`]).
    ///
    /// What goes in a true mismatch — the entries of the modules under the
    /// key of the row: pass deletes those passwords, and the deletes reach
    /// every device by sync — the recovery key of the row would read: while
    /// the row has one and its key is not carried, the reset is refused
    /// with [`Error::RecoveryUnused`] unless `recovery_unused` (the
    /// person's word) says it is not to be had, as [`Self::give_up_unread`]
    /// is. Asked last: a reset refused for another reason asks nothing.
    pub(crate) async fn judge_reset(&self, secret: &str, recovery_unused: bool) -> Result<ResetPlan> {
        let closed = self.vault.is_closed();
        if !closed && !self.vault.is_mismatch() {
            return Err(Error::other(ERR_NOT_MISMATCH));
        }
        let Some(row) = load_row(&self.db).await? else {
            return Err(Error::other(ERR_NO_VAULT));
        };
        let wrap = ReplacedKey::of(&row);
        let opened = match wrap.try_open(secret).await? {
            // A closed lock whose secret opens the key: no mismatch.
            Some(_) if closed => return Err(Error::other(ERR_NOT_MISMATCH)),
            Some(opened) => Some(opened),
            None if secret != DEFAULT_SECRET => wrap.try_open(DEFAULT_SECRET).await?,
            None => None,
        };
        if let Some((kek, key)) = opened {
            self.vault.set_open(kek, key, row.vault_id);
            self.reopen_replaced_keys(secret).await;
            return Err(Error::VaultOpened);
        }
        let tried = (RowPrint::of(&row), None);
        let (judged, unread, at_hand) = self.judge_boxes(Some(secret), Some(&tried)).await?;
        if at_hand {
            // The key of the row came into memory since: the vault is open.
            return Err(Error::other(ERR_NOT_MISMATCH));
        }
        let Some(row) = load_row(&self.db).await? else {
            return Err(Error::other(ERR_KEYS_CHANGED));
        };
        if Some(RowPrint::of(&row)) != judged.row {
            return Err(Error::other(ERR_KEYS_CHANGED));
        }
        let kept: Vec<ReplacedKey> = match &judged.kept {
            Some(json) => parse_replaced(json)?,
            None => Vec::new(),
        };
        let mut carried: Vec<(String, SecretKey)> = Vec::new();
        if let Some(key) = self.vault.replaced_key(&row.vault_id) {
            carried.push((row.vault_id.clone(), key));
        }
        for old in &kept {
            if carried.iter().any(|(id, _)| *id == old.vault_id) {
                continue;
            }
            match self.key_at_hand(old, Some(secret)).await? {
                Some(key) => carried.push((old.vault_id.clone(), key)),
                // The kept wrap of the row's own key waits for nothing.
                None if old.vault_id == row.vault_id => {}
                None => {
                    if key_in_use(&self.db, &self.key_users, &old.vault_id, false).await? {
                        return Err(Error::SecretsUnread);
                    }
                }
            }
        }
        // With nothing unread — no value of the boxes and no entry under
        // a key that waits — what the keys at hand read of the modules is
        // carried all the same, and the rest is the person's to reset.
        if unread {
            if carried.is_empty() {
                return Err(Error::SecretsUnread);
            }
            let stored: Vec<(String, String, String)> =
                sqlx::query_as("SELECT box, key, value FROM lock_secrets")
                    .fetch_all(&self.db)
                    .await
                    .map_err(Error::db)?;
            if stored
                .iter()
                .any(|(name, k, value)| carry_value(&carried, name, k, value).is_none())
            {
                return Err(Error::SecretsUnread);
            }
        }
        // The key of the row is not carried: what is under it goes, and
        // the recovery key of the row reads that.
        let row_carried = carried.iter().any(|(id, _)| *id == row.vault_id);
        if recovery_reads_what_goes(&row, row_carried) && !recovery_unused {
            return Err(Error::RecoveryUnused);
        }
        Ok(ResetPlan { judged, carried })
    }

    /// The number that grows with every change of the replaced keys
    /// ([`REPLACED_GEN`]).
    pub(crate) async fn replaced_generation(&self) -> Result<u64> {
        replaced_gen(&self.db).await
    }

    /// The replaced keys a box value may still be under (as
    /// [`Self::closed_keys`], without the keys whose box values all moved),
    /// [`Self::replaced_generation`] and the vault id of the key row as one
    /// snapshot of the data file.
    pub(crate) async fn closed_keys_and_generation(&self) -> Result<(usize, u64, Option<String>)> {
        let mut tx = self.db.begin().await.map_err(Error::db)?;
        let own = load_row(&mut *tx).await?.map(|row| row.vault_id);
        let kept = load_replaced(&mut *tx).await?;
        let generation = replaced_gen(&mut *tx).await?;
        tx.commit().await.map_err(Error::db)?;
        let closed = kept
            .iter()
            .filter(|k| Some(&k.vault_id) != own.as_ref() && !k.boxes_moved)
            .count();
        Ok((closed, generation, own))
    }

    /// How many replaced keys wait for the secret that opens them: what they
    /// encrypted on this device cannot be read until then.
    pub async fn closed_keys(&self) -> Result<usize> {
        // One snapshot: a row and a list read apart could be those of
        // before and after a synced row.
        let mut tx = self.db.begin().await.map_err(Error::db)?;
        let own = load_row(&mut *tx).await?.map(|row| row.vault_id);
        let kept = load_replaced(&mut *tx).await?;
        tx.commit().await.map_err(Error::db)?;
        Ok(kept
            .iter()
            .filter(|k| Some(&k.vault_id) != own.as_ref())
            .count())
    }

    /// Open the replaced keys with a secret the user names for them: the PIN or
    /// password this device had before a synced row brought another lock, or the
    /// recovery key that went with it. The vault must be open. Returns how many
    /// keys stay closed; a secret that opens none is an error.
    ///
    /// Wrong secrets are counted in the data file, apart from those of the
    /// lock, and each one after the second costs a wait that grows
    /// ([`Error::Wait`]: the secret is not looked at before it is over). An
    /// unlock forgives none of them: only a secret that opened a replaced
    /// key itself does.
    ///
    /// `secret` may be the recovery key of the replaced row instead: the
    /// code of 24 characters or the 12 words, whichever its second wrap
    /// was made with. A secret that could not be tried at all (the key row
    /// kept changing under the pass) is neither right nor wrong: an error
    /// to try again, nothing counted.
    pub async fn open_replaced_keys(&self, secret: &str) -> Result<usize> {
        if self.closed_keys().await? == 0 {
            // No key waits: a count left by keys that went is of nothing.
            self.right(Scope::Replaced).await;
        }
        self.admit(Scope::Replaced).await?;
        self.require_open()?;
        let done = self.adopt_replaced_keys(Offer::Named(secret)).await?;
        if !done.tried {
            return Err(Error::other(ERR_NOT_TRIED));
        }
        // Keys without a PIN do not make a named secret wrong (review
        // round 10, item 1).
        let behind_a_secret = done.closed > done.no_pin;
        if done.by_secret > 0 {
            self.right(Scope::Replaced).await;
        } else if behind_a_secret {
            // It opened no key itself and a key behind a secret stays
            // closed: a wrong guess, also when a key held in memory moved.
            self.wrong(Scope::Replaced).await;
        }
        if done.opened == 0 && behind_a_secret {
            return Err(Error::other(crate::ERR_WRONG));
        }
        self.emit(Event::Changed);
        Ok(done.closed)
    }

    /// Give up what this device keeps and no secret the person has will
    /// read: the way out when the PIN this device had is forgotten and no
    /// recovery key opens the replaced key (pq-plan §11, rows 108, 131).
    /// `confirm` is [`GIVE_UP_WORD`], typed by the person: what goes is
    /// gone for good. `secret` is the secret of the lock, where the device
    /// has one: checked and counted as a reset checks it
    /// ([`crate::Lock::verify`]); without a lock it is not asked for.
    /// `recovery_unused` is the person's word that the recovery key of the
    /// vault is not to be had (below).
    ///
    /// Nothing goes that something at hand reads. In order:
    ///
    /// 1. A vault a newer app wrote — the key row, the list of replaced
    ///    keys or one of them ([`Error::RowUnsupported`]) — is refused
    ///    untouched, before the secret is looked at.
    /// 2. The key of the row. A mismatch in memory means only that the
    ///    key of the session did not unwrap the row: the secret and the
    ///    built-in secret are tried on the row's own wrap, and what opens
    ///    it opens the vault. Failing that, the key this session holds
    ///    for the row's vault id and an earlier wrap of the same key kept
    ///    in the list are tried: they read what is under the key of the
    ///    row, though they do not open the vault. A staged key (no row
    ///    yet, or a row that came since) first becomes or follows the row,
    ///    as on first use.
    /// 3. With the key of the row open, one pass of the adoption with what
    ///    is at hand — the keys this session holds, the built-in secret,
    ///    the secret of the lock: what opens is moved, as after an unlock.
    /// 4. Every replaced key still listed is tried with the same. One that
    ///    opens and whose values did not move refuses the whole (the error
    ///    of the pass, or [`ERR_NOT_TRIED`]); a wrap or a derivation that
    ///    could not be tried is an error too, never «does not open».
    ///
    /// What goes then: the replaced keys nothing at hand opens; a replaced
    /// key at hand whose box values all moved in a pass that ran to its
    /// end and that stays listed only for an entry of a module its own
    /// key did not read; and the values of the boxes that neither the key
    /// of the row nor a replaced key at hand reads. A value in an envelope
    /// later than this build's is a newer app's and never goes. A list
    /// that is not JSON at all goes but for its entries that still read
    /// and open. The entries the modules keep under a forgotten key are
    /// not touched and not asked for: they are the vault's, another device
    /// that holds that key reads them, and a reset removes them.
    ///
    /// A true mismatch — nothing at hand gives the key of the row: every
    /// value no replaced key at hand reads goes, also what is under the
    /// key of the row. The recovery key of the row would read that: while
    /// the row has one, this is refused with [`Error::RecoveryUnused`]
    /// unless `recovery_unused` says it is not to be had. The key row
    /// stays, but its recovery key reads no box value any more after
    /// this — only what the modules keep under the key of the vault; the
    /// replaced keys at hand stay listed with what they read, and a reset
    /// carries that to its new key ([`crate::Lock::reset`]).
    ///
    /// Refused behind a closed lock, without the word, without the secret
    /// of the lock, and while nothing waits ([`ERR_NOTHING_WAITS`]; not
    /// when the call itself opened the row or moved something). The key
    /// row — its key, wrap, lock and second wrap — and the list judged by
    /// are compared again in the write transaction ([`ERR_KEYS_CHANGED`]),
    /// and a second wrap come since asks the word again. After it a
    /// value that went is missing, not unreadable.
    pub async fn give_up_unread(
        &self,
        confirm: &str,
        secret: Option<&str>,
        recovery_unused: bool,
    ) -> Result<()> {
        if confirm != GIVE_UP_WORD {
            return Err(Error::other(ERR_NOT_CONFIRMED));
        }
        if self.is_locked().await {
            return Err(Error::VaultLocked);
        }
        let mut read = self.db.begin().await.map_err(Error::db)?;
        let mut row = load_row(&mut *read).await?;
        let raw_before = read_setting(&mut *read, REPLACED_KEYS).await?;
        read.commit().await.map_err(Error::db)?;
        // Before the secret: a vault this build does not read says nothing
        // of a secret, and none is counted as wrong against it.
        if row.as_ref().is_some_and(|row| !row_supported(row)) {
            return Err(Error::RowUnsupported);
        }
        let list_reads = match raw_before.as_deref().map(parse_replaced) {
            Some(Err(Error::RowUnsupported)) => return Err(Error::RowUnsupported),
            Some(Err(_)) => {
                let saved = salvage_replaced(raw_before.as_deref().unwrap_or_default())?;
                supported_wraps(&saved)?;
                false
            }
            Some(Ok(kept)) => {
                supported_wraps(&kept)?;
                true
            }
            None => true,
        };
        if self.vault.open_key().is_none() && !self.vault.is_mismatch() {
            if row.is_none() && raw_before.is_none() {
                // No key row and no replaced key: nothing was ever kept.
                return Err(Error::other(ERR_NOTHING_WAITS));
            }
            // A staged key becomes the key of a row, or follows the row
            // that came since, as on first use.
            match self.ensure_key().await {
                Ok(_) | Err(Error::VaultMismatch) => {}
                Err(e) => return Err(e),
            }
            row = load_row(&self.db).await?;
        }
        let Some(row) = row else {
            return Err(Error::VaultLocked);
        };
        if !row_supported(&row) {
            return Err(Error::RowUnsupported);
        }
        let named = match secret.filter(|s| !s.is_empty()) {
            Some(secret) => match self.verify(secret).await {
                Ok(()) => Some(secret),
                // No lock to check it against: the built-in secret is at hand.
                Err(Error::VaultLocked) => None,
                Err(e) => return Err(e),
            },
            None if self.enabled().await => return Err(Error::other(crate::ERR_WRONG)),
            None => None,
        };
        let at_hand = named.unwrap_or(DEFAULT_SECRET);
        let mut progressed = false;
        if self.vault.open_key().is_none() {
            if !self.vault.is_mismatch() {
                return Err(Error::VaultLocked);
            }
            // The secret on the wrap of the row itself, under its own salt,
            // then the built-in one, whatever lock the row names. A
            // derivation that fails is an error, not a wrap that does not
            // open.
            let wrap = ReplacedKey::of(&row);
            let mut opened = wrap.try_open(at_hand).await?;
            if opened.is_none() && named.is_some() {
                opened = wrap.try_open(DEFAULT_SECRET).await?;
            }
            if let Some((kek, key)) = opened {
                self.vault.set_open(kek, key, row.vault_id.clone());
                progressed = true;
            }
        }
        let open = self.vault.open_key();
        if open.as_ref().is_some_and(|(_, id)| *id != row.vault_id) {
            return Err(Error::other(ERR_KEYS_CHANGED));
        }
        // What is at hand is tried on every replaced key, and what opens
        // moves. A list that does not read cannot be moved from.
        let pass = match (&open, list_reads && raw_before.is_some()) {
            (Some(_), true) => Some(self.adopt_replaced_keys(Offer::Unlock(at_hand)).await),
            _ => None,
        };
        let pass_ran = matches!(&pass, Some(Ok(done)) if done.tried);
        // One snapshot of the row and the list to judge by.
        let mut read = self.db.begin().await.map_err(Error::db)?;
        let judged_row = load_row(&mut *read).await?;
        let raw = read_setting(&mut *read, REPLACED_KEYS).await?;
        read.commit().await.map_err(Error::db)?;
        let judged = RowPrint::of(&row);
        if judged_row.as_ref().map(RowPrint::of).as_ref() != Some(&judged) {
            return Err(Error::other(ERR_KEYS_CHANGED));
        }
        // The pass moved something: entries left the list, or the box
        // values of one moved.
        progressed |= raw != raw_before;
        let (kept, damaged) = match raw.as_deref().map(parse_replaced) {
            None => (Vec::new(), false),
            Some(Ok(kept)) => (kept, false),
            Some(Err(Error::RowUnsupported)) => return Err(Error::RowUnsupported),
            Some(Err(_)) => (salvage_replaced(raw.as_deref().unwrap_or_default())?, true),
        };
        supported_wraps(&kept)?;
        let mut readers: Vec<SecretKey> = open.iter().map(|(key, _)| key.clone_key()).collect();
        // The key of the row by other means than its wrap: it reads what
        // is under it, the vault stays closed to the lock.
        let mut row_reader = match &open {
            Some(_) => None,
            None => self.vault.replaced_key(&row.vault_id),
        };
        let mut stay: Vec<&ReplacedKey> = Vec::new();
        // Keys at hand that go though they open: all they held moved.
        let mut left: Vec<(&str, SecretKey)> = Vec::new();
        let mut gone = 0usize;
        let mut waits = 0usize;
        for old in &kept {
            if old.vault_id == row.vault_id {
                if open.is_none() && row_reader.is_none() {
                    row_reader = self.key_at_hand(old, named).await?;
                }
                stay.push(old);
                continue;
            }
            match self.key_at_hand(old, named).await? {
                // Its box values moved in the pass that has just run to
                // its end, and what a module still keeps under it its own
                // key did not read: it holds nothing a key reads.
                Some(key) if pass_ran && old.boxes_moved => {
                    gone += 1;
                    left.push((old.vault_id.as_str(), key));
                }
                Some(key) => {
                    readers.push(key);
                    stay.push(old);
                    waits += 1;
                }
                None => gone += 1,
            }
        }
        // A key that opens and is still here: the move did not go. Not
        // tried, or failed — nothing is given up beside it.
        if waits > 0 {
            match pass {
                Some(Err(e)) => return Err(e),
                Some(Ok(done)) if !done.tried => return Err(Error::other(ERR_NOT_TRIED)),
                _ => {}
            }
        }
        let row_known = open.is_some() || row_reader.is_some();
        readers.extend(row_reader);
        #[cfg(test)]
        self.paused_at(crate::testing::PAUSE_GIVE_UP).await;

        // The row and the list are those judged above, or nothing goes.
        let mut tx = begin_write(&self.db).await?;
        let row_now = load_row(&mut *tx).await?;
        if row_now.as_ref().map(RowPrint::of).as_ref() != Some(&judged)
            || read_setting(&mut *tx, REPLACED_KEYS).await? != raw
        {
            return Err(Error::other(ERR_KEYS_CHANGED));
        }
        let stored: Vec<(String, String, String)> =
            sqlx::query_as("SELECT box, key, value FROM lock_secrets")
                .fetch_all(&mut *tx)
                .await
                .map_err(Error::db)?;
        let lost: Vec<&(String, String, String)> = stored
            .iter()
            .filter(|(name, k, value)| {
                // A value of a later envelope is a newer app's, not one no
                // key reads.
                !crate::crypto::later_envelope(value)
                    && !readers.iter().any(|key| {
                        decrypt_field(key, &secrets::aad(name, k), secrets::FIELD, value).is_ok()
                    })
            })
            .collect();
        // With the vault open, a value its key does not read waits for a
        // replaced key or for none: without one, nothing waits. While the
        // lock does not open the vault, a value nothing at hand reads goes
        // — also when the key of the row is at hand by other means: there
        // a reset refuses it, and this is the way out.
        if gone == 0 && !damaged && (open.is_some() || lost.is_empty()) {
            drop(tx);
            if progressed {
                self.emit(Event::Changed);
                return Ok(());
            }
            return Err(Error::other(ERR_NOTHING_WAITS));
        }
        // What goes in a true mismatch may be under the key of the row,
        // and the recovery key of the row reads that.
        if recovery_reads_what_goes(&row, row_known) && !recovery_unused {
            return Err(Error::RecoveryUnused);
        }
        // An entry of a module that came under a key about to go since the
        // pass (a batch of sync), and that its key reads, moves now, in
        // this transaction: only what its own key does not read stays.
        if let Some((to, to_id)) = &open {
            for (from_id, from) in &left {
                for user in &self.key_users {
                    let moving = Rekey {
                        from,
                        from_id,
                        to,
                        to_id,
                    };
                    (user.rekey)(&mut tx, moving).await?;
                }
            }
        }
        if gone > 0 || damaged {
            if stay.is_empty() {
                delete_setting(&mut *tx, REPLACED_KEYS).await?;
            } else {
                let json = serde_json::to_string(&stay).map_err(Error::other)?;
                write_setting(&mut *tx, REPLACED_KEYS, &json).await?;
            }
        }
        // Also without a change of the list: a reader that judged a value
        // by the generation judges it again.
        bump_replaced_gen(&mut *tx).await?;
        for (name, k, _) in lost {
            sqlx::query("DELETE FROM lock_secrets WHERE box = ? AND key = ?")
                .bind(name)
                .bind(k)
                .execute(&mut *tx)
                .await
                .map_err(Error::db)?;
        }
        tx.commit().await.map_err(Error::db)?;
        let waiting: Vec<&str> = stay
            .iter()
            .map(|k| k.vault_id.as_str())
            .filter(|id| *id != row.vault_id)
            .collect();
        // The key this session holds for the row itself stays while the
        // lock does not open the row.
        let mut held = waiting.clone();
        if open.is_none() {
            held.push(row.vault_id.as_str());
        }
        self.vault.retain_replaced(&held);
        if waiting.is_empty() {
            self.right(Scope::Replaced).await;
        } else if damaged && open.is_some() {
            // The entries saved from a damaged list open: they move now.
            self.reopen_replaced_keys(at_hand).await;
        }
        self.emit(Event::Changed);
        Ok(())
    }

    /// The replaced key `old`, when something at hand opens it: this
    /// session holds it, the built-in secret wrapped it (a key without a
    /// PIN), or `named`, the checked secret of the lock, did — what a pass
    /// of [`Self::adopt_replaced_keys`] tries.
    ///
    /// An error when a wrap could not be tried ([`ReplacedKey::try_open`]):
    /// such a key is not one nothing opens.
    async fn key_at_hand(
        &self,
        old: &ReplacedKey,
        named: Option<&str>,
    ) -> Result<Option<SecretKey>> {
        if let Some(key) = self.vault.replaced_key(&old.vault_id) {
            return Ok(Some(key));
        }
        if !old.behind_lock {
            if let Some((_, key)) = old.try_open(DEFAULT_SECRET).await? {
                return Ok(Some(key));
            }
        }
        match named {
            Some(secret) => Ok(old.try_open(secret).await?.map(|(_, key)| key)),
            None => Ok(None),
        }
    }

    /// `none` | `ok` | `mismatch` for the lock status payload.
    pub(crate) async fn vault_label(&self) -> String {
        match self.vault.label() {
            "ok" => "ok".into(),
            "mismatch" => "mismatch".into(),
            "none" => "none".into(),
            _ => match load_row(&self.db).await {
                Ok(Some(_)) => "ok".into(),
                _ => "none".into(),
            },
        }
    }

    /// The vault key, when the vault is open.
    pub fn require_open(&self) -> Result<(SecretKey, String)> {
        if let Some(open) = self.vault.open_key() {
            return Ok(open);
        }
        if self.vault.is_mismatch() {
            Err(Error::VaultMismatch)
        } else {
            Err(Error::VaultLocked)
        }
    }

    /// The vault key, made on first use: without a row the staged key goes
    /// into a new row, wrapped by the secret that staged it — the session's,
    /// or the built-in one without a lock. Returns the key and the vault id.
    pub async fn ensure_key(&self) -> Result<(SecretKey, String)> {
        if let Some(open) = self.vault.open_key() {
            return Ok(open);
        }
        if self.vault.is_mismatch() {
            return Err(Error::VaultMismatch);
        }
        let Some((kek, salt)) = self.vault.pending() else {
            return Err(Error::VaultLocked);
        };
        if let Some(row) = load_row(&self.db).await? {
            return self.adopt_existing(kek, row).await;
        }

        let vault_id = Uuid::new_v4().to_string();
        let key = SecretKey::random();
        let wrapped = wrap_key(&key, &kek, &vault_id).map_err(|_| Error::DecryptFailed)?;
        let meta = self.session.meta();
        let inserted = insert_row(&self.db, &vault_id, salt, &wrapped, meta.as_ref()).await;

        if let Err(e) = inserted {
            if e.to_string().contains("UNIQUE") {
                if let Some(row) = load_row(&self.db).await? {
                    return self.adopt_existing(kek, row).await;
                }
            }
            return Err(Error::db(e));
        }
        self.vault.set_open(kek, key.clone_key(), vault_id.clone());
        self.drop_legacy().await;
        self.reopen_replaced_keys(DEFAULT_SECRET).await;
        Ok((key, vault_id))
    }

    async fn adopt_existing(&self, kek: SecretKey, row: VaultRow) -> Result<(SecretKey, String)> {
        let vault_id = row.vault_id;
        let wrapped = row.wrapped_key;
        let kek_job = kek.clone_key();
        let id_job = vault_id.clone();
        let key = match blocking(move || unwrap_key(&wrapped, &kek_job, &id_job)).await {
            Ok(key) => key,
            Err(_) => {
                self.vault.set_mismatch();
                return Err(Error::VaultMismatch);
            }
        };
        self.vault.set_open(kek, key.clone_key(), vault_id.clone());
        self.reopen_replaced_keys(DEFAULT_SECRET).await;
        Ok((key, vault_id))
    }

    /// The key in memory follows the key row: the key of a row that is gone
    /// is held as a replaced one, the key of the row opens with the
    /// key-encryption key of the session, or the vault is a mismatch. True
    /// when the key of the row is open now.
    pub(crate) async fn follow_row(&self) -> bool {
        let row = match load_row(&self.db).await {
            Ok(row) => row,
            Err(_) => return false,
        };
        // The open key is that of a row which is gone. No secret at hand may wrap
        // it, so it stays in memory until what it encrypted can move to the new key.
        if let Some((key, vault_id)) = self.vault.open_key() {
            if row.as_ref().map(|r| r.vault_id.as_str()) != Some(vault_id.as_str()) {
                self.vault.hold_replaced(key, vault_id);
            }
        }
        let Some(kek) = self.vault.kek() else {
            return false;
        };
        let Some(row) = row else {
            self.vault.set_pending(kek, random_salt());
            return false;
        };
        if row.crypto_version != 1 {
            self.vault.set_mismatch();
            return false;
        }
        let wrapped = row.wrapped_key;
        let vault_id = row.vault_id;
        let kek_job = kek.clone_key();
        let id_job = vault_id.clone();
        match blocking(move || unwrap_key(&wrapped, &kek_job, &id_job)).await {
            Ok(key) => {
                self.vault.set_open(kek, key, vault_id);
                true
            }
            Err(_) => {
                // The row kept its key and came under another wrap: the
                // key this session had open still reads what is under it,
                // though the lock no longer opens the row. Held, so that
                // nothing under it is taken for unreadable while the
                // session lasts ([`Self::give_up_unread`], a reset).
                if let Some((key, open_id)) = self.vault.open_key() {
                    if open_id == vault_id {
                        self.vault.hold_replaced(key, open_id);
                    }
                }
                self.vault.set_mismatch();
                false
            }
        }
    }

    /// The session closed because the row came with another lock
    /// ([`crate::Lock::refresh_after_sync`]): the key of the row itself,
    /// held while the session lasted ([`Self::follow_row`], an unlock into
    /// a mismatch), goes with the session — behind a closed lock the key
    /// of the row is not kept in memory. The keys of rows that gave way
    /// stay for the unlock that follows, as before.
    pub(crate) async fn drop_held_key_of_row(&self) {
        match load_row(&self.db).await {
            Ok(Some(row)) => self.vault.drop_replaced(&row.vault_id),
            Ok(None) => {}
            Err(e) => eprintln!("lock: {e}"),
        }
    }

    /// After an unlock that ended in a mismatch: the replaced keys the
    /// secret of the lock or the built-in secret opens (an earlier wrap of
    /// the row's own key among them) are held by the session, as a key of
    /// a row that gave way is. Nothing moves — there is no key of the row
    /// to move to; the status then tells without a derivation whether a
    /// reset would carry what they read ([`Self::reset_carries`]). A wrap
    /// that could not be tried is left for the reset to tell.
    pub(crate) async fn hold_keys_at_hand(&self, secret: &str) {
        let Ok(kept) = load_replaced(&self.db).await else {
            return;
        };
        for old in &kept {
            if self.vault.replaced_key(&old.vault_id).is_some() {
                continue;
            }
            if let Ok(Some(key)) = self.key_at_hand(old, Some(secret)).await {
                self.vault.hold_replaced(key, old.vault_id.clone());
            }
        }
    }

    /// The boxes of the lock that hold a value giving up what is closed
    /// would delete ([`Self::give_up_unread`]), as far as the session can
    /// tell without a secret and without deriving a key: a value that no
    /// key it holds reads — the key of the row open in memory, a replaced
    /// key it holds (the key of a row that gave way, what an unlock in a
    /// mismatch found at hand: [`Self::hold_keys_at_hand`]). A value in an
    /// envelope later than this build's never goes and is not counted.
    /// Empty behind a closed lock and without a key row (the give-up is
    /// refused or has nothing there), and while the key of the row is open
    /// and no replaced key waits: nothing goes then. The screen names what
    /// the modules of these boxes lose, whether or not they are switched
    /// on (`LockStatus::give_up_boxes`). Sorted, each box once.
    pub(crate) async fn give_up_boxes(&self) -> Result<Vec<String>> {
        if self.vault.is_closed() {
            return Ok(Vec::new());
        }
        let mut tx = self.db.begin().await.map_err(Error::db)?;
        let row = load_row(&mut *tx).await?;
        let kept = load_replaced(&mut *tx).await?;
        tx.commit().await.map_err(Error::db)?;
        let Some(row) = row else {
            return Ok(Vec::new());
        };
        let mut keys: Vec<SecretKey> = Vec::new();
        if let Some((key, vault_id)) = self.vault.open_key() {
            if vault_id == row.vault_id {
                keys.push(key);
            }
        }
        let waiting = kept
            .iter()
            .any(|k| k.vault_id != row.vault_id && !k.boxes_moved);
        if !keys.is_empty() && !waiting {
            return Ok(Vec::new());
        }
        for id in std::iter::once(&row.vault_id).chain(kept.iter().map(|k| &k.vault_id)) {
            if let Some(key) = self.vault.replaced_key(id) {
                keys.push(key);
            }
        }
        let stored: Vec<(String, String, String)> =
            sqlx::query_as("SELECT box, key, value FROM lock_secrets")
                .fetch_all(&self.db)
                .await
                .map_err(Error::db)?;
        let mut boxes: Vec<String> = stored
            .into_iter()
            .filter(|(name, k, value)| {
                !crate::crypto::later_envelope(value)
                    && !keys.iter().any(|key| {
                        decrypt_field(key, &secrets::aad(name, k), secrets::FIELD, value).is_ok()
                    })
            })
            .map(|(name, _, _)| name)
            .collect();
        boxes.sort();
        boxes.dedup();
        Ok(boxes)
    }

    /// Whether a reset or a give-up here would ask the person's word that
    /// the recovery key of the row is not to be had ([`Error::RecoveryUnused`]),
    /// by the rule both ask it by ([`recovery_reads_what_goes`]), as far as
    /// the session can tell without a secret: the lock does not open the
    /// key of the row (a mismatch), the row has a recovery key, and the
    /// session does not hold the key of the row. An unlock in a mismatch
    /// holds every replaced key the secret of the lock opens, the row's own
    /// among them ([`Self::hold_keys_at_hand`]), and a reset or a give-up is
    /// given that secret: a key the session holds is the key they find. The
    /// screen asks the question only then (`LockStatus::asks_recovery`).
    pub(crate) async fn asks_recovery(&self) -> Result<bool> {
        if !self.vault.is_mismatch() {
            return Ok(false);
        }
        let Some(row) = load_row(&self.db).await? else {
            return Ok(false);
        };
        let held = self.vault.replaced_key(&row.vault_id).is_some();
        Ok(recovery_reads_what_goes(&row, held))
    }

    /// Whether a reset would go and carry something to its new key
    /// ([`Self::judge_reset`]), as far as the session can tell without a
    /// secret and without deriving a key: the lock does not open the key
    /// of the row, the session holds replaced keys (the key of a row that
    /// gave way, what an unlock found at hand), every value of the boxes
    /// is read by one of them, no other replaced key holds an entry of a
    /// module, and there is something to carry — a value of the boxes or
    /// an entry of a module under a held key. The screen offers the reset
    /// by it though `secrets_unread` is true. False while the vault holds
    /// what a newer app wrote ([`Self::unsupported`]): the reset is
    /// refused then. False is otherwise no refusal: a key only the secret
    /// opens is found by the reset itself.
    pub(crate) async fn reset_carries(&self) -> Result<bool> {
        if !self.vault.is_mismatch() {
            return Ok(false);
        }
        // A reset is refused while a newer app's data is here.
        if self.unsupported().await? {
            return Ok(false);
        }
        let mut tx = self.db.begin().await.map_err(Error::db)?;
        let row = load_row(&mut *tx).await?;
        let kept = load_replaced(&mut *tx).await?;
        let stored: Vec<(String, String, String)> =
            sqlx::query_as("SELECT box, key, value FROM lock_secrets")
                .fetch_all(&mut *tx)
                .await
                .map_err(Error::db)?;
        tx.commit().await.map_err(Error::db)?;
        let Some(row) = row else {
            return Ok(false);
        };
        let mut held: Vec<(String, SecretKey)> = Vec::new();
        if let Some(key) = self.vault.replaced_key(&row.vault_id) {
            held.push((row.vault_id.clone(), key));
        }
        for old in &kept {
            if held.iter().any(|(id, _)| *id == old.vault_id) {
                continue;
            }
            match self.vault.replaced_key(&old.vault_id) {
                Some(key) => held.push((old.vault_id.clone(), key)),
                None if old.vault_id == row.vault_id => {}
                None => {
                    if key_in_use(&self.db, &self.key_users, &old.vault_id, false).await? {
                        return Ok(false);
                    }
                }
            }
        }
        if held.is_empty()
            || stored
                .iter()
                .any(|(name, k, value)| carry_value(&held, name, k, value).is_none())
        {
            return Ok(false);
        }
        if !stored.is_empty() {
            return Ok(true);
        }
        for (id, _) in &held {
            if key_in_use(&self.db, &self.key_users, id, false).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// What happens to the key of a row that a synced row takes the place of.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{key_row, pool, PASSWORDS};

    /// The lock of a product whose module keeps passwords under the key.
    fn with_passwords(db: &Pool<Sqlite>) -> Lock {
        Lock::with_key_users(db.clone(), vec![PASSWORDS])
    }

    async fn store_password(db: &Pool<Sqlite>, key: &SecretKey, vault_id: &str) {
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id)
             VALUES ('pw-1', ?, ?, ?)",
        )
        .bind(encrypt_field(key, "pw-1", "password", "hunter2").unwrap())
        .bind(encrypt_field(key, "pw-1", "note", "the panel").unwrap())
        .bind(vault_id)
        .execute(db)
        .await
        .unwrap();
    }

    async fn store_secret(db: &Pool<Sqlite>, key: &SecretKey) {
        let value = encrypt_field(
            key,
            &secrets::aad("messenger", "nsec"),
            secrets::FIELD,
            "the messenger key",
        );
        sqlx::query("INSERT INTO lock_secrets (box, key, value) VALUES ('messenger', 'nsec', ?)")
            .bind(value.unwrap())
            .execute(db)
            .await
            .unwrap();
    }

    /// A key whose row gives way is kept whatever it holds then (review
    /// round 6, F5): the adoption gives it up when it holds nothing.
    #[tokio::test]
    async fn a_key_that_holds_nothing_is_given_up_by_the_adoption() {
        let (db, _dir) = pool().await;
        key_row(&db, "own", "1234").await;

        with_passwords(&db)
            .check_replaceable("theirs")
            .await
            .unwrap();
        with_passwords(&db)
            .keep_replaced_key(Some("theirs"))
            .await
            .unwrap();
        assert_eq!(load_replaced(&db).await.unwrap().len(), 1);
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "theirs", DEFAULT_SECRET).await;

        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(load_replaced(&db).await.unwrap().is_empty());
        assert_eq!(lock.closed_keys().await.unwrap(), 0);
        db.close().await;
    }

    /// Review round 6, F5: the decision to keep a key and the write of the
    /// row that replaces it are not one transaction. A value written under
    /// the key in between stays readable: the key was kept anyway.
    #[tokio::test]
    async fn a_value_written_between_the_keep_and_the_row_is_not_lost() {
        let (db, _dir) = pool().await;
        key_row(&db, "own", DEFAULT_SECRET).await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        // Sync decides on the key of the row; nothing is under it yet.
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        // The app writes under it before the row is written.
        lock.secret_box("messenger")
            .put("identity.pq", b"the secret")
            .await
            .unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "theirs", DEFAULT_SECRET).await;
        lock.refresh_after_sync().await;

        assert_eq!(
            lock.secret_box("messenger")
                .read("identity.pq")
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            b"the secret"
        );
        assert!(load_replaced(&db).await.unwrap().is_empty());
        db.close().await;
    }

    /// The lock reads no table of a module: what a module keeps under the key
    /// counts once the module tells the lock of it.
    #[tokio::test]
    async fn a_key_a_module_keeps_entries_under_is_kept() {
        let (db, _dir) = pool().await;
        let key = key_row(&db, "own", "1234").await;
        store_password(&db, &key, "own").await;

        let refused = with_passwords(&db)
            .check_replaceable("theirs")
            .await
            .unwrap_err();
        assert_eq!(refused.to_string(), ERR_JOIN_OWN_LOCK);
        with_passwords(&db)
            .keep_replaced_key(Some("theirs"))
            .await
            .unwrap();
        let kept = load_replaced(&db).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].open("1234").await.is_some());

        // Closed and holding the module's entries: the adoption keeps it.
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "theirs", DEFAULT_SECRET).await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        db.close().await;
    }

    /// Review round 6, F2: an unlock reads the row of the key `own` and
    /// derives its key for seconds; meanwhile sync keeps `own` and writes
    /// the row of `theirs`. The key the unlock opened is not taken for the
    /// key in use: its wrap stays on the list, memory follows the row, and
    /// the secret of the new row moves what `own` encrypted to its key.
    #[tokio::test]
    async fn a_row_that_comes_while_an_unlock_opens_the_key_keeps_the_wrap_of_the_old_one() {
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", "4821").await;
        store_secret(&db, &own).await;
        let lock = std::sync::Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();

        let pause = lock.pause(crate::testing::PAUSE_OPEN);
        let unlocking = {
            let lock = lock.clone();
            tokio::spawn(async move { lock.unlock("4821").await })
        };
        pause.reached.notified().await;
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        let theirs = key_row(&db, "theirs", "9999").await;
        lock.unpause(crate::testing::PAUSE_OPEN);
        pause.go.notify_one();
        assert!(unlocking.await.unwrap().is_err(), "4821 does not open the row now");
        let kept = load_replaced(&db).await.unwrap();
        assert_eq!(
            kept.iter().map(|k| k.vault_id.as_str()).collect::<Vec<_>>(),
            ["own"],
            "the wrap of the key the unlock opened stays"
        );
        assert_eq!(synced_lock(&db).await.unwrap(), SyncedLock::Unstated, "no lock written into the new row");

        assert!(lock.unlock("9999").await.unwrap());
        assert_eq!(lock.require_open().unwrap().1, "theirs");
        assert!(load_replaced(&db).await.unwrap().is_empty());
        let secret: String = sqlx::query_scalar(
            "SELECT value FROM lock_secrets WHERE box = 'messenger' AND key = 'nsec'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let aad = secrets::aad("messenger", "nsec");
        assert_eq!(
            decrypt_field(&theirs, &aad, secrets::FIELD, &secret).unwrap(),
            "the messenger key"
        );
        db.close().await;
    }

    /// Review round 6, F4: the lock of the share extension knows no module
    /// of the product. It opens the vault under the key of the row and
    /// moves nothing: the entries of a module under a replaced key and the
    /// key's wrap stay for the product, and a value of a box under that
    /// key reads as `Store` there. The product then moves both.
    #[tokio::test]
    async fn a_lock_without_adoption_leaves_a_replaced_key_to_the_product() {
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", DEFAULT_SECRET).await;
        store_password(&db, &own, "own").await;
        store_secret(&db, &own).await;
        with_passwords(&db)
            .keep_replaced_key(Some("theirs"))
            .await
            .unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "theirs", DEFAULT_SECRET).await;

        let extension = Lock::without_adoption(db.clone());
        extension.open_default().await.unwrap();
        assert_eq!(extension.require_open().unwrap().1, "theirs");
        assert_eq!(load_replaced(&db).await.unwrap().len(), 1);
        let under: String = sqlx::query_scalar("SELECT vault_id FROM passwords WHERE id = 'pw-1'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(under, "own");
        assert!(matches!(
            extension.secret_box("messenger").read("nsec").await,
            Err(crate::BoxFailure::Store(_))
        ));

        let app = with_passwords(&db);
        app.open_default().await.unwrap();
        assert!(load_replaced(&db).await.unwrap().is_empty());
        let under: String = sqlx::query_scalar("SELECT vault_id FROM passwords WHERE id = 'pw-1'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(under, "theirs");
        db.close().await;
    }

    /// Review round 7, M1: sync keeps the key of the row in its own
    /// transaction, then writes the incoming row in another. An adoption
    /// that runs in between (the row is still the key's own) must not take
    /// the kept wrap of the row's own key off the list: once the row of
    /// `theirs` is written, it is all that opens what `own` encrypted.
    #[tokio::test]
    async fn an_adoption_between_the_keep_and_the_row_keeps_the_wrap_of_the_rows_own_key() {
        let (db, _dir) = pool().await;
        key_row(&db, "own", "4821").await;
        let lock = Lock::new(db.clone());
        assert!(lock.unlock("4821").await.unwrap());
        lock.secret_box("messenger")
            .put("identity.pq", b"the secret")
            .await
            .unwrap();
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        // An adoption while the row is still `own`.
        lock.refresh_after_sync().await;
        assert_eq!(load_replaced(&db).await.unwrap().len(), 1, "the kept wrap of own stays");
        assert_eq!(lock.closed_keys().await.unwrap(), 0, "own is the key in use, not waiting");

        // The row of `theirs` is written; a fresh start opens it.
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "theirs", DEFAULT_SECRET).await;
        let restarted = Lock::new(db.clone());
        restarted.open_default().await.unwrap();
        assert_eq!(restarted.closed_keys().await.unwrap(), 1, "own waits for its PIN");
        assert_eq!(restarted.open_replaced_keys("4821").await.unwrap(), 0);
        assert_eq!(
            restarted
                .secret_box("messenger")
                .read("identity.pq")
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            b"the secret"
        );
        db.close().await;
    }

    /// Review round 7, m4: a replaced key given up because it holds
    /// nothing any more is no key the named secret opened: a wrong secret
    /// is still «Wrong password».
    #[tokio::test]
    async fn a_key_given_up_is_not_a_key_the_secret_opened() {
        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", "1111").await;
        store_password(&db, &a, "a").await;
        with_passwords(&db).keep_replaced_key(Some("b")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        let b = key_row(&db, "b", "2222").await;
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id) VALUES ('pw-b', ?, NULL, 'b')",
        )
        .bind(encrypt_field(&b, "pw-b", "password", "x").unwrap())
        .execute(&db)
        .await
        .unwrap();
        with_passwords(&db).keep_replaced_key(Some("c")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "c", DEFAULT_SECRET).await;

        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 2);
        // What `a` held is gone: nothing keeps `a` any more.
        sqlx::query("DELETE FROM passwords WHERE id = 'pw-1'")
            .execute(&db)
            .await
            .unwrap();
        let refused = lock.open_replaced_keys("9999").await.unwrap_err();
        assert_eq!(refused.to_string(), "Wrong password");
        assert_eq!(lock.closed_keys().await.unwrap(), 1, "a is given up, b waits");
        db.close().await;
    }

    #[tokio::test]
    async fn a_row_with_the_same_key_replaces_nothing() {
        let (db, _dir) = pool().await;
        let key = key_row(&db, "own", "1234").await;
        store_password(&db, &key, "own").await;

        with_passwords(&db).check_replaceable("own").await.unwrap();
        with_passwords(&db)
            .keep_replaced_key(Some("own"))
            .await
            .unwrap();

        assert!(load_replaced(&db).await.unwrap().is_empty());
        db.close().await;
    }

    #[tokio::test]
    async fn what_a_replaced_key_encrypted_moves_to_the_new_key() {
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", DEFAULT_SECRET).await;
        store_password(&db, &own, "own").await;
        store_secret(&db, &own).await;

        with_passwords(&db)
            .check_replaceable("theirs")
            .await
            .unwrap();
        with_passwords(&db)
            .keep_replaced_key(Some("theirs"))
            .await
            .unwrap();
        let kept = load_replaced(&db).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].open("1234").await.is_none());
        let reopened = kept[0]
            .open(DEFAULT_SECRET)
            .await
            .expect("the kept wrap opens");

        let theirs = SecretKey::random();
        // Not while the row is still the key's it would move from: what it
        // moved would be under a key no row has.
        assert_eq!(
            reencrypt(&db, &[PASSWORDS], &reopened, "own", &theirs, "theirs", true)
                .await
                .unwrap(),
            None
        );
        let still: String = sqlx::query_scalar("SELECT vault_id FROM passwords WHERE id = 'pw-1'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(still, "own");
        sqlx::query("UPDATE password_vault SET vault_id = 'theirs'")
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(
            reencrypt(&db, &[PASSWORDS], &reopened, "own", &theirs, "theirs", true)
                .await
                .unwrap(),
            Some(true)
        );

        let (vault_id, password, note): (String, String, String) = sqlx::query_as(
            "SELECT vault_id, password_enc, note_enc FROM passwords WHERE id = 'pw-1'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(vault_id, "theirs");
        assert_eq!(
            decrypt_field(&theirs, "pw-1", "password", &password).unwrap(),
            "hunter2"
        );
        assert_eq!(
            decrypt_field(&theirs, "pw-1", "note", &note).unwrap(),
            "the panel"
        );
        assert!(decrypt_field(&own, "pw-1", "password", &password).is_err());
        let secret: String = sqlx::query_scalar(
            "SELECT value FROM lock_secrets WHERE box = 'messenger' AND key = 'nsec'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let aad = secrets::aad("messenger", "nsec");
        assert_eq!(
            decrypt_field(&theirs, &aad, secrets::FIELD, &secret).unwrap(),
            "the messenger key"
        );

        db.close().await;
    }

    /// Review round 5, finding 2: an adoption that loaded the list, moved
    /// what it could and only then changes the list, while a synced row
    /// kept another key meanwhile: that key stays on the list (its wrap
    /// still opens), and only what the adoption moved goes.
    #[tokio::test]
    async fn a_key_kept_while_an_adoption_runs_stays_on_the_list() {
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", DEFAULT_SECRET).await;
        store_secret(&db, &own).await;
        let lock = std::sync::Arc::new(Lock::new(db.clone()));
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "theirs", DEFAULT_SECRET).await;

        let pause = lock.pause(crate::testing::PAUSE_ADOPT);
        let opening = {
            let lock = lock.clone();
            tokio::spawn(async move { lock.open_default().await })
        };
        pause.reached.notified().await;
        // A synced row of a third device comes meanwhile: the key in use is kept.
        lock.keep_replaced_key(Some("third")).await.unwrap();
        pause.go.notify_one();
        opening.await.unwrap().unwrap();

        let kept = load_replaced(&db).await.unwrap();
        assert_eq!(
            kept.iter().map(|k| k.vault_id.as_str()).collect::<Vec<_>>(),
            ["theirs"],
            "only what the adoption moved went"
        );
        assert!(kept[0].open(DEFAULT_SECRET).await.is_some());
        db.close().await;
    }

    #[tokio::test]
    async fn a_key_behind_a_lock_is_not_given_up_at_a_join_but_is_kept_when_replaced() {
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", "1234").await;
        store_secret(&db, &own).await;

        let refused = with_passwords(&db)
            .check_replaceable("theirs")
            .await
            .unwrap_err();
        assert_eq!(refused.to_string(), ERR_JOIN_OWN_LOCK);

        // A peer's row or tombstone asks nobody: the wrap stays for the secret that opens it.
        with_passwords(&db).keep_replaced_key(None).await.unwrap();
        let kept = load_replaced(&db).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].open(DEFAULT_SECRET).await.is_none());
        assert!(kept[0].open("1234").await.is_some());

        db.close().await;
    }

    #[tokio::test]
    async fn a_kept_key_opens_with_the_recovery_key_of_its_row() {
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", "1234").await;
        store_secret(&db, &own).await;
        let code = install_recovery(&db, &own, "own").await.unwrap();

        with_passwords(&db)
            .keep_replaced_key(Some("theirs"))
            .await
            .unwrap();
        let kept = load_replaced(&db).await.unwrap();
        assert!(kept[0].open_with_recovery(&code).await.is_some());
        assert!(kept[0]
            .open_with_recovery(&recovery::generate())
            .await
            .is_none());
        assert!(kept[0].open_with_recovery("1234").await.is_none());

        db.close().await;
    }

    #[tokio::test]
    async fn a_kept_key_whose_row_named_a_lock_is_not_tried_with_the_built_in_secret() {
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", "1234").await;
        store_secret(&db, &own).await;
        with_passwords(&db)
            .keep_replaced_key(Some("theirs"))
            .await
            .unwrap();
        assert!(!load_replaced(&db).await.unwrap()[0].behind_lock);

        let lock = LockMeta {
            hash: "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA".into(),
            kind: Some("pin".into()),
            hint: None,
        };
        store_lock_meta(&db, "own", Some(&lock)).await.unwrap();
        with_passwords(&db)
            .keep_replaced_key(Some("theirs"))
            .await
            .unwrap();
        let kept = load_replaced(&db).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].behind_lock);

        db.close().await;
    }

    /// Review round 8, item 2: the secret that opened a kept key is the
    /// right one even when the key keeps an entry it cannot move (a broken
    /// ciphertext): what it could move moves, the key stays for the rest,
    /// and the answer is no «Wrong password».
    #[tokio::test]
    async fn a_key_that_opened_but_left_an_entry_is_not_a_wrong_password() {
        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", "1111").await;
        store_password(&db, &a, "a").await;
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id)
             VALUES ('pw-broken', 'not a ciphertext', NULL, 'a')",
        )
        .execute(&db)
        .await
        .unwrap();
        with_passwords(&db).keep_replaced_key(Some("c")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "c", DEFAULT_SECRET).await;

        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        assert_eq!(lock.open_replaced_keys("1111").await.unwrap(), 1, "a stays for the broken entry");
        let under: String = sqlx::query_scalar("SELECT vault_id FROM passwords WHERE id = 'pw-1'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(under, "c", "what a could move moved");
        assert_eq!(
            lock.open_replaced_keys("9999").await.unwrap_err().to_string(),
            "Wrong password"
        );
        db.close().await;
    }

    /// Review round 8, item 3: the wrap of the row's own key kept by sync
    /// before a row it never wrote (the row stays the key's) follows every
    /// later wrap of the row: after a change of the PIN the old PIN opens
    /// nothing on the list either.
    #[tokio::test]
    async fn a_change_of_the_pin_reaches_the_kept_wrap_of_the_rows_own_key() {
        let (db, _dir) = pool().await;
        key_row(&db, "own", "4821").await;
        let lock = Lock::new(db.clone());
        assert!(lock.unlock("4821").await.unwrap());
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        assert!(load_replaced(&db).await.unwrap()[0].open("4821").await.is_some());

        lock.set(Some("5555".into()), Some("4821".into()), Some("pin".into()), None)
            .await
            .unwrap();
        let kept = load_replaced(&db).await.unwrap();
        assert_eq!(kept.len(), 1, "still kept for the row that may come");
        assert!(kept[0].open("4821").await.is_none(), "the old PIN opens nothing");
        assert!(kept[0].open("5555").await.is_some());
        let row = load_row(&db).await.unwrap().unwrap();
        assert_eq!(kept[0].recovery_wrapped_key, row.recovery_wrapped_key);
        assert!(kept[0].behind_lock);
        db.close().await;
    }

    /// Review round 8, item 4: a closed vault counts the waiting keys as
    /// `closed_keys` does: the kept wrap of the row's own key waits for
    /// nothing.
    #[tokio::test]
    async fn a_closed_vault_does_not_count_the_rows_own_key_as_closed() {
        let (db, _dir) = pool().await;
        key_row(&db, "own", "4821").await;
        let lock = Lock::new(db.clone());
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        assert!(lock.require_open().is_err(), "closed");
        assert_eq!(lock.closed_keys().await.unwrap(), 0);
        let done = lock
            .adopt_replaced_keys(Offer::Unlock(DEFAULT_SECRET))
            .await
            .unwrap();
        assert_eq!(done.closed, 0);
        db.close().await;
    }

    /// Review round 9, F1: a key the named secret did not open — one held
    /// in memory or opened with the built-in secret — is no proof the
    /// secret was right. A stuck key behind no lock and a key behind a PIN:
    /// a wrong PIN is «Wrong password» and counts as a failure.
    #[tokio::test]
    async fn a_key_opened_without_the_secret_does_not_make_a_wrong_pin_right() {
        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", DEFAULT_SECRET).await;
        store_password(&db, &a, "a").await;
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id)
             VALUES ('pw-broken', 'not a ciphertext', NULL, 'a')",
        )
        .execute(&db)
        .await
        .unwrap();
        with_passwords(&db).keep_replaced_key(Some("b")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        let b = key_row(&db, "b", "2222").await;
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id) VALUES ('pw-b', ?, NULL, 'b')",
        )
        .bind(encrypt_field(&b, "pw-b", "password", "x").unwrap())
        .execute(&db)
        .await
        .unwrap();
        with_passwords(&db).keep_replaced_key(Some("c")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "c", DEFAULT_SECRET).await;

        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 2, "a stuck, b waits");
        let refused = lock.open_replaced_keys("9999").await.unwrap_err();
        assert_eq!(refused.to_string(), "Wrong password");
        assert_eq!(lock.failures(Scope::Replaced).await, 1, "the wrong PIN counts");
        assert_eq!(lock.open_replaced_keys("2222").await.unwrap(), 1, "a stays stuck");
        db.close().await;
    }

    /// Pq-plan §11, row 113: the PIN this device had before a synced row
    /// replaced its key is guessed at through `open_replaced_keys`. Each
    /// wrong one is counted in the data file, apart from the wrong secrets
    /// of the lock; after the third the next is not looked at before its
    /// wait is over — the right one neither — and the wait grows. No
    /// unlock forgives the count and no restart does: only the secret that
    /// opens a replaced key. The lock itself is not held up by it.
    #[tokio::test]
    async fn wrong_secrets_for_the_replaced_keys_cost_a_wait_no_unlock_forgives() {
        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", "1111").await;
        let behind = LockMeta {
            hash: crate::hash_password("1111").unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        store_lock_meta(&db, "a", Some(&behind)).await.unwrap();
        store_secret(&db, &a).await;
        with_passwords(&db)
            .keep_replaced_key(Some("b"))
            .await
            .unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "b", DEFAULT_SECRET).await;

        let (now, time) = crate::testing::clock(10_000);
        let lock = with_passwords(&db).with_clock(time.clone());
        lock.open_default().await.unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        for _ in 0..3 {
            assert_eq!(
                lock.open_replaced_keys("0000").await.unwrap_err(),
                Error::other(crate::ERR_WRONG)
            );
        }
        assert_eq!(lock.failures(Scope::Replaced).await, 3);
        assert_eq!(
            lock.open_replaced_keys("1111").await.unwrap_err(),
            Error::Wait(1)
        );
        assert_eq!(
            lock.closed_keys().await.unwrap(),
            1,
            "the right PIN was not looked at"
        );

        // A lock is set and opened: its own count is clean, the other stays.
        lock.set(Some("2222".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        lock.lock();
        assert!(lock.unlock("2222").await.unwrap());
        lock.verify("2222").await.unwrap();
        assert_eq!(lock.failures(Scope::Lock).await, 0);
        assert_eq!(
            lock.failures(Scope::Replaced).await,
            3,
            "an unlock forgives no guess at the earlier PIN"
        );
        assert_eq!(
            lock.open_replaced_keys("1111").await.unwrap_err(),
            Error::Wait(1)
        );
        drop(lock);

        // A restart forgives nothing either; the wait runs by the clock.
        let restarted = with_passwords(&db).with_clock(time);
        restarted.open_default().await.unwrap();
        assert!(restarted.unlock("2222").await.unwrap());
        assert_eq!(
            restarted.open_replaced_keys("1111").await.unwrap_err(),
            Error::Wait(1)
        );
        now.store(10_001, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            restarted.open_replaced_keys("0000").await.unwrap_err(),
            Error::other(crate::ERR_WRONG)
        );
        assert_eq!(
            restarted.open_replaced_keys("1111").await.unwrap_err(),
            Error::Wait(5)
        );
        now.store(10_006, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(restarted.open_replaced_keys("1111").await.unwrap(), 0);
        assert_eq!(
            restarted.failures(Scope::Replaced).await,
            0,
            "the right PIN forgives them"
        );
        let (key, _) = restarted.require_open().unwrap();
        let moved: String = sqlx::query_scalar("SELECT value FROM lock_secrets WHERE key = 'nsec'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(
            decrypt_field(
                &key,
                &secrets::aad("messenger", "nsec"),
                secrets::FIELD,
                &moved
            )
            .unwrap(),
            "the messenger key",
            "moved to the key in use"
        );
        db.close().await;
    }

    /// The row of `a`, behind the PIN `1111`, gives way to the row of `b`,
    /// behind the PIN `2222`, as sync does it; what `fill` put under `a`
    /// stays there. Returns the key of `a`.
    async fn replaced_behind_pins(db: &Pool<Sqlite>) -> SecretKey {
        let pin = |secret: &str| LockMeta {
            hash: crate::hash_password(secret).unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        let a = key_row(db, "a", "1111").await;
        store_lock_meta(db, "a", Some(&pin("1111"))).await.unwrap();
        with_passwords(db)
            .keep_replaced_key(Some("b"))
            .await
            .unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(db)
            .await
            .unwrap();
        key_row(db, "b", "2222").await;
        store_lock_meta(db, "b", Some(&pin("2222"))).await.unwrap();
        a
    }

    /// As the `clear` of pass: every entry but those under the key the
    /// row has now (a reset carried them there).
    fn clear_passwords(conn: &mut SqliteConnection) -> crate::ResetFuture<'_> {
        Box::pin(async move {
            let kept = key_id_in(&mut *conn).await?.unwrap_or_default();
            sqlx::query("DELETE FROM passwords WHERE vault_id IS NOT ?")
                .bind(kept)
                .execute(conn)
                .await
                .map(|_| ())
                .map_err(Error::db)
        })
    }

    async fn passwords(db: &Pool<Sqlite>) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM passwords")
            .fetch_one(db)
            .await
            .unwrap()
    }

    /// Review of pq/lock-rescue, B1 (a), at the seam of the box: a value
    /// under a replaced key that waits does not read, and the same value
    /// written again (the key of the account from the person's own backup,
    /// `IdentityService::take` of the messenger) goes under the key the
    /// vault has open and reads at once. The write drops nothing: the key
    /// that waits stays on the list for whatever else it holds.
    #[tokio::test]
    async fn a_value_written_again_over_one_that_waits_reads_under_the_open_key() {
        let (db, _dir) = pool().await;
        let a = replaced_behind_pins(&db).await;
        store_secret(&db, &a).await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("2222").await.unwrap());
        let messenger = lock.secret_box("messenger");
        assert!(matches!(
            messenger.read("nsec").await,
            Err(crate::BoxFailure::Store(_))
        ));
        assert!(lock.status().await.secrets_unread);

        messenger
            .put("nsec", b"the key, from its backup")
            .await
            .unwrap();
        assert_eq!(
            messenger.read("nsec").await.unwrap().unwrap().as_slice(),
            b"the key, from its backup"
        );
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        assert_eq!(load_replaced(&db).await.unwrap().len(), 1);
        assert!(
            !lock.status().await.secrets_unread,
            "no value of a box is unread any more"
        );
        db.close().await;
    }

    /// Review of pq/lock-rescue, M2: a reset empties the tables of the
    /// modules through `clear`. In a mismatch (the one vault a reset is
    /// for, 2026-12-09), an entry of a module under a replaced key that
    /// waits (the boxes are empty: nothing of them is unread) would go
    /// unread with it: the reset is refused, the status says so, and the
    /// entry stays. Once the person gave that key up with the word, the
    /// reset runs and the entry goes with the rows of the caller.
    #[tokio::test]
    async fn a_reset_is_refused_while_a_replaced_key_that_waits_holds_an_entry_of_a_module() {
        let (db, _dir) = pool().await;
        let a = replaced_behind_pins(&db).await;
        store_password(&db, &a, "a").await;
        crate::testing::wrap_nothing_opens(&db).await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("2222").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        assert!(lock.status().await.secrets_unread);

        assert_eq!(
            lock.reset("2222", false, clear_passwords).await.unwrap_err(),
            Error::SecretsUnread
        );
        assert_eq!(passwords(&db).await, 1, "the entry nobody read stays");
        assert_eq!(lock.closed_keys().await.unwrap(), 1);

        lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false)
            .await
            .unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 0);
        assert_eq!(passwords(&db).await, 1, "the entry is the vault's");
        assert!(!lock.status().await.secrets_unread);
        lock.reset("2222", false, clear_passwords).await.unwrap();
        assert_eq!(passwords(&db).await, 0);
        assert_eq!(lock.status().await.vault, "ok");
        db.close().await;
    }

    /// Review of pq/lock-rescue, B1 (b): the PIN this device had is
    /// forgotten and no recovery key opens the replaced key — the reset
    /// and the removal of the messenger's identity refuse, and nothing
    /// else led out. The person gives the replaced keys up, with the word
    /// typed: the kept wraps go and the values only they could open; what
    /// the key of the row reads stays, the entry of the module stays for
    /// the vault. Not behind a closed lock, not without the word, not when
    /// nothing waits. After it nothing is unread, and the vault the lock
    /// opens is still not reset (2026-12-09): the entry stays.
    #[tokio::test]
    async fn the_replaced_keys_nobody_opens_are_given_up_on_the_word_of_the_person() {
        let (db, _dir) = pool().await;
        let a = replaced_behind_pins(&db).await;
        store_secret(&db, &a).await;
        store_password(&db, &a, "a").await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("2222").await.unwrap());
        let messenger = lock.secret_box("messenger");
        messenger.put("made-since", b"readable").await.unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        assert!(lock.status().await.secrets_unread);
        assert!(lock.open_replaced_keys("0000").await.is_err());
        assert_eq!(lock.failures(Scope::Replaced).await, 1);

        let stored = || async {
            sqlx::query_scalar::<_, String>("SELECT key FROM lock_secrets ORDER BY key")
                .fetch_all(&db)
                .await
                .unwrap()
        };
        assert_eq!(
            lock.give_up_unread("delete", Some("2222"), false)
                .await
                .unwrap_err(),
            Error::other(ERR_NOT_CONFIRMED)
        );
        lock.lock();
        assert!(
            lock.status().await.secrets_unread,
            "a key waits behind the closed lock too"
        );
        assert_eq!(
            lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false)
                .await
                .unwrap_err(),
            Error::VaultLocked
        );
        assert_eq!(stored().await, ["made-since", "nsec"]);
        assert_eq!(load_replaced(&db).await.unwrap().len(), 1);

        assert!(lock.unlock("2222").await.unwrap());
        // Review round 3, m1: a lock is on — an open session and the word
        // are not enough. Without the secret of the lock nothing goes; a
        // wrong one is a wrong one of the lock, counted as an unlock's.
        for secret in [None, Some("")] {
            assert_eq!(
                lock.give_up_unread(GIVE_UP_WORD, secret, false)
                    .await
                    .unwrap_err(),
                Error::other(crate::ERR_WRONG)
            );
        }
        assert_eq!(lock.failures(Scope::Lock).await, 0, "none was given");
        assert_eq!(
            lock.give_up_unread(GIVE_UP_WORD, Some("0000"), false)
                .await
                .unwrap_err(),
            Error::other(crate::ERR_WRONG)
        );
        assert_eq!(lock.failures(Scope::Lock).await, 1);
        assert_eq!(stored().await, ["made-since", "nsec"]);
        assert_eq!(load_replaced(&db).await.unwrap().len(), 1);

        let mut events = lock.subscribe();
        lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false)
            .await
            .unwrap();
        assert_eq!(lock.failures(Scope::Lock).await, 0);
        assert_eq!(events.try_recv().unwrap(), Event::Changed);
        assert!(load_replaced(&db).await.unwrap().is_empty());
        assert_eq!(lock.closed_keys().await.unwrap(), 0);
        assert_eq!(stored().await, ["made-since"]);
        assert_eq!(
            messenger
                .read("made-since")
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            b"readable"
        );
        assert!(
            messenger.read("nsec").await.unwrap().is_none(),
            "missing, not unreadable"
        );
        assert_eq!(
            passwords(&db).await,
            1,
            "the entry of the module is the vault's"
        );
        assert!(!lock.status().await.secrets_unread);
        assert_eq!(lock.failures(Scope::Replaced).await, 0);

        assert_eq!(
            lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false)
                .await
                .unwrap_err(),
            Error::other(ERR_NOTHING_WAITS)
        );
        assert_eq!(
            lock.reset("2222", false, clear_passwords).await.unwrap_err(),
            Error::other(ERR_NOT_MISMATCH)
        );
        assert_eq!(passwords(&db).await, 1);
        assert_eq!(stored().await, ["made-since"]);
        db.close().await;
    }

    /// A value of the box `messenger` under `key`, as the box writes it.
    async fn store_value(db: &Pool<Sqlite>, key: &SecretKey, name: &str, text: &str) {
        use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
        let value = encrypt_field(
            key,
            &secrets::aad("messenger", name),
            secrets::FIELD,
            &B64.encode(text),
        );
        sqlx::query("INSERT INTO lock_secrets (box, key, value) VALUES ('messenger', ?, ?)")
            .bind(name)
            .bind(value.unwrap())
            .execute(db)
            .await
            .unwrap();
    }

    async fn read_value(lock: &Lock, name: &str) -> Option<Vec<u8>> {
        let value = lock.secret_box("messenger").read(name).await.unwrap();
        value.map(|v| v.as_slice().to_vec())
    }

    async fn stored_names(db: &Pool<Sqlite>) -> Vec<String> {
        sqlx::query_scalar("SELECT key FROM lock_secrets ORDER BY key")
            .fetch_all(db)
            .await
            .unwrap()
    }

    /// Review round 3, B1: a mismatch in memory does not say the key of
    /// the row cannot be opened. Sync brings a row of the same lock under
    /// another wrap (another salt): the key-encryption key of the session
    /// does not unwrap it (`follow_row`), the vault reads as a mismatch —
    /// and the PIN opens the row. Giving up there takes the secret of the
    /// lock, tries it on the wrap of the row itself, and gives nothing up:
    /// the value under the key of the row stays, the value under the key
    /// this session held moves to it.
    #[tokio::test]
    async fn a_mismatch_the_secret_of_the_lock_opens_gives_nothing_up() {
        let (db, _dir) = pool().await;
        let pin = LockMeta {
            hash: crate::hash_password("1111").unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        let a = key_row(&db, "a", "1111").await;
        store_lock_meta(&db, "a", Some(&pin)).await.unwrap();
        store_value(&db, &a, "nsec", "the messenger key").await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("1111").await.unwrap());
        assert_eq!(lock.status().await.vault, "ok");

        lock.keep_replaced_key(Some("b")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        let b = key_row(&db, "b", "1111").await;
        store_lock_meta(&db, "b", Some(&pin)).await.unwrap();
        store_value(&db, &b, "made-there", "under the key of the row").await;
        lock.follow_synced_row().await;
        let status = lock.status().await;
        assert_eq!(status.vault, "mismatch");
        assert!(!status.locked);
        assert!(status.secrets_unread);

        lock.give_up_unread(GIVE_UP_WORD, Some("1111"), false)
            .await
            .unwrap();
        assert_eq!(lock.status().await.vault, "ok");
        assert_eq!(stored_names(&db).await, ["made-there", "nsec"]);
        assert_eq!(
            read_value(&lock, "made-there").await.unwrap(),
            b"under the key of the row"
        );
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        assert!(!lock.status().await.secrets_unread);
        assert_eq!(lock.closed_keys().await.unwrap(), 0);
        db.close().await;
    }

    /// Review round 3, B1, the other way into a mismatch: the session
    /// staged a key for a data file without a row, a row came (another
    /// device, no lock, its own salt), and the first use of the key
    /// (`adopt_existing`) tried the staged key-encryption key on it. The
    /// built-in secret opens that row: nothing is given up.
    #[tokio::test]
    async fn a_mismatch_of_a_staged_key_the_built_in_secret_opens_gives_nothing_up() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let theirs = key_row(&db, "theirs", DEFAULT_SECRET).await;
        store_lock_meta(&db, "theirs", None).await.unwrap();
        store_value(&db, &theirs, "nsec", "the messenger key").await;
        assert!(matches!(lock.ensure_key().await, Err(Error::VaultMismatch)));
        assert_eq!(lock.status().await.vault, "mismatch");

        lock.give_up_unread(GIVE_UP_WORD, None, false)
            .await
            .unwrap();
        assert_eq!(lock.status().await.vault, "ok");
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        db.close().await;
    }

    /// Review round 3, B1: a key row this build does not read — another
    /// `crypto_version`, key-derivation parameters over its maxima — is a
    /// row of a newer app, and reads as a mismatch here. Nothing is given
    /// up on it, whatever the word and the secret: the answer is its own
    /// error (update the app), no secret is counted as wrong, nothing is
    /// touched. The same for a replaced key kept with such parameters.
    /// (Round 5: a salt that does not decode and parameters that are none
    /// are damage, not a newer app — the test below.)
    #[tokio::test]
    async fn a_row_of_a_newer_app_is_not_given_up() {
        for change in [
            "UPDATE password_vault SET crypto_version = 2",
            "UPDATE password_vault SET kdf_memory = 2000000000",
            "UPDATE password_vault SET kdf_iterations = 17",
            "UPDATE password_vault SET kdf_parallelism = 9",
        ] {
            let (db, _dir) = pool().await;
            let a = replaced_behind_pins(&db).await;
            store_secret(&db, &a).await;
            sqlx::query(change).execute(&db).await.unwrap();
            let lock = with_passwords(&db);
            lock.open_default().await.unwrap();
            assert!(lock.unlock("2222").await.unwrap(), "{change}");
            assert_eq!(lock.status().await.vault, "mismatch", "{change}");

            for secret in [Some("2222"), Some("0000"), None] {
                assert_eq!(
                    lock.give_up_unread(GIVE_UP_WORD, secret, false)
                        .await
                        .unwrap_err(),
                    Error::RowUnsupported,
                    "{change}"
                );
            }
            // Review round 4, m5: a reset neither, and the status says
            // so before anything is tried.
            assert_eq!(
                lock.reset("2222", false, clear_passwords).await.unwrap_err(),
                Error::RowUnsupported,
                "{change}"
            );
            assert!(lock.status().await.unsupported, "{change}");
            assert_eq!(lock.failures(Scope::Lock).await, 0, "{change}");
            assert_eq!(stored_names(&db).await, ["nsec"], "{change}");
            assert_eq!(load_replaced(&db).await.unwrap().len(), 1, "{change}");
            db.close().await;
        }

        // A replaced key kept of a row of a newer app (review round 4, m3:
        // one rule — the version, the parameters over the maxima), and a
        // list that is JSON of another shape.
        for change in [
            "kdf_memory",
            "crypto_version",
            "another shape",
            "an entry of another shape",
        ] {
            let (db, _dir) = pool().await;
            let a = replaced_behind_pins(&db).await;
            store_secret(&db, &a).await;
            let lock = with_passwords(&db);
            lock.open_default().await.unwrap();
            assert!(lock.unlock("2222").await.unwrap());
            assert!(!lock.status().await.unsupported);
            let json = read_setting(&db, REPLACED_KEYS).await.unwrap().unwrap();
            let mut list: serde_json::Value = serde_json::from_str(&json).unwrap();
            match change {
                "kdf_memory" => list[0]["kdf_memory"] = 2_000_000_000i64.into(),
                "crypto_version" => list[0]["crypto_version"] = 2.into(),
                "another shape" => list = serde_json::json!({ "keys": list }),
                _ => list[0]["vault_id"] = 7.into(),
            }
            write_setting(&db, REPLACED_KEYS, &list.to_string())
                .await
                .unwrap();
            assert_eq!(
                lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false)
                    .await
                    .unwrap_err(),
                Error::RowUnsupported,
                "{change}"
            );
            assert_eq!(
                lock.reset("2222", false, clear_passwords).await.unwrap_err(),
                Error::RowUnsupported,
                "{change}"
            );
            assert!(lock.status().await.unsupported, "{change}");
            // Before the secret, whatever the key waits for: a wrong one
            // is not counted against a vault this build does not read.
            assert_eq!(
                lock.give_up_unread(GIVE_UP_WORD, Some("0000"), false)
                    .await
                    .unwrap_err(),
                Error::RowUnsupported,
                "{change}"
            );
            assert_eq!(lock.failures(Scope::Lock).await, 0, "{change}");
            assert_eq!(stored_names(&db).await, ["nsec"], "{change}");
            assert!(
                read_setting(&db, REPLACED_KEYS).await.unwrap().is_some(),
                "{change}"
            );
            db.close().await;
        }
    }

    /// Review round 4, m3: a value of the boxes in an envelope later than
    /// this build's is a newer app's. It is not «a value no key reads»:
    /// giving up leaves it where a value of this build's envelope that
    /// nothing reads goes, a reset is refused, the status says so.
    #[tokio::test]
    async fn a_value_in_a_later_envelope_is_never_given_up() {
        let (db, _dir) = pool().await;
        let a = replaced_behind_pins(&db).await;
        store_secret(&db, &a).await;
        sqlx::query(
            "INSERT INTO lock_secrets (box, key, value) VALUES ('messenger', 'later', 'v2:AAAA')",
        )
        .execute(&db)
        .await
        .unwrap();
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("2222").await.unwrap());
        assert!(lock.status().await.unsupported);

        lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false)
            .await
            .unwrap();
        assert_eq!(stored_names(&db).await, ["later"]);
        assert_eq!(
            lock.reset("2222", false, clear_passwords).await.unwrap_err(),
            Error::RowUnsupported
        );
        assert_eq!(stored_names(&db).await, ["later"]);
        db.close().await;
    }

    /// Review round 4, m3: a list of replaced keys that is not JSON any
    /// more (cut short) is given up — but for its entries that still read:
    /// they are tried with what is at hand, and one that opens keeps what
    /// it reads and moves it.
    #[tokio::test]
    async fn the_entries_of_a_damaged_list_that_still_read_are_tried() {
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", DEFAULT_SECRET).await;
        store_lock_meta(&db, "own", None).await.unwrap();
        store_value(&db, &own, "nsec", "the messenger key").await;
        with_passwords(&db)
            .keep_replaced_key(Some("theirs"))
            .await
            .unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "theirs", DEFAULT_SECRET).await;
        store_lock_meta(&db, "theirs", None).await.unwrap();
        let json = read_setting(&db, REPLACED_KEYS).await.unwrap().unwrap();
        let cut = format!(
            "{},{{\"vault_id\":\"gone\",\"kdf_sa",
            json.trim_end_matches(']')
        );
        write_setting(&db, REPLACED_KEYS, &cut).await.unwrap();

        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(
            lock.secrets_unread().await.is_err(),
            "the list does not read"
        );
        assert!(
            !lock.status().await.unsupported,
            "damaged, not a newer app's"
        );

        lock.give_up_unread(GIVE_UP_WORD, None, false)
            .await
            .unwrap();
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        assert!(read_setting(&db, REPLACED_KEYS).await.unwrap().is_none());
        assert!(!lock.status().await.secrets_unread);
        db.close().await;
    }

    /// Review round 4, M1: a replaced key at hand moved its box values and
    /// stays kept for an entry of a module its own key does not read. The
    /// judgement calls that unread (a reset is refused), and the key
    /// opens, so nothing «waited»: no way out. Giving up now counts such a
    /// key gone once the pass ran to its end — what is left under it no
    /// key reads. The lock opens the vault: it is not reset, before the
    /// give-up or after it (2026-12-09), and the entry stays.
    #[tokio::test]
    async fn a_key_at_hand_kept_for_an_entry_nothing_reads_is_given_up() {
        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", DEFAULT_SECRET).await;
        store_lock_meta(&db, "a", None).await.unwrap();
        store_value(&db, &a, "nsec", "the messenger key").await;
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id)
             VALUES ('pw-broken', 'not a ciphertext', NULL, 'a')",
        )
        .execute(&db)
        .await
        .unwrap();
        with_passwords(&db)
            .keep_replaced_key(Some("c"))
            .await
            .unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "c", DEFAULT_SECRET).await;
        store_lock_meta(&db, "c", None).await.unwrap();

        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        lock.set(Some("2468".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        assert_eq!(
            lock.closed_keys().await.unwrap(),
            1,
            "a stays for the stuck entry"
        );
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        assert!(lock.status().await.secrets_unread);
        assert_eq!(
            lock.reset("2468", false, clear_passwords).await.unwrap_err(),
            Error::other(ERR_NOT_MISMATCH)
        );

        lock.give_up_unread(GIVE_UP_WORD, Some("2468"), false)
            .await
            .unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 0);
        assert_eq!(stored_names(&db).await, ["nsec"], "what a key reads stays");
        assert_eq!(passwords(&db).await, 1, "the entry is the vault's");
        assert!(!lock.status().await.secrets_unread);
        assert_eq!(
            lock.reset("2468", false, clear_passwords).await.unwrap_err(),
            Error::other(ERR_NOT_MISMATCH)
        );
        assert_eq!(passwords(&db).await, 1);
        assert_eq!(stored_names(&db).await, ["nsec"]);
        db.close().await;
    }

    /// Review round 5, 4: a wrap of this version whose salt does not
    /// decode, or whose parameters are none, is damage — a key nothing
    /// opens, as before round 4 — not a newer app's. The status does not
    /// say «update the app», giving up goes and forgets it with what only
    /// it read, and the reset of the mismatch passes after it: no dead
    /// end. The key row and a replaced key alike; behind a damaged
    /// replaced key the lock opens the vault, which needs no reset and
    /// gets none (2026-12-09).
    #[tokio::test]
    async fn a_damaged_wrap_of_this_version_is_a_key_nothing_opens_not_a_newer_app() {
        for change in [
            "UPDATE password_vault SET kdf_salt = 'no salt'",
            "UPDATE password_vault SET kdf_iterations = 0",
            "UPDATE password_vault SET kdf_memory = -1",
            "the kept key",
        ] {
            let (db, _dir) = pool().await;
            let a = replaced_behind_pins(&db).await;
            store_secret(&db, &a).await;
            let lock = with_passwords(&db);
            lock.open_default().await.unwrap();
            if change == "the kept key" {
                let json = read_setting(&db, REPLACED_KEYS).await.unwrap().unwrap();
                let mut list: serde_json::Value = serde_json::from_str(&json).unwrap();
                list[0]["kdf_salt"] = "no salt".into();
                write_setting(&db, REPLACED_KEYS, &list.to_string())
                    .await
                    .unwrap();
            } else {
                sqlx::query(change).execute(&db).await.unwrap();
            }
            assert!(lock.unlock("2222").await.unwrap(), "{change}");
            let status = lock.status().await;
            assert!(!status.unsupported, "{change}");
            assert!(status.secrets_unread, "{change}");
            let label = if change == "the kept key" {
                "ok"
            } else {
                "mismatch"
            };
            assert_eq!(status.vault, label, "{change}");
            // The earlier PIN opens nothing of a damaged wrap.
            if change == "the kept key" {
                assert!(lock.open_replaced_keys("1111").await.is_err(), "{change}");
            }

            lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false)
                .await
                .unwrap_or_else(|e| panic!("{change}: {e}"));
            assert!(stored_names(&db).await.is_empty(), "{change}");
            assert!(
                read_setting(&db, REPLACED_KEYS).await.unwrap().is_none(),
                "{change}"
            );
            assert!(!lock.status().await.secrets_unread, "{change}");
            let reset = lock.reset("2222", false, clear_passwords).await;
            if change == "the kept key" {
                assert_eq!(reset.unwrap_err(), Error::other(ERR_NOT_MISMATCH));
            } else {
                reset.unwrap_or_else(|e| panic!("{change}: {e}"));
            }
            assert_eq!(lock.status().await.vault, "ok", "{change}");
            db.close().await;
        }
    }

    /// A row of `a` behind the PIN `1111` with a password under it, whose
    /// wrap gave way to another one of the same key (sync: the same vault
    /// id under a secret this device does not have) while the list keeps
    /// the earlier wrap of it, which the PIN opens: a true mismatch with
    /// the key of the row at hand another way. Returns the key of `a`.
    async fn a_mismatch_with_the_own_key_at_hand(db: &Pool<Sqlite>) -> SecretKey {
        let pin = LockMeta {
            hash: crate::hash_password("1111").unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        let a = key_row(db, "a", "1111").await;
        store_lock_meta(db, "a", Some(&pin)).await.unwrap();
        store_password(db, &a, "a").await;
        with_passwords(db)
            .keep_replaced_key(Some("another"))
            .await
            .unwrap();
        sqlx::query("UPDATE password_vault SET kdf_salt = ?")
            .bind(B64.encode([7u8; 16]))
            .execute(db)
            .await
            .unwrap();
        a
    }

    /// Where the password `pw-1` stands and what its ciphertext is.
    async fn password_row(db: &Pool<Sqlite>) -> (String, String) {
        sqlx::query_as("SELECT vault_id, password_enc FROM passwords WHERE id = 'pw-1'")
            .fetch_one(db)
            .await
            .unwrap()
    }

    /// Review round 5, 1: a true mismatch with the key of the row at hand
    /// another way and no value in any box (a data file of Pass alone).
    /// Nothing is «unread», so the reset carried nothing — and its `clear`
    /// removed every entry, though a key at hand read them. The keys at
    /// hand are gathered whatever the boxes hold: the entry is under the
    /// new key after the reset and opens. The status says beforehand that
    /// the reset carries.
    #[tokio::test]
    async fn a_reset_in_a_mismatch_carries_the_entries_also_when_no_box_holds_a_value() {
        let (db, _dir) = pool().await;
        a_mismatch_with_the_own_key_at_hand(&db).await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("1111").await.unwrap());
        let status = lock.status().await;
        assert_eq!(status.vault, "mismatch");
        assert!(!status.secrets_unread, "no value, no key that waits");
        assert!(
            status.reset_carries,
            "the unlock held the key its secret opens"
        );
        assert!(stored_names(&db).await.is_empty());

        lock.reset("1111", false, clear_passwords).await.unwrap();
        let status = lock.status().await;
        assert_eq!(status.vault, "ok");
        assert!(!status.reset_carries);
        let (key, vault_id) = lock.require_open().unwrap();
        assert_ne!(vault_id, "a");
        let (under, stored) = password_row(&db).await;
        assert_eq!(under, vault_id, "the entry moved to the new key");
        assert_eq!(
            decrypt_field(&key, "pw-1", "password", &stored).unwrap(),
            "hunter2"
        );
        db.close().await;
    }

    /// Review round 5, 2: a true mismatch with the key of the row at hand
    /// another way, no other replaced key, and one value no key reads.
    /// Giving up said «nothing waits» (the key of the row is known) and
    /// the reset refused the value: no way out. Giving up now removes the
    /// value nothing at hand reads — and only that — and the reset then
    /// carries the rest.
    #[tokio::test]
    async fn in_a_mismatch_a_value_no_key_reads_is_given_up_though_the_key_of_the_row_is_at_hand() {
        let (db, _dir) = pool().await;
        let a = a_mismatch_with_the_own_key_at_hand(&db).await;
        store_value(&db, &a, "nsec", "the messenger key").await;
        store_value(&db, &SecretKey::random(), "stray", "nobody has this key").await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("1111").await.unwrap());
        let status = lock.status().await;
        assert_eq!(status.vault, "mismatch");
        assert!(status.secrets_unread);
        assert!(!status.reset_carries, "a value no key at hand reads");
        assert_eq!(
            lock.reset("1111", false, clear_passwords).await.unwrap_err(),
            Error::SecretsUnread
        );

        lock.give_up_unread(GIVE_UP_WORD, Some("1111"), false)
            .await
            .unwrap();
        assert_eq!(stored_names(&db).await, ["nsec"]);
        assert_eq!(passwords(&db).await, 1);
        assert_eq!(
            lock.give_up_unread(GIVE_UP_WORD, Some("1111"), false)
                .await
                .unwrap_err(),
            Error::other(ERR_NOTHING_WAITS)
        );
        assert!(lock.status().await.reset_carries);

        lock.reset("1111", false, clear_passwords).await.unwrap();
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        let (key, vault_id) = lock.require_open().unwrap();
        let (under, stored) = password_row(&db).await;
        assert_eq!(under, vault_id);
        assert_eq!(
            decrypt_field(&key, "pw-1", "password", &stored).unwrap(),
            "hunter2"
        );
        db.close().await;
    }

    /// Review round 5, 5: a mismatch in memory that is none — the row
    /// names a lock and is wrapped by the built-in secret, or it came by
    /// sync under another salt of the same PIN. A reset there took the
    /// key of the row for one at hand and emptied the boxes it read. It
    /// opens the vault instead, as an unlock would, and is refused with
    /// its own error: nothing is removed. Asked again, it is refused as
    /// the reset of a vault the lock opens (2026-12-09): nothing goes.
    #[tokio::test]
    async fn a_reset_of_a_mismatch_the_secret_opens_after_all_opens_the_vault_and_removes_nothing()
    {
        let pin = LockMeta {
            hash: crate::hash_password("4821").unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        for wrapped_by in [DEFAULT_SECRET, "4821"] {
            let (db, _dir) = pool().await;
            let lock = with_passwords(&db);
            let theirs = if wrapped_by == DEFAULT_SECRET {
                let theirs = key_row(&db, "theirs", DEFAULT_SECRET).await;
                store_lock_meta(&db, "theirs", Some(&pin)).await.unwrap();
                lock.open_default().await.unwrap();
                assert!(lock.unlock("4821").await.unwrap());
                theirs
            } else {
                // Open under one row; the row of another device with the
                // same PIN and its own salt takes its place.
                key_row(&db, "mine", "4821").await;
                store_lock_meta(&db, "mine", Some(&pin)).await.unwrap();
                lock.open_default().await.unwrap();
                assert!(lock.unlock("4821").await.unwrap());
                sqlx::query("DELETE FROM password_vault")
                    .execute(&db)
                    .await
                    .unwrap();
                let theirs = key_row(&db, "theirs", "4821").await;
                store_lock_meta(&db, "theirs", Some(&pin)).await.unwrap();
                assert!(!lock.follow_row().await);
                theirs
            };
            store_value(&db, &theirs, "nsec", "the messenger key").await;
            store_password(&db, &theirs, "theirs").await;
            assert_eq!(lock.status().await.vault, "mismatch", "{wrapped_by}");

            assert_eq!(
                lock.reset("4821", false, clear_passwords).await.unwrap_err(),
                Error::VaultOpened,
                "{wrapped_by}"
            );
            assert_eq!(lock.status().await.vault, "ok", "{wrapped_by}");
            assert_eq!(
                read_value(&lock, "nsec").await.unwrap(),
                b"the messenger key",
                "{wrapped_by}"
            );
            assert_eq!(passwords(&db).await, 1, "{wrapped_by}");
            assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("theirs"));

            // The person still wants it: the vault opens, so it is not reset.
            assert_eq!(
                lock.reset("4821", false, clear_passwords).await.unwrap_err(),
                Error::other(ERR_NOT_MISMATCH),
                "{wrapped_by}"
            );
            assert_eq!(stored_names(&db).await, ["nsec"], "{wrapped_by}");
            assert_eq!(passwords(&db).await, 1, "{wrapped_by}");
            assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("theirs"));
            db.close().await;
        }
    }

    /// Review round 5, 3: the session is open and sync brings the row of
    /// the same key under a wrap the lock does not open (the same vault
    /// id, another salt). The key the session had open is still the key
    /// of the row: it is held, so nothing under it is taken for
    /// unreadable while the session lasts — giving up removes nothing,
    /// the status says the reset carries, and the reset does.
    #[tokio::test]
    async fn the_key_of_a_row_that_came_under_another_wrap_is_held_by_the_session() {
        let (db, _dir) = pool().await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        lock.secret_box("messenger")
            .put("nsec", b"the messenger key")
            .await
            .unwrap();
        // The same key, wrapped by a secret this device does not have.
        let (key, vault_id) = lock.require_open().unwrap();
        let salt = [7u8; 16];
        let kek = derive_kek("the secret of another device", &KdfParams::production(salt)).unwrap();
        sqlx::query(
            "UPDATE password_vault SET kdf_salt = ?, wrapped_key = ?, recovery_salt = NULL,
             recovery_wrapped_key = NULL",
        )
        .bind(B64.encode(salt))
        .bind(wrap_key(&key, &kek, &vault_id).unwrap())
        .execute(&db)
        .await
        .unwrap();
        lock.refresh_after_sync().await;
        let status = lock.status().await;
        assert_eq!(status.vault, "mismatch");
        assert!(!status.locked);
        assert!(status.secrets_unread && status.reset_carries);

        assert_eq!(
            lock.give_up_unread(GIVE_UP_WORD, Some("4821"), false)
                .await
                .unwrap_err(),
            Error::other(ERR_NOTHING_WAITS)
        );
        assert_eq!(stored_names(&db).await, ["nsec"]);
        lock.reset("4821", false, clear_passwords).await.unwrap();
        assert_eq!(lock.status().await.vault, "ok");
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        db.close().await;
    }

    /// Review round 6, 2: the row of the same key comes by sync under
    /// another wrap and with another lock — the PIN was changed on another
    /// device. The session closes; the key it had open is the key of the
    /// row, and it was left held in memory behind the closed lock. It goes
    /// with the session.
    #[tokio::test]
    async fn the_key_of_a_row_that_came_with_another_lock_is_not_kept_behind_the_closed_lock() {
        let (db, _dir) = pool().await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let (key, vault_id) = lock.require_open().unwrap();
        let salt = [7u8; 16];
        let kek = derive_kek("9999", &KdfParams::production(salt)).unwrap();
        sqlx::query("UPDATE password_vault SET kdf_salt = ?, wrapped_key = ?, lock_hash = ?")
            .bind(B64.encode(salt))
            .bind(wrap_key(&key, &kek, &vault_id).unwrap())
            .bind(crate::hash_password("9999").unwrap())
            .execute(&db)
            .await
            .unwrap();
        lock.refresh_after_sync().await;
        assert!(lock.status().await.locked);
        assert!(lock.vault.is_closed());
        assert!(
            lock.vault.replaced_key(&vault_id).is_none(),
            "the key of the row is not in memory behind the closed lock"
        );
        assert!(lock.unlock("9999").await.unwrap());
        assert_eq!(lock.status().await.vault, "ok");
        db.close().await;
    }

    /// Review round 6, 3: the status does not offer a reset that would be
    /// refused — the vault holds what a newer app wrote.
    #[tokio::test]
    async fn the_status_offers_no_carrying_reset_over_what_a_newer_app_wrote() {
        let (db, _dir) = pool().await;
        a_true_mismatch_with_a_key_at_hand(&db).await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("1111").await.unwrap());
        let status = lock.status().await;
        assert!(status.reset_carries && !status.unsupported);

        // The row of a newer app: every value is still read by the key held.
        sqlx::query("UPDATE password_vault SET crypto_version = 2")
            .execute(&db)
            .await
            .unwrap();
        let status = lock.status().await;
        assert!(status.unsupported);
        assert!(!status.reset_carries, "the reset would be refused");
        assert_eq!(
            lock.reset("1111", false, clear_passwords).await.unwrap_err(),
            Error::RowUnsupported
        );
        db.close().await;
    }

    /// Review round 6, nit: a reset called behind a closed lock (no
    /// unlock before it) whose row names the lock and is wrapped by the
    /// built-in secret. An unlock would have ended in a mismatch, and the
    /// reset of that mismatch opens the vault and removes nothing; called
    /// directly it ran as an ordinary reset and emptied the boxes. It
    /// answers the same now, and the session opens with the vault. A
    /// closed lock its secret opens is no mismatch: the reset is refused
    /// (2026-12-09), the lock stays closed, and nothing goes.
    #[tokio::test]
    async fn a_reset_behind_a_closed_lock_the_built_in_secret_opens_opens_the_vault_and_removes_nothing(
    ) {
        let pin = LockMeta {
            hash: crate::hash_password("4821").unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        let (db, _dir) = pool().await;
        let theirs = key_row(&db, "theirs", DEFAULT_SECRET).await;
        store_lock_meta(&db, "theirs", Some(&pin)).await.unwrap();
        store_value(&db, &theirs, "nsec", "the messenger key").await;
        store_password(&db, &theirs, "theirs").await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.status().await.locked);
        assert!(lock.vault.is_closed());

        let mut events = lock.subscribe();
        assert_eq!(
            lock.reset("4821", false, clear_passwords).await.unwrap_err(),
            Error::VaultOpened
        );
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            told.push(event);
        }
        assert!(told.contains(&Event::Unlocked), "{told:?}");
        let status = lock.status().await;
        assert!(!status.locked);
        assert_eq!(status.vault, "ok");
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        assert_eq!(passwords(&db).await, 1);
        assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("theirs"));
        db.close().await;

        // The secret opens the row of the closed lock: no mismatch.
        let (db, _dir) = pool().await;
        let mine = key_row(&db, "mine", "4821").await;
        store_lock_meta(&db, "mine", Some(&pin)).await.unwrap();
        store_value(&db, &mine, "nsec", "the messenger key").await;
        store_password(&db, &mine, "mine").await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.status().await.locked);
        let mut events = lock.subscribe();
        assert_eq!(
            lock.reset("4821", false, clear_passwords).await.unwrap_err(),
            Error::other(ERR_NOT_MISMATCH)
        );
        assert!(events.try_recv().is_err());
        assert!(lock.status().await.locked, "the lock stays closed");
        assert_eq!(stored_names(&db).await, ["nsec"]);
        assert_eq!(passwords(&db).await, 1);
        assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("mine"));
        db.close().await;
    }

    /// Review round 5, nit (the window of M1): a key at hand whose values
    /// all moved goes with the give-up — but an entry of a module that
    /// came under it after the pass (a batch of sync) and that it reads
    /// would be left under a key no list knows. The give-up moves what the
    /// key reads once more inside its write transaction.
    #[tokio::test]
    async fn an_entry_that_came_under_a_key_about_to_go_moves_with_the_give_up() {
        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", DEFAULT_SECRET).await;
        store_lock_meta(&db, "a", None).await.unwrap();
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id)
             VALUES ('pw-broken', 'not a ciphertext', NULL, 'a')",
        )
        .execute(&db)
        .await
        .unwrap();
        with_passwords(&db)
            .keep_replaced_key(Some("c"))
            .await
            .unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "c", DEFAULT_SECRET).await;
        store_lock_meta(&db, "c", None).await.unwrap();
        let lock = std::sync::Arc::new(with_passwords(&db));
        lock.open_default().await.unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 1);

        let pause = lock.pause(crate::testing::PAUSE_GIVE_UP);
        let working = {
            let lock = lock.clone();
            tokio::spawn(async move { lock.give_up_unread(GIVE_UP_WORD, None, false).await })
        };
        pause.reached.notified().await;
        store_password(&db, &a, "a").await;
        pause.go.notify_one();
        working.await.unwrap().unwrap();

        assert_eq!(lock.closed_keys().await.unwrap(), 0);
        let (key, vault_id) = lock.require_open().unwrap();
        let (under, stored) = password_row(&db).await;
        assert_eq!(under, vault_id, "what the key read moved before it went");
        assert_eq!(
            decrypt_field(&key, "pw-1", "password", &stored).unwrap(),
            "hunter2"
        );
        assert_eq!(passwords(&db).await, 2, "the entry no key reads stays");
        db.close().await;
    }

    /// A row of `a` behind the PIN `1111` with a value and a password
    /// under it, replaced (sync) by a row of `b` that names the same lock
    /// and is wrapped by another secret: the PIN passes the check of the
    /// lock and does not open the row — a true mismatch — while the key of
    /// `a` is at hand (the PIN opens its kept wrap). No recovery key.
    /// Returns the keys of `a` and `b`.
    async fn a_true_mismatch_with_a_key_at_hand(db: &Pool<Sqlite>) -> (SecretKey, SecretKey) {
        let pin = LockMeta {
            hash: crate::hash_password("1111").unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        let a = key_row(db, "a", "1111").await;
        store_lock_meta(db, "a", Some(&pin)).await.unwrap();
        store_value(db, &a, "nsec", "the messenger key").await;
        store_password(db, &a, "a").await;
        with_passwords(db)
            .keep_replaced_key(Some("b"))
            .await
            .unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(db)
            .await
            .unwrap();
        let b = key_row(db, "b", "the secret of another lock").await;
        store_lock_meta(db, "b", Some(&pin)).await.unwrap();
        (a, b)
    }

    /// A reset with no key row is refused as nothing to reset, with its own
    /// words — not those of a vault the lock opens, which would be false
    /// (2026-12-09). `Lock::verify` refuses a device without a row first,
    /// so the judgement meets it when the row went while the person
    /// confirmed: behind a closed lock, and in a mismatch.
    #[tokio::test]
    async fn a_reset_with_no_key_row_is_refused_as_nothing_to_reset() {
        let (db, _dir) = pool().await;
        let closed = with_passwords(&db);
        assert_eq!(
            closed.judge_reset("1111", true).await.err(),
            Some(Error::other(ERR_NO_VAULT))
        );

        a_true_mismatch_with_a_key_at_hand(&db).await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("1111").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(
            lock.judge_reset("1111", true).await.err(),
            Some(Error::other(ERR_NO_VAULT))
        );
        assert_eq!(stored_names(&db).await, ["nsec"]);
        assert_eq!(passwords(&db).await, 1);
    }

    /// A value of `name` in the box `in_box`, under `key`.
    async fn store_in(db: &Pool<Sqlite>, key: &SecretKey, in_box: &str, name: &str, text: &str) {
        use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
        let value = encrypt_field(key, &secrets::aad(in_box, name), secrets::FIELD, &B64.encode(text));
        sqlx::query("INSERT INTO lock_secrets (box, key, value) VALUES (?, ?, ?)")
            .bind(in_box)
            .bind(name)
            .bind(value.unwrap())
            .execute(db)
            .await
            .unwrap();
    }

    async fn stored_boxes(db: &Pool<Sqlite>) -> Vec<String> {
        sqlx::query_scalar("SELECT DISTINCT box FROM lock_secrets ORDER BY box")
            .fetch_all(db)
            .await
            .unwrap()
    }

    /// The status names the boxes giving up what is closed would take
    /// values from (`give_up_boxes`), so the screen names the losses of
    /// those modules alone (2026-12-09). In an open vault what the key of
    /// the row reads stays: only the boxes with a value under the key that
    /// waits are named. In a true mismatch what the key held at hand reads
    /// stays, what is under the key of the row nobody has goes. What the
    /// status named is what went. Behind a closed lock: none.
    #[tokio::test]
    async fn the_status_names_the_boxes_giving_up_would_take_values_from() {
        let (db, _dir) = pool().await;
        let a = replaced_behind_pins(&db).await;
        store_in(&db, &a, "messenger", "nsec", "under a").await;
        store_in(&db, &a, "recovery_shares", "share", "under a").await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("2222").await.unwrap());
        let (b, _) = lock.require_open().unwrap();
        store_in(&db, &b, "communities", "channel", "under the row").await;
        store_in(&db, &b, "cloud", "recovery.rk", "under the row").await;
        let status = lock.status().await;
        assert_eq!(status.vault, "ok");
        assert_eq!(status.give_up_boxes, ["messenger", "recovery_shares"]);
        lock.lock();
        assert!(lock.status().await.give_up_boxes.is_empty(), "closed");
        assert!(lock.unlock("2222").await.unwrap());
        lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false)
            .await
            .unwrap();
        assert_eq!(stored_boxes(&db).await, ["cloud", "communities"]);
        assert!(lock.status().await.give_up_boxes.is_empty(), "nothing waits");
        db.close().await;

        let (db, _dir) = pool().await;
        let (_a, b) = a_true_mismatch_with_a_key_at_hand(&db).await;
        store_in(&db, &b, "communities", "channel", "under the row").await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("1111").await.unwrap());
        let status = lock.status().await;
        assert_eq!(status.vault, "mismatch");
        assert_eq!(status.give_up_boxes, ["communities"]);
        lock.give_up_unread(GIVE_UP_WORD, Some("1111"), false)
            .await
            .unwrap();
        assert_eq!(stored_boxes(&db).await, ["messenger"]);
        db.close().await;
    }

    /// Review round 4, m2: a true mismatch with a replaced key at hand and
    /// no recovery key had no way out — nothing «waits» (the key opens),
    /// nothing can move to a key of the row nobody has, the reset refused.
    /// The reset is now the move: what the key at hand reads — the value
    /// of the box and the entry of the module — is written again under
    /// the new key and reads after it. A value nothing at hand reads still
    /// refuses the reset (it may be under the key of the row), until the
    /// person gives it up.
    #[tokio::test]
    async fn a_reset_in_a_mismatch_carries_what_a_key_at_hand_reads() {
        let (db, _dir) = pool().await;
        let (_a, b) = a_true_mismatch_with_a_key_at_hand(&db).await;
        store_value(&db, &b, "under-b", "nobody opens the key of b").await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("1111").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");

        assert_eq!(
            lock.reset("1111", false, clear_passwords).await.unwrap_err(),
            Error::SecretsUnread
        );
        assert_eq!(stored_names(&db).await, ["nsec", "under-b"]);
        assert_eq!(passwords(&db).await, 1);
        lock.give_up_unread(GIVE_UP_WORD, Some("1111"), false)
            .await
            .unwrap();
        assert_eq!(
            stored_names(&db).await,
            ["nsec"],
            "the value a key reads stays"
        );
        assert_eq!(lock.closed_keys().await.unwrap(), 1, "and its key with it");
        assert_eq!(
            lock.give_up_unread(GIVE_UP_WORD, Some("1111"), false)
                .await
                .unwrap_err(),
            Error::other(ERR_NOTHING_WAITS)
        );
        // Review round 5, 3: the status tells the screen the reset goes.
        let status = lock.status().await;
        assert!(status.secrets_unread && status.reset_carries);

        lock.reset("1111", false, clear_passwords).await.unwrap();
        let status = lock.status().await;
        assert_eq!(status.vault, "ok");
        assert!(!status.secrets_unread);
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        let (key, vault_id) = lock.require_open().unwrap();
        let (under, stored): (String, String) =
            sqlx::query_as("SELECT vault_id, password_enc FROM passwords")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(under, vault_id, "the entry moved to the new key");
        assert_eq!(
            decrypt_field(&key, "pw-1", "password", &stored).unwrap(),
            "hunter2"
        );
        assert!(read_setting(&db, REPLACED_KEYS).await.unwrap().is_none());
        db.close().await;
    }

    /// Review round 4, m1: in a true mismatch what goes may be under the
    /// key of the row, and the recovery key of the row reads that. While
    /// the row has one, giving up is refused with its own error unless the
    /// person says the recovery key is not to be had; then the values go
    /// and the row stays.
    #[tokio::test]
    async fn in_a_mismatch_a_row_with_a_recovery_key_is_given_up_only_on_the_word_for_it() {
        let (db, _dir) = pool().await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap()
            .expect("the first lock hands out its recovery key");
        lock.secret_box("messenger")
            .put("nsec", b"the messenger key")
            .await
            .unwrap();
        // The wrap of the row is another device's now: the PIN passes the
        // check of the lock and does not open it. The recovery wrap stands.
        sqlx::query("UPDATE password_vault SET kdf_salt = ?")
            .bind(B64.encode([7u8; 16]))
            .execute(&db)
            .await
            .unwrap();
        lock.lock();
        assert!(lock.unlock("4821").await.unwrap());
        let status = lock.status().await;
        assert_eq!(status.vault, "mismatch");
        assert!(status.has_recovery);

        assert_eq!(
            lock.give_up_unread(GIVE_UP_WORD, Some("4821"), false)
                .await
                .unwrap_err(),
            Error::RecoveryUnused
        );
        assert_eq!(stored_names(&db).await, ["nsec"]);
        lock.give_up_unread(GIVE_UP_WORD, Some("4821"), true)
            .await
            .unwrap();
        assert!(stored_names(&db).await.is_empty());
        assert!(crate::key_id(&db).await.unwrap().is_some(), "the row stays");
        db.close().await;
    }

    /// Review round 4, nits: before a mismatch is taken for a true one,
    /// the key of the row is looked for where else it may be — under the
    /// built-in secret though the row names a lock, and under an earlier
    /// wrap of the same key kept in the list (it reads what is under the
    /// key of the row; the reset then carries it).
    #[tokio::test]
    async fn a_mismatch_is_not_a_true_one_while_the_key_of_the_row_is_at_hand_otherwise() {
        let pin = LockMeta {
            hash: crate::hash_password("4821").unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        // The row names a lock and is wrapped by the built-in secret.
        let (db, _dir) = pool().await;
        let theirs = key_row(&db, "theirs", DEFAULT_SECRET).await;
        store_lock_meta(&db, "theirs", Some(&pin)).await.unwrap();
        store_value(&db, &theirs, "nsec", "the messenger key").await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("4821").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");
        lock.give_up_unread(GIVE_UP_WORD, Some("4821"), false)
            .await
            .unwrap();
        assert_eq!(lock.status().await.vault, "ok");
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        db.close().await;

        // An earlier wrap of the row's own key, kept in the list, opens
        // with the PIN; the wrap of the row does not.
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", "4821").await;
        store_lock_meta(&db, "own", Some(&pin)).await.unwrap();
        store_value(&db, &own, "nsec", "the messenger key").await;
        with_passwords(&db)
            .keep_replaced_key(Some("another"))
            .await
            .unwrap();
        let salt = crate::crypto::random_salt();
        let params = KdfParams {
            memory_kib: 8,
            iterations: 1,
            parallelism: 1,
            salt,
        };
        let kek = derive_kek("the secret of another lock", &params).unwrap();
        sqlx::query("UPDATE password_vault SET kdf_salt = ?, wrapped_key = ?")
            .bind(B64.encode(salt))
            .bind(wrap_key(&own, &kek, "own").unwrap())
            .execute(&db)
            .await
            .unwrap();
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("4821").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");
        assert_eq!(
            lock.give_up_unread(GIVE_UP_WORD, Some("4821"), false)
                .await
                .unwrap_err(),
            Error::other(ERR_NOTHING_WAITS)
        );
        assert_eq!(stored_names(&db).await, ["nsec"]);
        lock.reset("4821", false, clear_passwords).await.unwrap();
        assert_eq!(lock.status().await.vault, "ok");
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        db.close().await;
    }

    /// Review round 4, nit: a session that staged a key for a data file
    /// without a key row is not «locked». With a replaced key kept (the
    /// row went, its wrap stayed) the staged key becomes the key of a row,
    /// as on first use, and what the kept key reads moves to it; with
    /// nothing kept the answer is «nothing waits», and no row is made.
    #[tokio::test]
    async fn giving_up_with_a_staged_key_makes_the_row_or_says_nothing_waits() {
        let (db, _dir) = pool().await;
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert_eq!(
            lock.give_up_unread(GIVE_UP_WORD, None, false)
                .await
                .unwrap_err(),
            Error::other(ERR_NOTHING_WAITS)
        );
        assert!(crate::key_id(&db).await.unwrap().is_none());
        db.close().await;

        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", DEFAULT_SECRET).await;
        store_lock_meta(&db, "a", None).await.unwrap();
        store_value(&db, &a, "nsec", "the messenger key").await;
        with_passwords(&db).keep_replaced_key(None).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert!(crate::key_id(&db).await.unwrap().is_none(), "staged only");
        lock.give_up_unread(GIVE_UP_WORD, None, false)
            .await
            .unwrap();
        assert!(crate::key_id(&db).await.unwrap().is_some());
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        assert!(read_setting(&db, REPLACED_KEYS).await.unwrap().is_none());
        db.close().await;
    }

    /// Review round 4, m4: the row a reset or a give-up judged by is the
    /// row with its wrap and its lock, not its vault id alone. The same
    /// key under another lock (a PIN changed on another device, come by
    /// sync while the call worked) is not the row that was judged:
    /// refused, nothing removed. The reset over a true mismatch whose
    /// values a key at hand reads (2026-12-09: no reset of a vault the
    /// lock opens).
    #[tokio::test]
    async fn a_row_of_the_same_key_under_another_lock_is_not_the_row_judged() {
        for give_up in [false, true] {
            let (db, _dir) = pool().await;
            let lock = std::sync::Arc::new(with_passwords(&db));
            let secret = if give_up {
                let a = replaced_behind_pins(&db).await;
                store_secret(&db, &a).await;
                lock.open_default().await.unwrap();
                assert!(lock.unlock("2222").await.unwrap());
                "2222"
            } else {
                // Nothing unread: the reset would run.
                a_true_mismatch_with_a_key_at_hand(&db).await;
                lock.open_default().await.unwrap();
                assert!(lock.unlock("1111").await.unwrap());
                assert_eq!(lock.status().await.vault, "mismatch");
                assert!(lock.status().await.reset_carries);
                "1111"
            };
            let point = if give_up {
                crate::testing::PAUSE_GIVE_UP
            } else {
                crate::testing::PAUSE_RESET
            };
            let pause = lock.pause(point);
            let working = {
                let lock = lock.clone();
                tokio::spawn(async move {
                    if give_up {
                        lock.give_up_unread(GIVE_UP_WORD, Some(secret), false).await
                    } else {
                        lock.reset(secret, false, clear_passwords).await
                    }
                })
            };
            pause.reached.notified().await;
            sqlx::query("UPDATE password_vault SET lock_hash = ?")
                .bind(crate::hash_password("7777").unwrap())
                .execute(&db)
                .await
                .unwrap();
            pause.go.notify_one();

            let refused = working.await.unwrap().unwrap_err();
            assert_eq!(refused.to_string(), ERR_KEYS_CHANGED, "give up: {give_up}");
            assert_eq!(stored_names(&db).await, ["nsec"]);
            assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("b"));
            if !give_up {
                assert_eq!(passwords(&db).await, 1, "the caller removed nothing");
            }
            db.close().await;
        }
    }

    /// Review of pq/reset-words, round 2, 1: a reset or a give-up of a
    /// true mismatch asks the person's word about the recovery key of the
    /// row only while the row has one. A second wrap that comes by sync
    /// after the judgement — the other device set a recovery key, the
    /// Cloud stored its words: only those columns change — would read
    /// what goes, and the word was not asked: the row is not the one
    /// judged, refused, nothing removed. Asked again, the call asks the
    /// word.
    #[tokio::test]
    async fn a_recovery_key_come_after_the_judgement_stops_the_reset_and_the_give_up() {
        for give_up in [false, true] {
            let (db, _dir) = pool().await;
            let pin = |secret: &str| LockMeta {
                hash: crate::hash_password(secret).unwrap(),
                kind: Some("pin".into()),
                hint: None,
            };
            key_row(&db, "a", "1111").await;
            store_lock_meta(&db, "a", Some(&pin("1111"))).await.unwrap();
            with_passwords(&db)
                .keep_replaced_key(Some("b"))
                .await
                .unwrap();
            sqlx::query("DELETE FROM password_vault")
                .execute(&db)
                .await
                .unwrap();
            // The row of `b` names the lock 2222 and is wrapped by a secret
            // this device does not have, with no recovery key yet: a true
            // mismatch whose key nothing here holds. A password is under
            // it; for the give-up, a value of the boxes too.
            let b = key_row(&db, "b", "the secret of another lock").await;
            store_lock_meta(&db, "b", Some(&pin("2222"))).await.unwrap();
            store_password(&db, &b, "b").await;
            if give_up {
                store_value(&db, &b, "nsec", "the messenger key").await;
            }
            let lock = std::sync::Arc::new(with_passwords(&db));
            lock.open_default().await.unwrap();
            assert!(lock.unlock("2222").await.unwrap());
            assert_eq!(lock.status().await.vault, "mismatch");
            assert!(!lock.status().await.has_recovery);

            let point = if give_up {
                crate::testing::PAUSE_GIVE_UP
            } else {
                crate::testing::PAUSE_RESET
            };
            let pause = lock.pause(point);
            let working = {
                let lock = lock.clone();
                tokio::spawn(async move {
                    if give_up {
                        lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false).await
                    } else {
                        lock.reset("2222", false, clear_passwords).await
                    }
                })
            };
            pause.reached.notified().await;
            install_recovery(&db, &b, "b").await.unwrap();
            pause.go.notify_one();

            let refused = working.await.unwrap().unwrap_err();
            assert_eq!(refused.to_string(), ERR_KEYS_CHANGED, "give up: {give_up}");
            assert_eq!(passwords(&db).await, 1, "nothing removed");
            assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("b"));
            lock.unpause(point);
            if give_up {
                assert_eq!(stored_names(&db).await, ["nsec"]);
                assert_eq!(
                    lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false)
                        .await
                        .unwrap_err(),
                    Error::RecoveryUnused
                );
            } else {
                assert_eq!(
                    lock.reset("2222", false, clear_passwords)
                        .await
                        .unwrap_err(),
                    Error::RecoveryUnused
                );
            }
            assert_eq!(passwords(&db).await, 1);
            db.close().await;
        }
    }

    /// Review round 3, M1: a replaced key without a PIN is opened by the
    /// built-in secret, and an adoption that failed (a busy data file: its
    /// error is swallowed after an unlock) leaves it waiting. Giving up
    /// tries what is at hand first: while the move still fails nothing is
    /// given up, and once it goes the key is moved, not discarded — the
    /// value and the entry of the module read under the key of the row.
    #[tokio::test]
    async fn a_key_without_a_pin_whose_adoption_failed_is_moved_not_given_up() {
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", DEFAULT_SECRET).await;
        store_lock_meta(&db, "own", None).await.unwrap();
        store_value(&db, &own, "nsec", "the messenger key").await;
        store_password(&db, &own, "own").await;
        with_passwords(&db)
            .keep_replaced_key(Some("theirs"))
            .await
            .unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "theirs", DEFAULT_SECRET).await;
        store_lock_meta(&db, "theirs", None).await.unwrap();

        // The table of the module does not answer: the adoption fails.
        sqlx::query("ALTER TABLE passwords RENAME TO passwords_away")
            .execute(&db)
            .await
            .unwrap();
        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert_eq!(lock.status().await.vault, "ok");
        assert_eq!(lock.closed_keys().await.unwrap(), 1, "it waits");
        assert!(
            lock.secret_box("messenger").read("nsec").await.is_err(),
            "under the key that waits"
        );

        assert!(matches!(
            lock.give_up_unread(GIVE_UP_WORD, None, false).await,
            Err(Error::Db(_))
        ));
        assert_eq!(stored_names(&db).await, ["nsec"]);
        assert_eq!(load_replaced(&db).await.unwrap().len(), 1);

        sqlx::query("ALTER TABLE passwords_away RENAME TO passwords")
            .execute(&db)
            .await
            .unwrap();
        lock.give_up_unread(GIVE_UP_WORD, None, false)
            .await
            .unwrap();
        assert_eq!(
            read_value(&lock, "nsec").await.unwrap(),
            b"the messenger key"
        );
        let under: String = sqlx::query_scalar("SELECT vault_id FROM passwords")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(under, "theirs", "the entry moved with its key");
        assert!(load_replaced(&db).await.unwrap().is_empty());
        assert!(!lock.status().await.secrets_unread);
        db.close().await;
    }

    /// Review round 3, the dead ends: a table of a module that does not
    /// answer, or a list of replaced keys that does not parse, makes the
    /// judgement, the reset and the adoption all fail. Giving up still
    /// works there: a key nothing at hand opens goes whatever the module
    /// says, and a list that cannot be read is given up whole — with what
    /// the key of the row does not read; what it reads stays.
    #[tokio::test]
    async fn giving_up_works_where_the_judgement_cannot_be_made() {
        for unreadable_list in [false, true] {
            let (db, _dir) = pool().await;
            let a = replaced_behind_pins(&db).await;
            store_secret(&db, &a).await;
            let lock = with_passwords(&db);
            lock.open_default().await.unwrap();
            assert!(lock.unlock("2222").await.unwrap());
            lock.secret_box("messenger")
                .put("made-since", b"readable")
                .await
                .unwrap();
            if unreadable_list {
                write_setting(&db, REPLACED_KEYS, "[{\"not\": \"a key\"")
                    .await
                    .unwrap();
            } else {
                sqlx::query("ALTER TABLE passwords RENAME TO passwords_away")
                    .execute(&db)
                    .await
                    .unwrap();
            }
            assert!(lock.status().await.secrets_unread, "cannot tell: unread");
            assert!(lock.secrets_unread().await.is_err());
            assert!(lock
                .reset("2222", false, |_| Box::pin(async { Ok(()) }))
                .await
                .is_err());
            assert_eq!(stored_names(&db).await, ["made-since", "nsec"]);

            lock.give_up_unread(GIVE_UP_WORD, Some("2222"), false)
                .await
                .unwrap();
            assert_eq!(stored_names(&db).await, ["made-since"]);
            assert!(read_setting(&db, REPLACED_KEYS).await.unwrap().is_none());
            assert_eq!(read_value(&lock, "made-since").await.unwrap(), b"readable");
            assert!(!lock.status().await.secrets_unread);
            db.close().await;
        }
    }

    /// Review round 3, m6: the reset judged the boxes and the modules,
    /// then made its key (seconds). An entry of a module written meanwhile
    /// under a replaced key that waits — a batch of sync brings one — is
    /// seen in the transaction of the reset: refused, nothing cleared. A
    /// mismatch, the one vault a reset is for (2026-12-09).
    #[tokio::test]
    async fn a_reset_sees_an_entry_of_a_module_written_after_it_judged() {
        let (db, _dir) = pool().await;
        let pin = |secret: &str| LockMeta {
            hash: crate::hash_password(secret).unwrap(),
            kind: Some("pin".into()),
            hint: None,
        };
        let a = key_row(&db, "a", "1111").await;
        store_lock_meta(&db, "a", Some(&pin("1111"))).await.unwrap();
        with_passwords(&db)
            .keep_replaced_key(Some("b"))
            .await
            .unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        // The row of `b` names the lock 2222 and is wrapped by a secret
        // this device does not have: a true mismatch, where `a` waits for
        // the PIN of before with nothing under it — nothing is unread.
        key_row(&db, "b", "the secret of another lock").await;
        store_lock_meta(&db, "b", Some(&pin("2222"))).await.unwrap();
        let lock = std::sync::Arc::new(with_passwords(&db));
        lock.open_default().await.unwrap();
        assert!(lock.unlock("2222").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        assert!(!lock.status().await.secrets_unread);

        let pause = lock.pause(crate::testing::PAUSE_RESET);
        let resetting = {
            let lock = lock.clone();
            tokio::spawn(async move { lock.reset("2222", false, clear_passwords).await })
        };
        pause.reached.notified().await;
        store_password(&db, &a, "a").await;
        pause.go.notify_one();

        assert_eq!(resetting.await.unwrap().unwrap_err(), Error::SecretsUnread);
        assert_eq!(passwords(&db).await, 1, "the entry nobody read stays");
        assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("b"));
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        db.close().await;
    }

    /// Review of pq/lock-rescue, B1 (c): the secret named for the replaced
    /// keys may be the recovery key of the replaced row — the code of an
    /// earlier build or the 12 words. Each opens the key its row was
    /// wrapped under and moves what it held; the recovery key of another
    /// row is a wrong secret and is counted.
    #[tokio::test]
    async fn the_recovery_key_of_a_replaced_row_opens_its_key_code_or_words() {
        for words in [false, true] {
            let (db, _dir) = pool().await;
            let pin = LockMeta {
                hash: crate::hash_password("1111").unwrap(),
                kind: Some("pin".into()),
                hint: None,
            };
            let a = key_row(&db, "a", "1111").await;
            store_lock_meta(&db, "a", Some(&pin)).await.unwrap();
            store_secret(&db, &a).await;
            let recovery = if words {
                install_recovery(&db, &a, "a").await.unwrap().to_string()
            } else {
                sqlx::query("UPDATE password_vault SET recovery_version = 1")
                    .execute(&db)
                    .await
                    .unwrap();
                crate::testing::install_recovery_v1(&db, &a, "a").await
            };
            with_passwords(&db)
                .keep_replaced_key(Some("b"))
                .await
                .unwrap();
            sqlx::query("DELETE FROM password_vault")
                .execute(&db)
                .await
                .unwrap();
            key_row(&db, "b", DEFAULT_SECRET).await;
            let lock = with_passwords(&db);
            lock.open_default().await.unwrap();
            assert_eq!(lock.closed_keys().await.unwrap(), 1);

            let (_, other_words) = recovery::generate_words();
            for wrong in [recovery::generate(), other_words.to_string()] {
                assert_eq!(
                    lock.open_replaced_keys(&wrong).await.unwrap_err(),
                    Error::other(crate::ERR_WRONG)
                );
            }
            assert_eq!(lock.failures(Scope::Replaced).await, 2);
            assert_eq!(
                lock.open_replaced_keys(&recovery).await.unwrap(),
                0,
                "words: {words}"
            );
            assert_eq!(lock.failures(Scope::Replaced).await, 0);
            let (key, _) = lock.require_open().unwrap();
            let moved: String =
                sqlx::query_scalar("SELECT value FROM lock_secrets WHERE key = 'nsec'")
                    .fetch_one(&db)
                    .await
                    .unwrap();
            assert_eq!(
                decrypt_field(
                    &key,
                    &secrets::aad("messenger", "nsec"),
                    secrets::FIELD,
                    &moved
                )
                .unwrap(),
                "the messenger key",
                "moved to the key in use"
            );
            db.close().await;
        }
    }

    /// Review of pq/lock-rescue, m3: a pass that could not try the secret
    /// (here a lock that adopts nothing; in the app, a key row that kept
    /// changing under it) says nothing of it. It is not a wrong guess and
    /// is not counted: the answer is an error to try again.
    #[tokio::test]
    async fn a_secret_that_was_not_tried_is_not_a_wrong_one() {
        let (db, _dir) = pool().await;
        let a = replaced_behind_pins(&db).await;
        store_secret(&db, &a).await;
        let extension = Lock::without_adoption(db.clone());
        extension.open_default().await.unwrap();
        assert!(extension.unlock("2222").await.unwrap());
        assert_eq!(extension.closed_keys().await.unwrap(), 1);
        for _ in 0..4 {
            assert_eq!(
                extension.open_replaced_keys("1111").await.unwrap_err(),
                Error::other(ERR_NOT_TRIED)
            );
        }
        assert_eq!(extension.failures(Scope::Replaced).await, 0);
        db.close().await;
    }

    /// Review of pq/lock-rescue, m2: the guesses at the PIN of a replaced
    /// key are of that key. Once no key waits (here: what it held went,
    /// so the next pass gives it up) the count is of nothing and goes; a
    /// secret named then is not held up by it.
    #[tokio::test]
    async fn the_count_of_the_replaced_keys_goes_when_no_key_waits() {
        let (db, _dir) = pool().await;
        let a = replaced_behind_pins(&db).await;
        store_secret(&db, &a).await;
        let (_now, time) = crate::testing::clock(10_000);
        let lock = with_passwords(&db).with_clock(time);
        lock.open_default().await.unwrap();
        assert!(lock.unlock("2222").await.unwrap());
        for _ in 0..3 {
            assert!(lock.open_replaced_keys("0000").await.is_err());
        }
        assert_eq!(lock.failures(Scope::Replaced).await, 3);
        assert_eq!(
            lock.open_replaced_keys("1111").await.unwrap_err(),
            Error::Wait(1)
        );

        sqlx::query("DELETE FROM lock_secrets")
            .execute(&db)
            .await
            .unwrap();
        lock.lock();
        assert!(lock.unlock("2222").await.unwrap());
        assert_eq!(
            lock.closed_keys().await.unwrap(),
            0,
            "it held nothing: given up"
        );
        assert_eq!(lock.failures(Scope::Replaced).await, 0);
        assert_eq!(lock.open_replaced_keys("1111").await.unwrap(), 0);
        db.close().await;
    }

    /// Review round 9, F3: a replaced key that opened and moved every
    /// value of the secret boxes it held, but stays kept for an entry of a
    /// module that does not move, holds no box value any more. A box value
    /// no key opens is then «undecryptable» (it may be written over), not
    /// a store failure for as long as the entry stays.
    #[tokio::test]
    async fn a_key_kept_for_a_stuck_entry_does_not_hide_an_unreadable_box_value() {
        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", DEFAULT_SECRET).await;
        let nsec = encrypt_field(
            &a,
            &secrets::aad("messenger", "nsec"),
            secrets::FIELD,
            &B64.encode(b"the messenger key"),
        )
        .unwrap();
        sqlx::query("INSERT INTO lock_secrets (box, key, value) VALUES ('messenger', 'nsec', ?)")
            .bind(nsec)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id)
             VALUES ('pw-broken', 'not a ciphertext', NULL, 'a')",
        )
        .execute(&db)
        .await
        .unwrap();
        with_passwords(&db).keep_replaced_key(Some("c")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "c", DEFAULT_SECRET).await;

        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 1, "a stays for the stuck entry");
        let messenger = lock.secret_box("messenger");
        assert_eq!(
            messenger.read("nsec").await.unwrap().unwrap().as_slice(),
            b"the messenger key",
            "the box value of a moved"
        );
        sqlx::query(
            "INSERT INTO lock_secrets (box, key, value) VALUES ('messenger', 'identity.pq', 'not a ciphertext')",
        )
        .execute(&db)
        .await
        .unwrap();
        assert_eq!(
            messenger.read("identity.pq").await.unwrap_err(),
            secrets::BoxFailure::Undecryptable
        );
        // A new start (the share extension, the app again) judges the same.
        let again = Lock::without_adoption(db.clone());
        again.open_default().await.unwrap();
        assert_eq!(
            again.secret_box("messenger").read("identity.pq").await.unwrap_err(),
            secrets::BoxFailure::Undecryptable
        );
        db.close().await;
    }

    /// Review round 10, item 1: the device was unlocked on A, sync brought
    /// the row C, and A stays in memory (`follow_row`); the adoption moves
    /// what it can, one entry of pass does not move. The right old PIN of A
    /// is then right (Ok, no failure), though A opened from memory; a
    /// wrong one is still «Wrong password».
    #[tokio::test]
    async fn the_right_pin_of_a_stuck_key_held_in_memory_is_right() {
        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", "1111").await;
        store_password(&db, &a, "a").await;
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id)
             VALUES ('pw-broken', 'not a ciphertext', NULL, 'a')",
        )
        .execute(&db)
        .await
        .unwrap();
        let lock = with_passwords(&db);
        assert!(lock.unlock("1111").await.unwrap());

        // Sync: the wrap of A is kept, the row of C is written, memory follows.
        lock.keep_replaced_key(Some("c")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "c", "2222").await;
        lock.refresh_after_sync().await;
        assert!(lock.vault.replaced_key("a").is_some(), "A held in memory");
        assert!(lock.unlock("2222").await.unwrap());
        let under: String = sqlx::query_scalar("SELECT vault_id FROM passwords WHERE id = 'pw-1'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(under, "c", "what A could move moved");
        assert_eq!(lock.closed_keys().await.unwrap(), 1, "A stays for the stuck entry");
        let failures = lock.failures(Scope::Replaced).await;

        assert_eq!(lock.open_replaced_keys("1111").await.unwrap(), 1);
        assert_eq!(lock.failures(Scope::Replaced).await, failures, "the right PIN is no failure");
        assert_eq!(
            lock.open_replaced_keys("9999").await.unwrap_err().to_string(),
            "Wrong password"
        );
        assert_eq!(lock.failures(Scope::Replaced).await, failures + 1);
        db.close().await;
    }

    /// Review round 10, item 1: a stuck key the built-in secret opens has no
    /// PIN, so what the user names is neither right nor wrong for it: alone
    /// it is no failure (Ok), beside a key behind a PIN the answer is that
    /// key's.
    #[tokio::test]
    async fn a_stuck_key_without_a_pin_is_neither_right_nor_wrong() {
        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", DEFAULT_SECRET).await;
        store_password(&db, &a, "a").await;
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id)
             VALUES ('pw-broken', 'not a ciphertext', NULL, 'a')",
        )
        .execute(&db)
        .await
        .unwrap();
        with_passwords(&db).keep_replaced_key(Some("c")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "c", DEFAULT_SECRET).await;

        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        assert_eq!(lock.open_replaced_keys("9999").await.unwrap(), 1, "no PIN to be wrong for");
        assert_eq!(lock.failures(Scope::Replaced).await, 0);
        db.close().await;
    }

    /// Review round 11, 1.1: the wrap of the row's own key kept by sync
    /// before a row that never came (the row is still the key's) follows a
    /// row sync writes with a new wrap of the same key — the PIN changed on
    /// another device: the old PIN opens nothing on the list either.
    #[tokio::test]
    async fn a_pin_changed_on_another_device_reaches_the_kept_wrap_of_the_rows_own_key() {
        let (db, _dir) = pool().await;
        let own = key_row(&db, "own", "4821").await;
        let lock = Lock::new(db.clone());
        assert!(lock.unlock("4821").await.unwrap());
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        assert!(load_replaced(&db).await.unwrap()[0].open("4821").await.is_some());

        // Sync writes the row of the same key, wrapped under the new PIN.
        let salt = random_salt();
        let params = KdfParams {
            memory_kib: 8,
            iterations: 1,
            parallelism: 1,
            salt,
        };
        let wrapped = wrap_key(&own, &derive_kek("5555", &params).unwrap(), "own").unwrap();
        sqlx::query("UPDATE password_vault SET kdf_salt = ?, wrapped_key = ? WHERE vault_id = 'own'")
            .bind(B64.encode(salt))
            .bind(wrapped)
            .execute(&db)
            .await
            .unwrap();
        lock.follow_synced_row().await;

        let kept = load_replaced(&db).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].open("4821").await.is_none(), "the old PIN opens nothing");
        assert!(kept[0].open("5555").await.is_some());
        db.close().await;
    }

    /// Review round 11, 2.2: a key whose box values all moved holds what a
    /// module keeps under it and nothing else. Once the stuck entry is gone
    /// the key leaves the list at the next adoption, though it does not
    /// open (its PIN is not at hand).
    #[tokio::test]
    async fn a_key_whose_boxes_moved_is_given_up_once_its_stuck_entry_is_gone() {
        let (db, _dir) = pool().await;
        let a = key_row(&db, "a", "1111").await;
        let nsec = encrypt_field(
            &a,
            &secrets::aad("messenger", "nsec"),
            secrets::FIELD,
            &B64.encode(b"the messenger key"),
        )
        .unwrap();
        sqlx::query("INSERT INTO lock_secrets (box, key, value) VALUES ('messenger', 'nsec', ?)")
            .bind(nsec)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, note_enc, vault_id)
             VALUES ('pw-broken', 'not a ciphertext', NULL, 'a')",
        )
        .execute(&db)
        .await
        .unwrap();
        with_passwords(&db).keep_replaced_key(Some("c")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        key_row(&db, "c", DEFAULT_SECRET).await;

        let lock = with_passwords(&db);
        lock.open_default().await.unwrap();
        assert_eq!(lock.open_replaced_keys("1111").await.unwrap(), 1, "a stays for the stuck entry");
        assert!(load_replaced(&db).await.unwrap()[0].boxes_moved);

        sqlx::query("DELETE FROM passwords WHERE id = 'pw-broken'")
            .execute(&db)
            .await
            .unwrap();
        lock.refresh_after_sync().await;
        assert!(load_replaced(&db).await.unwrap().is_empty(), "a is given up");
        assert_eq!(lock.closed_keys().await.unwrap(), 0);
        assert_eq!(
            lock.secret_box("messenger").read("nsec").await.unwrap().unwrap().as_slice(),
            b"the messenger key"
        );
        db.close().await;
    }
}
