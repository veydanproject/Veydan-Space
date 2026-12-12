// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Scenario 3 of internal/cloud-recovery.md §7: a clean install and the 12
//! words. The escrow is read from vstore with the key `auth` of the words
//! and opened in memory; then the device is put together in the one order
//! that does not leave the messenger in `SecretsLocked`:
//!
//! 1. the escrow is open, every field in memory, nothing written yet;
//! 2. a signer in memory over the nsec of the escrow — the backend of the
//!    vault needs NIP-98 before the nsec may go into the lock;
//! 3. `Engine::with_key` — the vault open with the key of the escrow;
//! 4. `adopt_vault_key` — the key row of the vault takes the place of the
//!    row of this device, and the device is bound;
//! 5. `Lock::recover_keep` — the row came with the forgotten password: the
//!    words open its second wrap, the new password wraps the key;
//! 6. only now the nsec goes into the box of the lock as the identity.
//!
//! Why: an identity imported first makes a key row of its own under the
//! built-in secret; the row of the vault replaces it, its password is
//! unknown, the box never opens, and `HostSecretStore::get` answers
//! `SecretsLocked`. The integration test of the crate runs both orders.
//!
//! The scenario is a clean install (§7): a device that has an identity, a
//! binding to a vault or a lock is refused before any request
//! ([`ensure_clean`]) — steps 3 to 5 would otherwise replace its key row
//! and leave its boxes unreadable on a live account. One binding is no
//! refusal: a device with no identity that is still bound to a vault on
//! Veydan Cloud — the vault of the account whose key was removed here
//! (platform-spec 9.9) — leaves it as a switch to the account of the words
//! does, once nothing else is left to refuse, and then is a clean device
//! ([`RestoreEnv::leave_vault`], QA 2026-12-10 F12); the words of that very
//! account carry on at step 5 instead. So does a device with no identity
//! bound to no vault whose records owe the switch away from the account
//! whose key left (`switch::unfinished`): taken for clean, it kept them,
//! and the first cycle under the account of the words switched over what
//! the restore put in place — its lock with the new secret too (QA
//! 2026-12-10, R4). The lock of an account before that
//! is not the one of the words goes with its vault, opened first (`locked`
//! while it is closed, C-1); a lock kept for the account of the words is
//! not clean.
//!
//! The vault is the one the escrow names, where it lives (§4): Veydan
//! Cloud, or the user's own S3, WebDAV or folder, set up on this device as
//! it was on the one that wrote the escrow. A storage that does not answer
//! or is not here (a folder of another computer, any folder on a phone) is
//! [`words::VAULT_UNREACHABLE`]; the person may then restore without it
//! ([`Vault::Skip`]): the identity and the lock come back, the vault is
//! joined from the settings of sync. A storage of Veydan Cloud that answers
//! and holds another vault than the escrow names, or none
//! ([`words::VAULT_ABSENT`]), is no storage to wait for: the restore goes
//! on the same way by itself ([`Restored::vault_absent`]), and the device
//! joins the vault the storage holds as a fresh sign-in does.
//!
//! A linked device (§6) enters the same way with the secret of the lock in
//! place of the words: [`enter`]. It leaves the vault of an account whose
//! key was removed here as a restore does, and a device signed in already
//! with the very key that comes (a key typed, then confirmed by the link)
//! enters the vault sent where it is bound to none and has no lock.

use std::sync::Arc;

use serde::Serialize;
use sqlx::{Pool, Sqlite};
use veydan_core::{settings, AppError, BoxFuture, Core};
use veydan_lock::{Lock, RecoveryPreparedV2, SecretKey};
use veydan_recovery::{LockKey, RecoveryKey, RecoveryParams, SyncKeys};
use veydan_shell::seams::{
    code, CloudError, LockBox, PqAccount, PqAdopted, PqCarried, PqHeld, SeamFuture, Signer, TempKey, WireEvent,
};
use veydan_sync::{Engine, Vmk};
use veydan_sync_host::join::{self, JoinKey};
use veydan_sync_host::{config, Host, Registry, SyncManager};
use zeroize::Zeroizing;

use crate::api::now;
use crate::escrow::{self, words, EscrowStore};
use crate::nip98;

/// A [`Signer`] over an nsec in memory (step 2): NIP-98 and nothing else.
/// Dropped with the restore; the nsec is wiped with it.
pub struct MemorySigner {
    key: TempKey,
    pubkey: String,
}

impl MemorySigner {
    /// Over the 32 bytes of an nsec; refused when they are not a key.
    pub fn new(nsec: Zeroizing<[u8; 32]>) -> Result<Self, CloudError> {
        let key = TempKey::new(nsec);
        let pubkey = nip98::temp_pub(&key)?;
        Ok(Self { key, pubkey })
    }
}

fn not_supported<'a, T: Send + 'a>(what: &'static str) -> SeamFuture<'a, T> {
    Box::pin(async move {
        Err(CloudError::new(
            code::NOT_SUPPORTED,
            format!("a signer in memory does not do {what}"),
        ))
    })
}

impl Signer for MemorySigner {
    fn pubkey(&self) -> SeamFuture<'_, String> {
        Box::pin(async move { Ok(self.pubkey.clone()) })
    }

    fn nip98<'a>(
        &'a self,
        method: &'a str,
        url: &'a str,
        payload_sha256: Option<[u8; 32]>,
    ) -> SeamFuture<'a, WireEvent> {
        Box::pin(async move { nip98::event_by(&self.key, method, url, payload_sha256, now()?) })
    }

    fn nip44_encrypt<'a>(&'a self, _to: &'a str, _plaintext: &'a [u8]) -> SeamFuture<'a, Vec<u8>> {
        not_supported("nip44")
    }

    fn nip44_decrypt<'a>(
        &'a self,
        _from: &'a str,
        _ciphertext: &'a [u8],
    ) -> SeamFuture<'a, Zeroizing<Vec<u8>>> {
        not_supported("nip44")
    }

    fn nip98_at<'a>(
        &'a self,
        method: &'a str,
        url: &'a str,
        payload_sha256: Option<[u8; 32]>,
        created_at: u64,
    ) -> SeamFuture<'a, WireEvent> {
        Box::pin(async move { nip98::event_by(&self.key, method, url, payload_sha256, created_at) })
    }

    /// The derivation of the messenger's signer, over the nsec of the
    /// escrow: a restore or a link to a vault made anew opens it with the
    /// passphrase v2, which starts from this (fourth review, D1).
    fn derive_secret<'a>(&'a self, label: &'a str) -> SeamFuture<'a, Zeroizing<[u8; 32]>> {
        Box::pin(async move { veydan_shell::seams::derive_from_nsec(self.key.secret_bytes(), label) })
    }

    fn export_for_escrow(&self) -> SeamFuture<'_, Zeroizing<[u8; 32]>> {
        Box::pin(async move { Ok(Zeroizing::new(*self.key.secret_bytes())) })
    }
}

/// Where a restore stands; the screen shows it (`cloud://restore`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The escrow is asked for with the key of the words.
    Reading,
    /// The escrow is opened (Argon2id, about a second).
    Opening,
    /// The vault is opened with the key of the escrow.
    Vault,
    /// The key row of the vault takes the place of the row of this device.
    KeyRow,
    /// The lock takes the new password.
    Lock,
    /// The identity goes into the box of the lock.
    Identity,
    Done,
}

/// What became of the lock at step 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockOutcome {
    /// The row of the vault opened with the words and took the new password.
    Kept,
    /// The person remembered the secret of the lock: the row of the vault
    /// opened with it, and it stays the secret.
    Opened,
    /// The row of the vault was another one (a `reset` after the escrow was
    /// written): the lock was set up anew with the new password, its second
    /// wrap under the same words; the boxes of this device were empty.
    Reinstalled,
    /// No lock on the account: the vault opens by itself.
    NoLock,
}

/// What a restore does about the vault of sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vault {
    /// Steps 3 and 4: the vault the escrow names is opened and joined.
    Join,
    /// The person chose to go on without a storage that is not reachable:
    /// the identity and the lock alone.
    Skip,
}

impl Vault {
    /// From the flag of a command: `without_vault`.
    pub fn of(without: Option<bool>) -> Self {
        if without == Some(true) {
            Vault::Skip
        } else {
            Vault::Join
        }
    }
}

/// What a restore ends with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Restored {
    /// The owner, 64 hex.
    pub npub: String,
    pub lock: LockOutcome,
    /// Whether the vault of sync was joined; false after [`Vault::Skip`].
    pub vault_joined: bool,
    /// The storage of the account holds another vault than the escrow
    /// names, or none ([`words::VAULT_ABSENT`]): the restore went on
    /// without it, and the device joins what the storage holds as a fresh
    /// sign-in does (`sync_join_vault`, the first start). The escrow names
    /// the vault before until the device is bound; the binding writes it
    /// again under the same words.
    pub vault_absent: bool,
    /// The trusted people of the account, as the escrow knew them.
    pub k: u8,
    pub n: u8,
    pub generation: u32,
    /// After [`LockOutcome::Reinstalled`]: whether the escrow was written
    /// again so that it carries the key in use (§4); `false` tells the
    /// screen to say so. None when there was nothing to write again.
    pub escrow_refreshed: Option<bool>,
    /// The escrow carried the post-quantum secret of the account and it
    /// is this device's now.
    pub pq_installed: bool,
    /// Why a secret the escrow carried was not taken
    /// (`pq_generation_stale`: the secret was made anew after the escrow
    /// was written; `pq_generation_conflict`; or the word of a failure of
    /// the device). The account is restored all the same.
    pub pq_refused: Option<String>,
    /// The device is left to be confirmed: the account has a secret,
    /// under this generation of its record (asked of the relays when they
    /// could be reached), and the escrow did not bring it — it carried
    /// none (version 1, or written without it while trusted people hold
    /// shares of the words), or an older one. The restore is done and the
    /// protection is not: the screen says «confirm this device».
    pub unconfirmed: Option<u32>,
    /// The escrow brought no secret and the relays did not answer whether
    /// the account has a record (`unconfirmed_unknown`): the screen does
    /// not say «no protection» (seventh review, S17).
    pub unconfirmed_unknown: bool,
}

/// The secret of the lock a restore takes (step 5): a new one, or the one
/// the lock has (`old`). Empty for an account without a lock.
#[derive(Debug, Clone)]
pub struct NewSecret {
    pub password: String,
    /// `pin` | `password`; `None` is `password`.
    pub kind: Option<String>,
    pub hint: Option<String>,
    /// The person remembers the secret of the lock and typed it: the row
    /// of the vault is opened with it, not rewrapped. Without the vault
    /// (no row to open it against) it is set up as the secret.
    pub old: bool,
}

/// What the escrow says before anything is written: whether the account
/// has a lock, so that the screen asks its secret only then.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Peeked {
    pub lock: bool,
}

/// Step 1 alone: the words checked, the device found clean, the escrow
/// read and opened in memory — nothing written. Whether the account has a
/// lock: the escrow carries its key exactly while one is set (§4, written
/// again at every change of the lock).
pub async fn peek(env: &dyn RestoreEnv, store: &dyn EscrowStore, typed_words: &str) -> Result<Peeked, CloudError> {
    peek_for(env, store, typed_words, None).await
}

/// [`peek`] of words put together by trusted people for the request of
/// `account`: an escrow of another account is
/// [`words::OTHER_ACCOUNT`] (N4 of the second re-review).
pub async fn peek_for(
    env: &dyn RestoreEnv,
    store: &dyn EscrowStore,
    typed_words: &str,
    account: Option<&[u8; 32]>,
) -> Result<Peeked, CloudError> {
    let rk = RecoveryKey::from_words(typed_words).map_err(|e| CloudError::new(words::BAD_WORDS, e.to_string()))?;
    let auth = rk.escrow_auth().map_err(|e| CloudError::new(code::CRYPTO, e.to_string()))?;
    let start = start_of(env, &auth.escrow_address()).await?;
    let bytes = store.get(&auth).await?;
    let escrow = match account {
        Some(_) => escrow::open_any_of_a_request(&rk, bytes).await?.base,
        None => escrow::open(&rk, bytes).await?,
    };
    of_the_account(&escrow, account)?;
    // A try that stopped at step 5 left the row of the vault: its lock
    // counts, whatever an escrow fallen behind says.
    let resumed = resume_of(env, &start, &escrow.sync.vault_id, &nip98::hex(&escrow.npub)).await? == Resume::AtLock;
    Ok(Peeked { lock: escrow.lock.is_some() || (resumed && env.lock().enabled().await) })
}

/// The vault step 3 opened: the one the escrow or the link names, or the
/// successor of it the secret they brought vouches for.
pub struct Taken {
    pub engine: Engine,
    /// The vault taken, its key and where it lives.
    pub sync: SyncKeys,
    /// For a successor: the vaults before it and how many times it was
    /// made anew; empty and 0 for the vault named.
    pub ancestors: Vec<String>,
    pub moves: u32,
}

/// Step 4 for the vault taken: its key row adopted and the device bound
/// ([`RestoreEnv::adopt_vault_key`]), and, for a successor, the device
/// noted as one that moved from the vault named (`config::took_successor`).
async fn adopt_taken(env: &dyn RestoreEnv, taken: &Taken, named: &SyncKeys) -> Result<bool, CloudError> {
    let adopted = env.adopt_vault_key(&taken.engine, &taken.sync).await?;
    if taken.sync.vault_id != named.vault_id {
        config::took_successor(env.db(), &named.vault_id, &taken.sync.vault_id, &taken.ancestors, taken.moves)
            .await
            .map_err(app_error)?;
    }
    Ok(adopted)
}

/// Whether the device is bound to the vault `named`, or to a successor of
/// it it took (a try that stopped after step 4).
async fn bound_to(db: &Pool<Sqlite>, bound: &str, named: &str) -> bool {
    bound == named || config::load_past(db).await.superseded.iter().any(|v| v == named)
}

/// The escrow is of `account`, when one is asked for.
fn of_the_account(escrow: &veydan_recovery::Escrow, account: Option<&[u8; 32]>) -> Result<(), CloudError> {
    match account {
        Some(account) if escrow.npub != *account => Err(CloudError::new(
            words::OTHER_ACCOUNT,
            "the escrow under these words is of another account than the request",
        )),
        _ => Ok(()),
    }
}

/// What a restore needs of the device: the lock, the data file, the vault
/// and the identity — the app's, or a test's over a folder.
pub trait RestoreEnv: Send + Sync {
    fn lock(&self) -> &Lock;
    fn db(&self) -> &Pool<Sqlite>;
    /// Whether the messenger has an identity on this device: a restore is
    /// refused then (`identity_exists`).
    fn has_identity(&self) -> BoxFuture<'_, Result<bool, CloudError>>;
    /// Step 3: the vault `sync` opened with its key where it lives,
    /// requests to Veydan Cloud signed by `signer` (the nsec of the escrow,
    /// in memory); [`words::VAULT_UNREACHABLE`] when a storage of the
    /// user's own does not answer or does not hold this vault. On Veydan
    /// Cloud, a vault made anew from it is taken in its place when the
    /// post-quantum secret `pq` the escrow or the link brought vouches for
    /// it (`vault::take`, third review, D1): [`Taken::sync`] says which.
    fn open_vault<'a>(
        &'a self,
        signer: Arc<dyn Signer>,
        sync: &'a SyncKeys,
        pq: Option<&'a PqCarried>,
    ) -> BoxFuture<'a, Result<Taken, CloudError>>;
    /// Step 4: the settings of sync take the storage of `sync`, then
    /// [`adopt_and_bind`] with the host of the app or of the test. Whether
    /// the row of the vault took the place of the local one.
    fn adopt_vault_key<'a>(
        &'a self,
        engine: &'a Engine,
        sync: &'a SyncKeys,
    ) -> BoxFuture<'a, Result<bool, CloudError>>;
    /// Step 6: the nsec becomes the identity of the messenger.
    fn import_identity<'a>(&'a self, nsec: &'a [u8; 32]) -> BoxFuture<'a, Result<(), CloudError>>;
    /// The post-quantum secret of the account, the messenger's: where the
    /// secret an escrow of version 2 carries goes after step 6. `None` in
    /// a product whose messenger keeps none.
    fn pq(&self) -> Option<Arc<dyn PqAccount>> {
        None
    }
    /// The key of the identity on this device, 64 hex, `None` without one.
    /// An env that cannot tell answers `None`: an identity whose key is not
    /// known is never taken for the one that comes ([`enter`]).
    fn identity_key(&self) -> BoxFuture<'_, Result<Option<String>, CloudError>> {
        Box::pin(async { Ok(None) })
    }
    /// Platform-spec 9.9 for a restore or a link: a device with no
    /// identity is bound to a vault on Veydan Cloud that is not the one
    /// coming — the vault of the account whose key was removed here —, or
    /// bound to none with the switch the records of that key owe
    /// (`switch::unfinished`). Steps 1 and 2 of a switch to `account` (64
    /// hex): everything of the account before goes from the device, its
    /// lock too (none with `keep`), the device leaves the vault, and no
    /// record of the switch is left to make it again; then the restore or
    /// the link enters its own vault as on a clean device. Refused as a
    /// device that is not clean where the env has no sync to switch.
    fn leave_vault<'a>(&'a self, account: &'a str, keep: bool) -> BoxFuture<'a, Result<(), CloudError>> {
        let _ = (account, keep);
        Box::pin(async { Err(bound_elsewhere()) })
    }
}

fn bound_elsewhere() -> CloudError {
    CloudError::new(words::NOT_CLEAN, "this device is bound to a sync vault; a restore needs a clean install")
}

/// Whether the vault of the binding may be left with what it holds kept
/// (`keep`): not when the record of the binding names another account
/// than `account` (platform-spec 9.9, the record of `sync_vault_account`).
/// The switch keeps it only when the device knows it is this account's
/// (`switch::leave_for`: the key that left, or the record); what it cannot
/// tell goes from the device and nothing of it reaches the vault entered
/// next (the owner, 2026-12-10).
async fn keeps_on_leaving(db: &Pool<Sqlite>, account: &str) -> bool {
    !settings::get(db, config::VAULT_ACCOUNT_KEY).await.is_some_and(|recorded| recorded != account)
}

/// Whether the device leaves the vault before for `account` keeping what
/// it holds: the caller's word ([`keeps_on_leaving`]) and the device's
/// (`switch::known_own`: the key that left was `account`'s, or the record
/// names it), as `switch::leave_for` takes them. Not kept — another
/// account, or one the device cannot tell (no record at all, a build
/// before them) —: everything of the account before goes, its lock too.
async fn kept_on_leaving(db: &Pool<Sqlite>, account: &str) -> bool {
    keeps_on_leaving(db, account).await && veydan_sync_host::switch::known_own(db, account).await
}

/// The lock of the account before goes with its vault (`switch::leave_for`
/// → `Lock::release`): only with the key of its row open in memory, the
/// app unlocked. Closed — or a row the lock does not open — is
/// [`code::LOCKED`] before anything is written: the person unlocks with
/// the secret of that lock and tries again, never «not clean» (QA
/// 2026-12-10, C-1). What no key at hand reads goes with the lock (D5):
/// nothing of the account before is kept for the next one.
async fn release_ready(env: &dyn RestoreEnv) -> Result<(), CloudError> {
    let Some(row) = veydan_lock::key_id(env.db()).await.map_err(lock_error)? else {
        return Ok(());
    };
    match env.lock().require_open() {
        Ok((_, open)) if open == row => Ok(()),
        Ok(_) => Err(CloudError::new(code::LOCKED, "the lock of the account before is not open")),
        Err(e) => Err(lock_error(e)),
    }
}

/// What the device does with the lock in place before it leaves the vault
/// of the account before for `account`, and whether what it holds stays:
/// kept ([`kept_on_leaving`]), the lock stays too, so it must be no lock
/// ([`ensure_no_lock`]); not kept, the lock goes with the rest and must be
/// open ([`release_ready`]).
async fn ready_to_leave(env: &dyn RestoreEnv, account: &str) -> Result<bool, CloudError> {
    let keep = kept_on_leaving(env.db(), account).await;
    match keep {
        true => ensure_no_lock(env).await?,
        false => release_ready(env).await?,
    }
    Ok(keep)
}

/// After step 6: the post-quantum secret the escrow carried is handed to
/// the messenger, which checks it against the record of the account and
/// takes it or says why not; then whether the device is left to be
/// confirmed. A failure here is not a failure of the restore: the account
/// is in place, and the answer says that the protection is not.
async fn settle_pq(env: &dyn RestoreEnv, plain: &escrow::Plain) -> (bool, Option<String>, Option<u32>, bool) {
    let Some(seam) = env.pq() else {
        return (false, None, None, false);
    };
    let adopted = match &plain.pq {
        Some(pq) => {
            let carried = PqCarried { generation: pq.generation(), secret: Zeroizing::new(*pq.secret()) };
            Some(match seam.adopt_by(carried, veydan_shell::seams::PqRoad::Words).await {
                Ok(adopted) => adopted,
                Err(e) => {
                    eprintln!("cloud restore: the post-quantum secret was not taken: {e}");
                    PqAdopted::Refused(e.code)
                }
            })
        }
        None => None,
    };
    // The relays are asked when nothing was brought (a secret that was
    // brought asked them already); their silence is a third answer, not
    // «no record» (seventh review, S17).
    let (held, silent) = match adopted {
        Some(_) => (seam.held().await, false),
        None => match seam.fresh().await {
            Ok(Some(held)) => (Ok(held), false),
            Ok(None) | Err(_) => (seam.held().await, true),
        },
    };
    let unconfirmed = match held {
        Ok(PqHeld::Unconfirmed { record_generation }) => Some(record_generation),
        _ => None,
    };
    let unknown = silent && unconfirmed.is_none() && !matches!(held, Ok(PqHeld::Secret(_)));
    // What the escrow of these words carries, for the screen that warns
    // before a logout.
    if let Err(e) = seam.escrow_noted(plain.pq_generation(), None).await {
        eprintln!("cloud restore: the messenger was not told what the escrow carries: {e}");
    }
    match adopted {
        Some(PqAdopted::Installed) => (true, None, unconfirmed, false),
        Some(PqAdopted::Refused(word)) => (false, Some(veydan_shell::seams::pq_code::for_page(&word).to_string()), unconfirmed, false),
        None => (false, None, unconfirmed, unknown),
    }
}

/// The lock's error in the words of the seams.
pub fn lock_error(e: veydan_lock::Error) -> CloudError {
    match e {
        veydan_lock::Error::VaultLocked | veydan_lock::Error::VaultMismatch => {
            CloudError::new(code::LOCKED, "the lock is closed")
        }
        veydan_lock::Error::RecoveryInvalid => {
            CloudError::new(words::ESCROW_INVALID, "the words do not open the lock")
        }
        veydan_lock::Error::Db(m) => CloudError::new(code::STORAGE, m),
        wrong if wrong.is_wrong_secret() => {
            CloudError::new(code::WRONG_PASSWORD, wrong.to_string())
        }
        other => CloudError::new(code::BAD_REQUEST, other.to_string()),
    }
}

/// An error of sync-host in the words of the seams. Veydan Cloud not
/// reached on the way ([`veydan_sync::storage_cloud::NO_HOST_ANSWERED`]) is
/// [`code::NO_HOST`]: nothing was refused, the same step goes again once
/// the device is online (QA 2026-12-10, N2: a network gone while the key
/// row was taken read as a storage not ready, «enter the PIN before and
/// try again», with the PIN right). Every other error is
/// [`code::STORAGE`].
pub fn app_error(e: AppError) -> CloudError {
    let text = e.to_string();
    if text.contains(veydan_sync::storage_cloud::NO_HOST_ANSWERED) {
        return CloudError::new(code::NO_HOST, text);
    }
    // A leave of the vault before that waits for its lock (closed since
    // [`release_ready`] looked): unlock and try again.
    let waits = veydan_sync_host::switch::WORD_SWITCH_WAITS;
    if text.contains(&format!("{waits}: {}", veydan_sync_host::switch::WAITS_LOCKED)) {
        return CloudError::new(code::LOCKED, text);
    }
    CloudError::new(code::STORAGE, text)
}

/// §7, «чистая установка»: nothing of another account may be on the
/// device. An identity is `identity_exists`; a binding to a vault or a
/// lock in place is [`words::NOT_CLEAN`]. A key row without a lock (the
/// built-in secret) is what a clean install has and passes — unless the
/// device keeps secrets nobody could read (below).
pub async fn ensure_clean(env: &dyn RestoreEnv) -> Result<(), CloudError> {
    if env.has_identity().await? {
        return Err(CloudError::new(
            code::IDENTITY_EXISTS,
            "another identity is on this device; a restore needs a clean install",
        ));
    }
    if config::load_binding(env.db()).await.is_some() {
        return Err(bound_elsewhere());
    }
    ensure_no_lock(env).await
}

/// [`ensure_clean`] without the identity and the binding: no lock in
/// place, and no secret kept under an earlier key that was never read.
/// The vault of the account before is left after these pass, never
/// before ([`RestoreEnv::leave_vault`]).
async fn ensure_no_lock(env: &dyn RestoreEnv) -> Result<(), CloudError> {
    let lock = env.lock();
    if veydan_lock::key_id(env.db()).await.map_err(lock_error)?.is_some() && lock.enabled().await {
        return Err(CloudError::new(
            words::NOT_CLEAN,
            "this device has a lock; a restore needs a clean install",
        ));
    }
    // The lock of a restore may put the key of the account in place of the
    // key row and empty the secret boxes with it (`install_key`, `wipe` in
    // `settle_lock` and `lock_without_vault`), as a reset of the lock does
    // — and under the rule of a reset: never over a value nobody could
    // read, kept under an earlier key of the vault that waits for the PIN
    // this device had (`Lock::secrets_unread`).
    match lock.secrets_unread().await {
        Ok(false) => Ok(()),
        Ok(true) => Err(CloudError::new(
            words::NOT_CLEAN,
            "this device keeps secrets under an earlier key of its vault that were never read; a restore needs a clean install",
        )),
        // The data file did not answer: that says nothing of what the
        // device keeps. Its own error, to try again — not «not clean».
        Err(veydan_lock::Error::Db(m)) => Err(CloudError::new(code::STORAGE, m)),
        // What is kept cannot be judged at all (a list of earlier keys
        // that does not read): not a device a restore may write over.
        Err(e) => Err(CloudError::new(
            words::NOT_CLEAN,
            format!("what this device keeps under earlier keys of its vault cannot be judged ({e}); a restore needs a clean install"),
        )),
    }
}

/// A restore under way on this device (`app_settings`, never synced): the
/// address of the escrow of its words, set before its first write and
/// cleared at its end. A try that stopped at step 5 left the device bound
/// with no identity, and the next try with the same words carries on.
pub const RESTORE_PENDING: &str = "cloud.restore_pending";

/// Where a device stands for a restore: clean; bound to a vault by a
/// restore of these words that stopped at step 5 (a wrong secret of the
/// lock, or none where the account has a lock), carried on from there when
/// the vault is the one the escrow names (`resume_of`); or, with no
/// identity, holding what the account whose key was removed here left —
/// bound to its vault on Veydan Cloud by anything else, or bound to none
/// with the switch its records owe (`switch::unfinished`: the key that
/// left, QA 2026-12-10 R4) —, left for the account of the words
/// (platform-spec 9.9, QA 2026-12-10 F12), its lock judged once the escrow
/// says whose the words are (`resume_of`, C-1). Anything else is
/// [`ensure_clean`]'s, before any request.
enum Start {
    Clean,
    Bound(String),
    /// The vault of the account before, none where the device is bound to
    /// no vault.
    Before(Option<String>),
}

async fn start_of(env: &dyn RestoreEnv, address: &str) -> Result<Start, CloudError> {
    if !env.has_identity().await? {
        match config::load_binding(env.db()).await {
            Some(binding) => {
                let pending = veydan_core::settings::get(env.db(), RESTORE_PENDING).await;
                if pending.as_deref() == Some(address) {
                    return Ok(Start::Bound(binding.vault_id));
                }
                if config::on_cloud(env.db()).await {
                    return Ok(Start::Before(Some(binding.vault_id)));
                }
            }
            // Taken for clean, the device kept the record of the key that
            // left, and the first cycle under the account of the words
            // switched over what the restore put in place: the vault it
            // joined left, its lock released, and the join after it brought
            // back the lock with the secret of before — the new one lost
            // (QA 2026-12-10, R4).
            None if veydan_sync_host::switch::unfinished(env.db()).await => return Ok(Start::Before(None)),
            None => {}
        }
    }
    ensure_clean(env).await.map(|_| Start::Clean)
}

/// Where the restore goes on once the escrow is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resume {
    /// Step 2, on a clean device.
    Fresh,
    /// Step 5: the device is bound to the very vault of the escrow (steps
    /// 2 to 4 were done by a try before, or the key of this account was
    /// removed here and its words came back).
    AtLock,
    /// The vault of the account before is left first
    /// ([`RestoreEnv::leave_vault`], `keep` as [`kept_on_leaving`]),
    /// then step 2 as on a clean device.
    Leave { keep: bool },
}

/// [`Resume`] of a device that stands at `start` for the escrow of
/// `account` (64 hex) and its vault: a device bound by a try before to
/// another vault is not clean. A device whose key was removed keeps its
/// lock only for the account it holds: bound to the very vault of the
/// escrow, or leaving its vault with what it holds kept, it must have no
/// lock ([`ensure_no_lock`]); leaving it for another account, the lock goes
/// with the rest and must be open ([`ready_to_leave`], C-1).
async fn resume_of(env: &dyn RestoreEnv, start: &Start, escrow_vault: &str, account: &str) -> Result<Resume, CloudError> {
    match start {
        Start::Clean => Ok(Resume::Fresh),
        Start::Bound(vault_id) if bound_to(env.db(), vault_id, escrow_vault).await => Ok(Resume::AtLock),
        Start::Bound(_) => Err(bound_elsewhere()),
        Start::Before(Some(vault_id)) if bound_to(env.db(), vault_id, escrow_vault).await => {
            ensure_no_lock(env).await?;
            Ok(Resume::AtLock)
        }
        Start::Before(_) => Ok(Resume::Leave { keep: ready_to_leave(env, account).await? }),
    }
}

/// Step 4 as `sync_join_vault` does it, with the vault already open: the
/// row of the vault takes the place of the local one (or the local one
/// stands, see `join::adopt_vault_key`), the device is bound, the state of
/// the row is saved and the lock hears of the change. A device without a
/// key row makes one first, so the vault is read now and not at a later
/// cycle: the restore needs the row at step 5.
pub async fn adopt_and_bind(
    host: &Host<'_>,
    engine: &Engine,
    core: &Core,
    registry: &Registry,
    vmk: &Vmk,
) -> Result<bool, AppError> {
    if let Some(lock) = host.state::<Lock>() {
        if veydan_lock::key_id(&core.db).await?.is_none() {
            lock.ensure_key().await?;
        }
    }
    // As `sync_join_vault`: no cycle runs while the binding changes, and
    // the slot is free again before the first one.
    let slot = match host.state::<SyncManager>() {
        Some(sync) => Some(
            sync.pause(join::SLOT_WAIT)
                .await
                .ok_or_else(|| AppError::other(join::ERR_SYNC_RUNNING))?,
        ),
        None => None,
    };
    let read = join::read_vault(engine).await?;
    let key_row = join::adopt_vault_key(host, &read.latest, core, registry, true).await?;
    join::bind_joined(&core.db, registry, engine.vault_id(), vmk, &read, &key_row).await?;
    // Bound by key: it came from the account, not from the passphrase of
    // before — a mark a join left is of nothing (seventh review, F6).
    settings::delete(&core.db, veydan_sync_host::config::PQ_UNVERIFIED_KEY).await?;
    drop(slot);
    let replaced = matches!(key_row, JoinKey::Vaults(_));
    if replaced {
        join::key_row_changed(host).await;
    }
    Ok(replaced)
}

/// Step 5 (§7, «строка не совпала»): the row the vault brought opens with
/// the words and takes the new password; a row that does not open (another
/// `vault_id` after a `reset`, a reissue the escrow did not follow, a wrap
/// of version 1) gives way to a lock set up anew with its second wrap under
/// the same words — around the key the escrow carries (`escrow.lock`, the
/// insurance of §4: what the vault holds encrypted under it still reads),
/// or around a fresh key when the escrow carries none; no lock stays no
/// lock.
async fn settle_lock(
    lock: &Lock,
    rk: &RecoveryKey,
    rk_words: &str,
    escrow_lock: Option<&LockKey>,
    secret: &NewSecret,
    heal: &mut Option<RecoveryPreparedV2>,
) -> Result<LockOutcome, CloudError> {
    if !lock.enabled().await {
        lock.open_default().await.map_err(lock_error)?;
        return Ok(LockOutcome::NoLock);
    }
    if secret.password.is_empty() {
        // The escrow said no lock and the row of the vault has one: the
        // escrow fell behind a change of the lock (it is written again at
        // every change, so this is rare). The screen asks and tries again.
        return Err(lock_secret_needed());
    }
    if secret.old {
        // The secret the person remembers: the row opens with it and keeps
        // it; a wrong one is said, nothing is set in its place.
        if lock.is_locked().await && !lock.unlock(&secret.password).await.map_err(lock_error)? {
            return Err(CloudError::new(code::WRONG_PASSWORD, "the secret is not the lock's"));
        }
        *heal = prepare_second_wrap(lock, rk, &secret.password).await?;
        return Ok(LockOutcome::Opened);
    }
    match lock
        .recover_keep(
            rk_words,
            secret.password.clone(),
            secret.kind.clone(),
            secret.hint.clone(),
        )
        .await
    {
        Ok(()) => Ok(LockOutcome::Kept),
        Err(veydan_lock::Error::RecoveryInvalid) => {
            // The boxes of a clean install are empty: nothing is lost with the row.
            match escrow_lock {
                Some(key) => {
                    lock.install_key(
                        SecretKey::from_bytes(&key.vault_key),
                        &key.vault_id,
                        rk.as_bytes(),
                        secret.password.clone(),
                        secret.kind.clone(),
                        secret.hint.clone(),
                    )
                    .await
                    .map_err(lock_error)?;
                }
                None => {
                    lock.wipe().await.map_err(lock_error)?;
                    lock.set(
                        Some(secret.password.clone()),
                        None,
                        secret.kind.clone(),
                        secret.hint.clone(),
                    )
                    .await
                    .map_err(lock_error)?;
                    let prepared = lock
                        .recovery_prepare_v2(&secret.password, rk.as_bytes())
                        .await
                        .map_err(lock_error)?;
                    lock.recovery_store_v2(&prepared).await.map_err(lock_error)?;
                }
            }
            Ok(LockOutcome::Reinstalled)
        }
        Err(e) => Err(lock_error(e)),
    }
}

/// The person typed the words of the account and the secret of the lock
/// they remember: the second wrap of the lock under those words, made in
/// memory with the secret — none where the words open the wrap in place
/// already. Nothing is written: the wrap takes its place only once the
/// words are known to be the account's in force ([`lock_under_the_words`]).
/// A secret that is not the lock's is said here, before the identity is
/// imported (the lock may have been open already, and nothing checked
/// it); a session that does not hold the key of the row leaves the wrap
/// to the reissue the status leads to.
async fn prepare_second_wrap(
    lock: &Lock,
    rk: &RecoveryKey,
    secret: &str,
) -> Result<Option<RecoveryPreparedV2>, CloudError> {
    if lock.recovery_is_under(rk.as_bytes()).await.map_err(lock_error)? == Some(true) {
        return Ok(None);
    }
    match lock.recovery_prepare_v2(secret, rk.as_bytes()).await {
        Ok(prepared) => Ok(Some(prepared)),
        Err(veydan_lock::Error::VaultLocked | veydan_lock::Error::VaultMismatch) => Ok(None),
        Err(e) => Err(lock_error(e)),
    }
}

/// Whether the words whose escrow stands at `address` are the words of
/// the account in force, as a storage host answers the identity now: the
/// account holds that escrow and no other, by a host that speaks for
/// every host of its bucket (the rule of `second_wrap::alone`). Words a
/// reissue retired restore an account while their escrow still stands —
/// its `DELETE` was not answered yet, or a build before «one set of words
/// per account» wrote it back — beside the one that replaced it: two
/// escrows, and «no». A host that does not tell, and one that cannot be
/// asked, leave a doubt: «no».
async fn words_in_force(store: &dyn EscrowStore, address: &str) -> bool {
    match store.head_held(address).await {
        Ok((Some(_), Some(held))) => held.across_hosts && held.ids.len() == 1 && held.ids[0] == address,
        Ok(_) => false,
        Err(e) => {
            eprintln!("cloud restore: whether the words are the account's in force was not asked: {e}");
            false
        }
    }
}

/// One set of words per account (platform-spec 8.1), once the identity is
/// the account's and the storage answers it: a lock opened with the
/// secret the person remembers gets the wrap prepared for it (`heal`) in
/// place of a second wrap the words typed do not open — words the lock
/// issued of its own beside them —, a row without a second wrap gets it,
/// and a row without a lock loses a second wrap left from when one was
/// set ([`Lock::recovery_drop_other`]). Only for the words in force
/// ([`words_in_force`]): retired words restore the account, and the lock
/// stays under what it is under — a wrap under them would take the lock
/// from the words in force, on every device its row reaches (review of
/// pq/fork, round 2, 5). The restore is done by now: what fails here is
/// said in the log, and the status leads to a reissue (`second_wrap`).
async fn lock_under_the_words(
    lock: &Lock,
    store: &dyn EscrowStore,
    rk: &RecoveryKey,
    address: &str,
    heal: Option<RecoveryPreparedV2>,
) {
    let left = heal.is_none() && !lock.enabled().await && lock.has_recovery().await.unwrap_or(false);
    if (heal.is_none() && !left) || !words_in_force(store, address).await {
        return;
    }
    let done = match &heal {
        Some(prepared) => match lock.recovery_store_v2(prepared).await {
            // The row became another key's meanwhile: not this try's to say.
            Err(e) if e.is_row_changed() => Ok(()),
            done => done,
        },
        None => lock.recovery_drop_other(rk.as_bytes()).await.map(drop),
    };
    if let Err(e) = done {
        eprintln!("cloud restore: the lock was not put under the words of the account: {e}");
    }
}

fn lock_secret_needed() -> CloudError {
    CloudError::new(words::LOCK_SECRET_NEEDED, "the account has a lock: its secret or a new one is needed")
}

/// Step 5 without the vault ([`Vault::Skip`]): no key row came, so the
/// lock of the account is set up around the key the escrow carries, under
/// the new password and the words — the row the vault holds is the same
/// key, and joining the vault later replaces nothing; an account without
/// a lock stays without.
async fn lock_without_vault(
    lock: &Lock,
    rk: &RecoveryKey,
    escrow_lock: Option<&LockKey>,
    secret: &NewSecret,
) -> Result<LockOutcome, CloudError> {
    let Some(key) = escrow_lock else {
        lock.open_default().await.map_err(lock_error)?;
        return Ok(LockOutcome::NoLock);
    };
    lock.install_key(
        SecretKey::from_bytes(&key.vault_key),
        &key.vault_id,
        rk.as_bytes(),
        secret.password.clone(),
        secret.kind.clone(),
        secret.hint.clone(),
    )
    .await
    .map_err(lock_error)?;
    Ok(LockOutcome::Reinstalled)
}

/// Scenario 2 on the new device (§6, step 4): the vault of the account
/// entered in the order of §7 before the identity is imported — opened
/// with its key where it lives, its key row adopted, the device bound and
/// its settings of sync set as on the old device — and the lock opened
/// with `password`, the one of the old device (the row is the same). A
/// wrong secret is `wrong_password` and leaves the vault joined: the next
/// call goes straight to the lock.
///
/// A device with no identity bound to a vault on Veydan Cloud that is not
/// the one sent — the vault of the account whose key was removed here —,
/// or bound to none with the switch the records of that key owe
/// (`switch::unfinished`, QA 2026-12-10 R4), leaves it first, as a switch
/// to the account that comes does (platform-spec 9.9,
/// [`RestoreEnv::leave_vault`]); the lock in place goes
/// with it when the account before is another one, and must be open then
/// (`locked` otherwise), and a lock of the account that comes kept with
/// what it holds is not clean ([`ready_to_leave`], C-1). A device whose identity is already the one that comes
/// (a key typed, then confirmed by a link) and that is bound to no vault
/// and has no lock enters the vault sent as a new device does (QA
/// 2026-12-10, F16), the switch its records still owe ended first; any
/// other identity is `identity_exists`, and the device keeps its vault as
/// it is.
pub async fn enter(
    env: &dyn RestoreEnv,
    nsec: &Zeroizing<[u8; 32]>,
    sync: &SyncKeys,
    pq: Option<&PqCarried>,
    password: Option<&str>,
) -> Result<(), CloudError> {
    let account = veydan_recovery::rk::npub_of(nsec)
        .map(|npub| nip98::hex(&npub))
        .ok_or_else(|| CloudError::new(code::CRYPTO, "the key that came is not a key"))?;
    let owed = veydan_sync_host::switch::unfinished(env.db()).await;
    match config::load_binding(env.db()).await {
        // An earlier try got as far as the lock.
        Some(bound) if bound_to(env.db(), &bound.vault_id, &sync.vault_id).await => {}
        Some(_) if !env.has_identity().await? && config::on_cloud(env.db()).await => {
            let keep = ready_to_leave(env, &account).await?;
            env.leave_vault(&account, keep).await?;
            take_vault(env, nsec, sync, pq).await?;
        }
        Some(_) => {
            return Err(CloudError::new(
                words::NOT_CLEAN,
                "this device is bound to another sync vault",
            ))
        }
        // Bound to no vault, with the switch the records of the key that
        // left owe: finished before the vault sent is entered, as a
        // restore does, or the first cycle under the account that comes
        // makes it over what the link put in place (QA 2026-12-10, R4).
        None if owed && !env.has_identity().await? => {
            let keep = ready_to_leave(env, &account).await?;
            env.leave_vault(&account, keep).await?;
            take_vault(env, nsec, sync, pq).await?;
        }
        None => {
            match ensure_clean(env).await {
                Ok(()) => {}
                Err(e) if e.is(code::IDENTITY_EXISTS) => {
                    let own = env.identity_key().await?;
                    if own.as_deref() != Some(account.as_str()) || ensure_no_lock(env).await.is_err() {
                        return Err(e);
                    }
                    // The key typed here before the link, its switch not
                    // over yet (it waits, or the cycle has not come): it
                    // ends now, so that none comes after the vault sent.
                    if owed {
                        env.leave_vault(&account, ready_to_leave(env, &account).await?).await?;
                    }
                }
                Err(e) => return Err(e),
            }
            take_vault(env, nsec, sync, pq).await?;
        }
    }
    let lock = env.lock();
    if !lock.enabled().await {
        return lock.open_default().await.map_err(lock_error);
    }
    if lock.is_locked().await {
        let secret = password.filter(|p| !p.is_empty()).ok_or_else(|| {
            CloudError::new(code::WRONG_PASSWORD, "the secret of the lock is needed")
        })?;
        if !lock.unlock(secret).await.map_err(lock_error)? {
            return Err(CloudError::new(
                code::WRONG_PASSWORD,
                "the secret is not the lock's",
            ));
        }
    }
    Ok(())
}

/// Steps 2 to 4 of a link: the vault sent opened with a signer of the
/// nsec in memory, its key row adopted, the device bound.
async fn take_vault(
    env: &dyn RestoreEnv,
    nsec: &Zeroizing<[u8; 32]>,
    sync: &SyncKeys,
    pq: Option<&PqCarried>,
) -> Result<(), CloudError> {
    let signer: Arc<dyn Signer> = Arc::new(MemorySigner::new(nsec.clone())?);
    let taken = env.open_vault(signer, sync, pq).await?;
    adopt_taken(env, &taken, sync).await.map(drop)
}

/// The restore, in the order of §7. `boxed` is the box `cloud` of the lock,
/// written once the lock is open: the words and the generation, and the
/// state of the escrow as read, so that a changed field is written again.
/// `answers`: the words came of the trusted people, and these shares of
/// them came in a NIP-44 wrap (none: typed, or every one hybrid).
#[allow(clippy::too_many_arguments)]
pub async fn restore(
    env: &dyn RestoreEnv,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    typed_words: &str,
    secret: NewSecret,
    vault: Vault,
    answers: &escrow::ClassicalAnswers,
    progress: &(dyn Fn(Phase) + Send + Sync),
) -> Result<Restored, CloudError> {
    restore_for(env, store, boxed, typed_words, secret, vault, answers, None, progress).await
}

/// [`restore`] of words put together by trusted people for the request of
/// `account`: an escrow of another account is [`words::OTHER_ACCOUNT`]
/// before anything is written — a forger who split a key of his own and
/// keeps an escrow under it does not get his account onto this device (N4
/// of the second re-review).
#[allow(clippy::too_many_arguments)]
pub async fn restore_for(
    env: &dyn RestoreEnv,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    typed_words: &str,
    secret: NewSecret,
    vault: Vault,
    answers: &escrow::ClassicalAnswers,
    account: Option<&[u8; 32]>,
    progress: &(dyn Fn(Phase) + Send + Sync),
) -> Result<Restored, CloudError> {
    progress(Phase::Reading);
    let rk = RecoveryKey::from_words(typed_words)
        .map_err(|e| CloudError::new(words::BAD_WORDS, e.to_string()))?;
    let rk_words = rk.words();
    let auth = rk
        .escrow_auth()
        .map_err(|e| CloudError::new(code::CRYPTO, e.to_string()))?;
    let start = start_of(env, &auth.escrow_address()).await?;
    let bytes = store.get(&auth).await?;
    let sealed_sha256 = escrow::sha256_hex(&bytes);

    progress(Phase::Opening);
    // Step 1: every field in memory, wiped when this function returns.
    let plain = match account {
        Some(_) => escrow::open_any_of_a_request(&rk, bytes).await?,
        None => escrow::open_any(&rk, bytes).await?,
    };
    let escrow = &plain.base;
    of_the_account(escrow, account)?;
    // An account with a lock needs its secret, or a new one: said before
    // anything is written, so the device stays clean for the next try.
    if escrow.lock.is_some() && secret.password.is_empty() {
        return Err(lock_secret_needed());
    }
    let account = nip98::hex(&escrow.npub);
    let resume = resume_of(env, &start, &escrow.sync.vault_id, &account).await?;
    let resumed = resume == Resume::AtLock;
    let pq = plain.pq.as_ref().map(|pq| PqCarried { generation: pq.generation(), secret: Zeroizing::new(*pq.secret()) });
    // The vault of the account before goes first, once nothing is left to
    // refuse: the restore then is the one of a clean device (9.9).
    if let Resume::Leave { keep } = resume {
        env.leave_vault(&account, keep).await?;
    }

    // The second wrap of a lock opened with the secret remembered, made
    // at step 5 and stored after step 6 ([`lock_under_the_words`]).
    let mut heal = None;
    // The vault the escrow names is not in the storage of the account.
    let mut absent = false;
    let lock = match vault {
        // Steps 2 to 4 were done by the try that stopped at step 5.
        Vault::Join | Vault::Skip if resumed => {
            progress(Phase::Lock);
            settle_lock(env.lock(), &rk, &rk_words, escrow.lock.as_ref(), &secret, &mut heal).await?
        }
        Vault::Join => {
            progress(Phase::Vault);
            // Step 2 and 3.
            let signer: Arc<dyn Signer> =
                Arc::new(MemorySigner::new(Zeroizing::new(escrow.nsec))?);
            match env.open_vault(signer, &escrow.sync, pq.as_ref()).await {
                Ok(taken) => {
                    progress(Phase::KeyRow);
                    // Step 4.
                    // The first write: a try that stops after it carries on (`start_of`).
                    veydan_core::settings::set(env.db(), RESTORE_PENDING, &auth.escrow_address()).await.map_err(app_error)?;
                    adopt_taken(env, &taken, &escrow.sync).await?;

                    progress(Phase::Lock);
                    // Step 5.
                    settle_lock(env.lock(), &rk, &rk_words, escrow.lock.as_ref(), &secret, &mut heal).await?
                }
                // The storage of the account answers and holds another
                // vault, or none (§7, «Хранилища из escrow нет в облаке
                // аккаунта»): the vault the escrow names is not the
                // account's any more, and there is nothing to wait for or
                // to ask the person. The restore goes on as without the
                // vault — nothing is written into the storage — and the
                // device joins what it holds as a fresh sign-in does.
                Err(e) if e.is(words::VAULT_ABSENT) => {
                    absent = true;
                    progress(Phase::Lock);
                    lock_without_vault(env.lock(), &rk, escrow.lock.as_ref(), &secret).await?
                }
                Err(e) => return Err(e),
            }
        }
        Vault::Skip => {
            progress(Phase::Lock);
            lock_without_vault(env.lock(), &rk, escrow.lock.as_ref(), &secret).await?
        }
    };

    progress(Phase::Identity);
    // From the key to the secret the escrow carries the messenger does
    // not turn the protection on by itself: the secret of the account is
    // on its way, and a second one made in between would stand beside it.
    let _enabling_held = env.pq().map(|pq| pq.hold_enabling());
    // Step 6.
    env.import_identity(&escrow.nsec).await?;
    // The identity of the device changed without the messenger's word of
    // it: the watchers of the vault and of a re-creation are woken.
    crate::vault::signer_changed();
    veydan_core::settings::delete(env.db(), RESTORE_PENDING).await.map_err(app_error)?;

    // What the box `cloud` keeps of another account — its Recovery Key and
    // all that goes with it — goes before the words of this one are
    // written: nothing of it may name or reach this account (D5; QA
    // 2026-12-10, SW-1). A switch took it already where the device was
    // bound; a device without a binding comes here with it.
    crate::delete::forget_unless_of(env.db(), env.lock(), boxed, &account).await?;
    escrow::save_rk(boxed, &rk, escrow.generation).await?;
    // Whose the key in the box is: the identity its escrow restored. And
    // the row of the lock is told that its recovery is the account's — a
    // lock set on this device later issues no words of its own beside
    // those just typed (an account without a lock has no wrap that says
    // so). A row that cannot be written now is told by the next pass
    // (`second_wrap::mark`).
    crate::second_wrap::own(boxed, &nip98::hex(&escrow.npub), &auth.escrow_address()).await?;
    if let Err(e) = env.lock().recovery_hold().await {
        eprintln!("cloud restore: the lock was not told that the account holds its recovery: {e}");
    }
    lock_under_the_words(env.lock(), store, &rk, &auth.escrow_address(), heal).await;
    // The generation of the escrow was dealt: the next deal here goes above
    // it (and above vcloud's record, round 8 of the review, 1).
    escrow::note_top(boxed, escrow.generation).await?;
    // What the escrow says of the shares of these words: trusted people
    // hold some (its numbers, or the form that keeps the secret out on
    // purpose), or its writer knew that nobody does (it put the
    // post-quantum secret in). An escrow that says neither leaves it
    // unknown, and this device then writes the secret into none.
    // The words were put together of shares at least one of which came in
    // a NIP-44 wrap (cloud-recovery.md 8.7): they are classical ones from
    // here on, before any escrow under them is written by this device; the
    // shares are counted (R4), and the escrow is written once so that the
    // other devices read it (N1).
    escrow::note_restored(boxed, &auth.escrow_address(), &plain, sealed_sha256, answers).await?;
    // The words in force are these now: whether their shares are out is
    // what the remedy of the vault status reads (twelfth review, 2), and
    // shares that all went hybrid hold nothing back (№12 of the review of
    // 2026-12-12).
    let out = escrow::shares_reach(boxed, &auth.escrow_address()).await?;
    crate::vault::note_shares(env.db(), &auth.escrow_address(), out).await;
    let (pq_installed, pq_refused, unconfirmed, unconfirmed_unknown) = settle_pq(env, &plain).await;
    progress(Phase::Done);
    Ok(Restored {
        npub: nip98::hex(&escrow.npub),
        lock,
        vault_joined: resumed || (vault == Vault::Join && !absent),
        vault_absent: absent,
        k: escrow.recovery.k,
        n: escrow.recovery.n,
        generation: escrow.generation,
        escrow_refreshed: None,
        pq_installed,
        pq_refused,
        unconfirmed,
        unconfirmed_unknown,
    })
}

/// The numbers of the trusted people a restore reports, for the screen.
pub fn recovery_of(restored: &Restored) -> RecoveryParams {
    RecoveryParams {
        k: restored.k,
        n: restored.n,
        generation: restored.generation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_signer_in_memory_signs_nip98_and_nothing_else() {
        let signer = MemorySigner::new(Zeroizing::new([0x42; 32])).expect("key");
        let pubkey = signer.pubkey().await.expect("pubkey");
        assert_eq!(pubkey.len(), 64);
        let event = signer
            .nip98("GET", "https://media-eu.example.com/vault/v1/escrow/ab", None)
            .await
            .expect("event");
        assert_eq!((event.kind, event.pubkey.as_str()), (27235, pubkey.as_str()));
        let at = signer
            .nip98_at("GET", "https://media-eu.example.com/vault/v1/escrow/ab", None, 7)
            .await
            .expect("event");
        assert_eq!(at.created_at, 7);
        let e = signer.nip44_encrypt(&pubkey, b"x").await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::NOT_SUPPORTED));
        let e = signer.import_for_restore(&[1; 32]).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::NOT_SUPPORTED));
        assert_eq!(*signer.export_for_escrow().await.expect("nsec"), [0x42; 32]);
        assert!(MemorySigner::new(Zeroizing::new([0; 32])).is_err());
    }

    /// Row 278 of §11 of internal/pq-plan.md: step 3 of a restore and of a
    /// link reads one object twice within a second (`vault::take`), and
    /// vstore takes each event once: the signer in memory makes two.
    #[tokio::test]
    async fn the_signer_in_memory_signs_one_request_twice_as_two_events() {
        let signer = MemorySigner::new(Zeroizing::new([0x42; 32])).expect("key");
        let url = "https://media-eu.example.com/vault/v1/o/v2-0123/manifest.json";
        let first = signer.nip98_at("GET", url, None, 1_791_000_000).await.expect("event");
        let second = signer.nip98_at("GET", url, None, 1_791_000_000).await.expect("event");
        assert_eq!((first.created_at, first.pubkey.as_str()), (second.created_at, second.pubkey.as_str()));
        assert_ne!(first.id, second.id);
    }

    #[test]
    fn the_errors_of_the_lock_take_the_words_of_the_seams() {
        assert!(lock_error(veydan_lock::Error::VaultLocked).is(code::LOCKED));
        assert!(lock_error(veydan_lock::Error::RecoveryInvalid).is(words::ESCROW_INVALID));
        assert!(lock_error(veydan_lock::Error::Db("x".into())).is(code::STORAGE));
        assert!(lock_error(veydan_lock::Error::other("short")).is(code::BAD_REQUEST));
        assert!(lock_error(veydan_lock::Error::other(veydan_lock::ERR_WRONG)).is(code::WRONG_PASSWORD));
        assert!(lock_error(veydan_lock::Error::other(veydan_lock::ERR_CURRENT)).is(code::WRONG_PASSWORD));
        let phase = serde_json::to_value(Phase::KeyRow).expect("json");
        assert_eq!(phase, "key_row");
    }

    /// QA 2026-12-10, N2: the network gone while the key row was taken read
    /// as «the storage is not ready, enter the PIN before», with the PIN right.
    #[test]
    fn veydan_cloud_not_reached_is_said_apart_from_a_storage_that_refused() {
        let offline = AppError::other(veydan_sync::SyncError::Storage(format!(
            "list devices/: {} (https://eu-1.example/vault: transport: error sending request)",
            veydan_sync::storage_cloud::NO_HOST_ANSWERED
        )));
        assert!(app_error(offline).is(code::NO_HOST));
        assert!(app_error(AppError::other("storage: put: 403 Forbidden read_only: the plan ran out")).is(code::STORAGE));
        assert!(app_error(AppError::other(join::ERR_SYNC_RUNNING)).is(code::STORAGE));
        assert!(app_error(AppError::db("disk full")).is(code::STORAGE));
    }
}
