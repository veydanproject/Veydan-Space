// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Messenger identity.
//!
//! One Nostr key pair per profile. The private key lives only in the host
//! `SecretStore` (never in `messenger.db`); the database keeps the public
//! half and a reference to the secret. Backup/export is NIP-49 (`ncryptsec`,
//! scrypt + XChaCha20-Poly1305); import accepts `nsec`, `ncryptsec` and a
//! BIP-39 mnemonic (NIP-06).
//!
//! Beside the key, the post-quantum secret of the account (`pqs`,
//! `internal/pq-plan.md` §3) with its generation: the secret
//! `identity.pq` of the same store, in the form of
//! `veydan_pq::device` (internal/messenger-wire.md §2a, «Секрет на
//! устройстве»). It belongs to the key beside it: it goes when the key is
//! removed or replaced by another, and stays for the same key.
//!
//! A secret that another one replaces (`pq_install` of a greater
//! generation, `pq_reset`, `pq_install_settled` of the secret the account
//! settled on under the same generation) is kept beside it for a while
//! (`identity.pq.prev`, decision D21 of the plan): what was sealed to its
//! key and is still on its way opens with it. Nothing is ever sealed to an
//! earlier secret, and nothing of it is published.
//!
//! `keys` holds the pure functions; `IdentityService` glues them to storage.

pub mod keys;

use messenger_core::{MessengerError, PubKey, Result, SecretStore, Timestamp};
use messenger_store::{account, identity as repo, Store};
use nostr::key::Keys;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use veydan_pq::AccountSecret;
use zeroize::Zeroizing;

pub use veydan_pq::device::{EARLIER_MAX, EARLIER_SECS};
pub use veydan_pq::PqIdentity;
use veydan_pq::EarlierSecrets;

/// `SecretStore` key under which the 32-byte secret key is kept.
pub const SECRET_KEY_REF: &str = "identity.nsec";
/// What an import of another key says while an identity is on the device.
pub const ERR_IDENTITY_EXISTS: &str = "an identity already exists";

/// [`IdentityService::load_keys`] (`Crypto`): the key the store holds
/// reads, and it is not the key of the identity here — a key of another
/// account. Never written over by an import ([`IdentityService::take`]).
pub const ERR_KEY_OF_ANOTHER: &str = "stored secret does not match identity";
/// The stable code of [`ERR_KEY_OF_ANOTHER`] for the screens
/// ([`error_code`]): they word it themselves.
pub const CODE_KEY_OF_ANOTHER: &str = "identity_other_account";
/// The stable code of [`keys::ERR_WRONG_PASSWORD`] ([`error_code`]): the
/// password does not open the key backup, or the backup was changed.
pub const CODE_WRONG_PASSWORD: &str = "backup_wrong_password";
/// The stable code of [`keys::ERR_NOT_A_BACKUP`] ([`error_code`]): the
/// string given as a key backup is none.
pub const CODE_NOT_A_BACKUP: &str = "backup_not_backup";

/// The stable code of an error of the identity that the screens word
/// themselves, when it has one: the app answers its commands with the
/// code in place of the English text (`veydan-messenger-app`, `map_err`).
/// The error itself stays what it was for everything that judges by its
/// kind (the seams of the module cloud: a key of this device that is not
/// the identity's is a failure of the device, `storage`).
pub fn error_code(e: &MessengerError) -> Option<&'static str> {
    match e {
        MessengerError::Crypto(m) if m == ERR_KEY_OF_ANOTHER => Some(CODE_KEY_OF_ANOTHER),
        MessengerError::Crypto(m) if m == keys::ERR_WRONG_PASSWORD => Some(CODE_WRONG_PASSWORD),
        MessengerError::Invalid(m) if keys::ERR_NOT_A_BACKUP.contains(&m.as_str()) => {
            Some(CODE_NOT_A_BACKUP)
        }
        _ => None,
    }
}

/// `SecretStore` key of the post-quantum secret of the account and its
/// generation: `0x01 ‖ generation (u32, big endian) ‖ pqs (32)`, 37 bytes
/// (`PqIdentity::to_stored`). Local, never synced, never archived.
pub const PQ_SECRET_REF: &str = "identity.pq";

/// `SecretStore` key of the secrets of earlier generations
/// (`veydan_pq::EarlierSecrets`): the secrets this device held before the
/// one under [`PQ_SECRET_REF`], at most [`EARLIER_MAX`], each for
/// [`EARLIER_SECS`] from its replacement. The same store and the same
/// protection as the secret itself; goes with it. Local, never synced,
/// never archived. Only opening reads it ([`IdentityService::pq_earlier`]).
pub const PQ_EARLIER_REF: &str = "identity.pq.prev";

/// Why a call about the post-quantum secret was refused, for the caller to
/// tell apart and show. The error is `MessengerError::Invalid("<code>: …")`;
/// [`PqRefusal::of`] reads it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PqRefusal {
    /// `pq_create`: a secret is stored already; a new one is `pq_reset`.
    Exists,
    /// `pq_install`: another secret under the generation stored.
    Conflict,
    /// `pq_install`: a generation below the one stored.
    Stale,
    /// `pq_install`: what is stored as the secret does not read, and the
    /// caller did not say to write over it
    /// ([`IdentityService::pq_install_over_unreadable`]).
    Unreadable,
}

impl PqRefusal {
    pub const ALL: [PqRefusal; 4] = [PqRefusal::Exists, PqRefusal::Conflict, PqRefusal::Stale, PqRefusal::Unreadable];

    pub const fn code(self) -> &'static str {
        match self {
            PqRefusal::Exists => "pq_exists",
            PqRefusal::Conflict => "pq_generation_conflict",
            PqRefusal::Stale => "pq_generation_stale",
            PqRefusal::Unreadable => "pq_unreadable",
        }
    }

    /// The refusal an error carries, if it is one.
    pub fn of(e: &MessengerError) -> Option<Self> {
        let MessengerError::Invalid(m) = e else { return None };
        Self::ALL.into_iter().find(|r| m.strip_prefix(r.code()).is_some_and(|rest| rest.starts_with(':')))
    }

    fn error(self, what: &str) -> MessengerError {
        MessengerError::Invalid(format!("{}: {what}", self.code()))
    }
}

/// Scrypt cost for exported backups (2^16). Import accepts any cost.
pub const EXPORT_LOG_N: u8 = 16;

/// Public identity facts, safe for the UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub npub: String,
    pub pubkey: PubKey,
    pub created_at: Timestamp,
}

/// Result of creating a fresh identity: the backup string is shown once.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreatedIdentity {
    pub identity: Identity,
    /// The backup string: `ncryptsec1…`, or the key backup v2
    /// (`vbackup1…`) of an account made with its post-quantum secret
    /// ([`IdentityService::create_protected`]).
    pub ncryptsec: String,
    /// The generation of the post-quantum secret the backup carries;
    /// absent for an `ncryptsec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_generation: Option<u32>,
    /// The mark of the key of that secret (hex SHA-256 of its ML-KEM key,
    /// as the record of the account shows it; no secret is in it), filled
    /// by the messenger runtime: with the generation, what names the
    /// backup when the person says it is kept. Absent for an `ncryptsec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_mark: Option<String>,
}

/// What a device stores as the post-quantum secret of its account
/// ([`IdentityService::pq_stored`]).
#[derive(Debug)]
pub enum StoredPq {
    /// None is stored.
    Nothing,
    Secret(PqIdentity),
    /// A value is stored and does not read: its form is broken, or the
    /// store no longer decrypts it. Written over by a secret brought.
    Unreadable,
}

pub struct IdentityService {
    store: Store,
    secrets: Arc<dyn SecretStore>,
    /// The last create or import wiped the data of another identity
    /// (`take_wiped`): the files and the memory of it are the runtime's.
    wiped: AtomicBool,
    /// One change of the identity and its key at a time — a create, an
    /// import, a removal: each judges what is here before it writes, and
    /// an import that wrote into a removal would leave a key without an
    /// identity. Taken before `pq_lock`, never after it.
    key_lock: tokio::sync::Mutex<()>,
    /// Told each time a change found `key_lock` taken and waits for its
    /// turn ([`Self::key_turn`]): what the test of the order waits for.
    #[cfg(test)]
    key_waits: tokio::sync::Notify,
    /// One change of `identity.pq` at a time: each reads what is stored
    /// before it writes.
    pq_lock: tokio::sync::Mutex<()>,
    /// Counts the writes and removals of `identity.pq` (`pq_changes`).
    pq_changes: AtomicU64,
}

/// Another secret stored under the very generation an install brings.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rival {
    /// Refused (`PqRefusal::Conflict`).
    Refused,
    /// Replaced when the key of the brought one stands over its key
    /// (`messenger_store::pq_keys::outranks`), refused otherwise.
    Stands,
    /// Replaced: no record of it was ever signed (the caller's word).
    Unsigned,
}

impl IdentityService {
    pub fn new(store: Store, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            store,
            secrets,
            wiped: AtomicBool::new(false),
            key_lock: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            key_waits: tokio::sync::Notify::new(),
            pq_lock: tokio::sync::Mutex::new(()),
            pq_changes: AtomicU64::new(0),
        }
    }

    /// The turn of one change of the identity and its key (`key_lock`).
    async fn key_turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        #[cfg(test)]
        match self.key_lock.try_lock() {
            Ok(turn) => return turn,
            Err(_) => self.key_waits.notify_one(),
        }
        self.key_lock.lock().await
    }

    /// Whether a create or an import wiped the data of another identity
    /// since the last call (`account::wipe`).
    pub fn take_wiped(&self) -> bool {
        self.wiped.swap(false, Ordering::SeqCst)
    }

    /// The current identity, if one was created or imported.
    pub async fn get(&self) -> Result<Option<Identity>> {
        Ok(repo::get(&self.store).await?.map(row_to_identity))
    }

    /// Generate a key pair, encrypt it for backup with `password`, persist the
    /// secret and return the backup string. `password` is only used for the
    /// backup; the stored secret is protected by the host.
    pub async fn create(&self, password: &str) -> Result<CreatedIdentity> {
        self.ensure_absent().await?;
        let keys = keys::generate();
        let ncryptsec = spawn_kdf(keys.clone(), password.to_string(), EXPORT_LOG_N).await?;
        let _key = self.key_turn().await;
        // Asked again: the backup took its seconds.
        self.ensure_absent().await?;
        let identity = self.persist(&keys).await?;
        Ok(CreatedIdentity { identity, ncryptsec, pq_generation: None, pq_mark: None })
    }

    /// [`Self::create`] for an account protected from its first moment
    /// (internal/pq-plan.md D27, D38): beside the key a fresh post-quantum
    /// secret of generation 1 is made and stored, and the backup is the
    /// key backup v2 that carries it (`vbackup1…`, decision D7) — the copy
    /// the person keeps at the first start carries the protection, and so
    /// does every copy made after it. A key made here this moment has no
    /// record anywhere, so nobody is asked whether the account has one.
    /// `log_n`: the cost of the backup ([`keys::BACKUP_LOG_N`] for a real
    /// one). The secret is returned for the caller's marks of it.
    pub async fn create_protected(&self, password: &str, log_n: u8) -> Result<(CreatedIdentity, PqIdentity)> {
        self.ensure_absent().await?;
        let keys = keys::generate();
        let pq = PqIdentity { secret: fresh_pq()?, generation: 1 };
        let backup = {
            let (keys, secret, password) = (keys.clone(), pq.secret.to_bytes(), Zeroizing::new(password.to_string()));
            tokio::task::spawn_blocking(move || keys::encrypt_backup_with(&keys, Some((&*secret, 1)), &password, log_n))
                .await
                .map_err(|e| MessengerError::Other(e.to_string()))??
        };
        let _key = self.key_turn().await;
        // Asked again: the backup took its seconds.
        self.ensure_absent().await?;
        let identity = self.persist(&keys).await?;
        {
            let _one = self.pq_lock.lock().await;
            if let Err(e) = self.write_pq(&pq).await {
                // No account without the secret its backup carries: the
                // key goes as it came, and the person makes it again.
                let _ = self.secrets.delete(SECRET_KEY_REF).await;
                let _ = repo::delete(&self.store).await;
                return Err(e);
            }
        }
        Ok((CreatedIdentity { identity, ncryptsec: backup, pq_generation: Some(pq.generation), pq_mark: None }, pq))
    }

    /// The key becomes the identity of this device. With an identity here
    /// already it is refused (`Invalid`) — unless it is the key of that
    /// identity and the stored one does not read ([`Self::take`]): then it
    /// is written into the store again, everything else as it was.
    pub async fn import_nsec(&self, nsec: &str) -> Result<Identity> {
        self.ensure_unlocked().await?;
        let keys = keys::parse_secret(nsec)?;
        self.take(&keys).await
    }

    /// As [`Self::import_nsec`], from a NIP-49 backup and its password.
    pub async fn import_ncryptsec(&self, ncryptsec: &str, password: &str) -> Result<Identity> {
        self.ensure_unlocked().await?;
        let s = ncryptsec.trim().to_string();
        let pw = password.to_string();
        let keys = tokio::task::spawn_blocking(move || keys::decrypt_ncryptsec(&s, &pw))
            .await
            .map_err(|e| MessengerError::Other(e.to_string()))??;
        self.take(&keys).await
    }

    /// As [`Self::import_nsec`], from the words of a BIP-39 backup.
    pub async fn import_mnemonic(&self, mnemonic: &str, passphrase: &str) -> Result<Identity> {
        self.ensure_unlocked().await?;
        let keys = keys::from_mnemonic(mnemonic, passphrase)?;
        self.take(&keys).await
    }

    /// NIP-49 backup of the stored secret, encrypted with `password`.
    pub async fn export_ncryptsec(&self, password: &str) -> Result<String> {
        let keys = self.load_keys().await?;
        spawn_kdf(keys, password.to_string(), EXPORT_LOG_N).await
    }

    /// Remove the identity and its secrets: the key and the post-quantum
    /// secret beside it (that one first: no secret of the account outlives
    /// its key). Chats and contacts stay, and so does the record of whose
    /// they are (`account::KEY_OWNER`): the same key imported again finds
    /// them, another key wipes them (`persist`).
    pub async fn delete(&self) -> Result<()> {
        let _key = self.key_turn().await;
        self.delete_held().await
    }

    /// [`Self::delete`] for an identity whose key is gone from the store
    /// (`SecretMissing`: a reset of the host's lock emptied it), asked
    /// again under the lock of the key: an import that wrote the key back
    /// since the caller looked keeps its identity. True when it went.
    pub async fn delete_lost(&self) -> Result<bool> {
        let _key = self.key_turn().await;
        if !matches!(self.load_keys().await, Err(MessengerError::SecretMissing(_))) {
            return Ok(false);
        }
        self.delete_held().await?;
        Ok(true)
    }

    /// [`Self::delete`], `key_lock` held.
    async fn delete_held(&self) -> Result<()> {
        let Some(row) = repo::get(&self.store).await? else {
            return Ok(());
        };
        account::set_owner(&self.store, &row.pubkey_hex).await?;
        {
            let _one = self.pq_lock.lock().await;
            self.remove_pq().await?;
        }
        self.secrets.delete(SECRET_KEY_REF).await?;
        repo::delete(&self.store).await
    }

    // ─── The post-quantum secret of the account ─────────────────────────────

    /// The post-quantum secret of the account and its generation, `None`
    /// while this device has none. `NotLoggedIn` without an identity; a
    /// stored form that does not read is `Crypto`, naming no byte of it.
    pub async fn pq(&self) -> Result<Option<PqIdentity>> {
        self.require_identity().await?;
        self.read_pq().await
    }

    /// What this device stores as the post-quantum secret of the account,
    /// told by what was read: nothing, the secret, or a value that does not
    /// read ([`StoredPq::Unreadable`]: its stored form is broken, or the
    /// store holds a value it no longer decrypts — `Crypto` of a
    /// [`SecretStore`]). Any other failure of the store is the error: it
    /// says nothing of what is stored. `NotLoggedIn` without an identity.
    pub async fn pq_stored(&self) -> Result<StoredPq> {
        self.require_identity().await?;
        self.read_stored().await
    }

    /// A fresh secret, generation 1, for an account that has none yet.
    /// Refused (`PqRefusal::Exists`) when one is stored: whether to make it
    /// anew is the caller's word (`pq_reset`).
    pub async fn pq_create(&self) -> Result<PqIdentity> {
        let _one = self.pq_lock.lock().await;
        self.require_identity().await?;
        if self.read_pq().await?.is_some() {
            return Err(PqRefusal::Exists.error("this device holds the secret of the account already"));
        }
        let pq = PqIdentity { secret: fresh_pq()?, generation: 1 };
        self.write_pq(&pq).await?;
        Ok(pq)
    }

    /// The secret another device, the escrow or a backup brought. Stored
    /// when none is, or under a greater generation than the one stored
    /// (which it replaces). The same generation must be the very same
    /// secret, and then nothing changes; another secret under it is
    /// `PqRefusal::Conflict`, any lower generation `PqRefusal::Stale`.
    /// Generation 0 is no generation.
    ///
    /// A stored value that does not read is never written over here
    /// (`PqRefusal::Unreadable`): it may be the account's secret, and
    /// losing it is the worst this crate can do. The callers that may
    /// write over it say so ([`Self::pq_install_over_unreadable`]).
    pub async fn pq_install(&self, bytes: [u8; 32], generation: u32) -> Result<PqIdentity> {
        self.install(bytes, generation, false, Rival::Refused).await
    }

    /// [`Self::pq_install`] that writes over a stored value that does not
    /// read: for the reset of the account on the person's word
    /// (`MessengerRuntime::pq_reset_account`) and for the secret another
    /// holder brings to confirm this device (`MessengerRuntime::pq_adopt`:
    /// a device link, the escrow, a key backup). What does not read is told
    /// by a read under the lock of the secret, just before the write, and
    /// only a definitive answer is written over: the store's `Crypto`, a
    /// value no key of this device opens, or a stored form that is broken.
    /// A store that fails — a host whose vault waits for a replaced key, or
    /// moves values to its open key, answers `Storage`; a closed lock
    /// `SecretsLocked` — is that error, and nothing is written. Over a value
    /// that does not read there is nothing to compare the generation with:
    /// no `Stale` or `Conflict` comes of it (the caller checks the record
    /// of the account).
    pub async fn pq_install_over_unreadable(&self, bytes: [u8; 32], generation: u32) -> Result<PqIdentity> {
        self.install(bytes, generation, true, Rival::Refused).await
    }

    /// [`Self::pq_install_over_unreadable`] for the secret the account
    /// settled on under the very generation this device made a secret of
    /// its own for (two devices that turned the protection on at the same
    /// moment; internal/messenger-wire.md §3, «Два ключа под одним
    /// поколением»): the brought one takes the place of the held one, and
    /// the held one joins the earlier secrets ([`Self::pq_earlier`]), so
    /// what was sealed to its key still opens here. Which of the two the
    /// account settles on is the rule of the two keys
    /// (`messenger_store::pq_keys::outranks`), checked here, under the
    /// lock of the secret, against what is stored at that moment: a
    /// brought secret whose key does not stand over the stored one is
    /// `PqRefusal::Conflict` whatever the caller believed, and nothing is
    /// written. Everything else as [`Self::pq_install`]: a lower
    /// generation is `Stale`, the same secret changes nothing.
    pub async fn pq_install_settled(&self, bytes: [u8; 32], generation: u32) -> Result<PqIdentity> {
        self.install(bytes, generation, true, Rival::Stands).await
    }

    /// [`Self::pq_install_settled`] whichever of the two keys stands, for
    /// a secret this device made by itself and never showed to anybody:
    /// no record of it was ever signed, so no device and no peer holds its
    /// key, and the secret a copy of the account brought (the twelve
    /// words, a device link, a key backup) is the account's. That nothing
    /// was signed is the caller's word (`MessengerRuntime::pq_adopt_from`
    /// reads the mark of the signed record); the stored one joins the
    /// earlier secrets all the same.
    pub async fn pq_install_over_unsigned(&self, bytes: [u8; 32], generation: u32) -> Result<PqIdentity> {
        self.install(bytes, generation, true, Rival::Unsigned).await
    }

    async fn install(&self, bytes: [u8; 32], generation: u32, over_unreadable: bool, rival: Rival) -> Result<PqIdentity> {
        let secret = AccountSecret::from_bytes(bytes);
        if generation == 0 {
            return Err(MessengerError::Invalid("pq: generation 0 is no generation; the first is 1".into()));
        }
        let _one = self.pq_lock.lock().await;
        self.require_identity().await?;
        let stored = match self.read_stored().await? {
            StoredPq::Secret(pq) => Some(pq),
            StoredPq::Nothing => None,
            StoredPq::Unreadable if over_unreadable => None,
            StoredPq::Unreadable => {
                return Err(PqRefusal::Unreadable
                    .error("what this device stores as the secret does not read; only a reset of the account writes over it"))
            }
        };
        if let Some(stored) = &stored {
            if generation < stored.generation {
                return Err(PqRefusal::Stale.error(&format!(
                    "generation {generation} is below the {} this device holds",
                    stored.generation
                )));
            }
            if generation == stored.generation {
                if stored.same_secret(&secret) {
                    return Ok(PqIdentity { secret, generation });
                }
                // Read under the lock, so the answer is of the secret
                // that is written over and of no other.
                let stands = || {
                    let (brought, held) = (secret.kem(), stored.secret.kem());
                    messenger_store::pq_keys::outranks(brought.public_key().as_bytes(), held.public_key().as_bytes())
                };
                let replaces = match rival {
                    Rival::Refused => false,
                    Rival::Stands => stands(),
                    Rival::Unsigned => true,
                };
                if !replaces {
                    return Err(PqRefusal::Conflict.error(&format!(
                        "another secret under generation {generation}, the one this device holds"
                    )));
                }
            }
        }
        let pq = PqIdentity { secret, generation };
        self.replace_pq(stored, &pq).await?;
        Ok(pq)
    }

    /// A fresh secret under the next generation (1 when none is stored),
    /// for the person who lost every device that had the old one. The old
    /// one opens what was sealed to it for a while yet ([`Self::pq_earlier`])
    /// and does nothing else. A stored form that does not read leaves the generation
    /// unknown and is refused (`Crypto`); `pq_install_over_unreadable` of
    /// a fresh secret under a generation the caller knows replaces it.
    pub async fn pq_reset(&self) -> Result<PqIdentity> {
        let _one = self.pq_lock.lock().await;
        self.require_identity().await?;
        let stored = self.read_pq().await?;
        let generation = match &stored {
            Some(stored) => stored
                .generation
                .checked_add(1)
                .ok_or_else(|| MessengerError::Invalid("pq: the generation is at its end".into()))?,
            None => 1,
        };
        let pq = PqIdentity { secret: fresh_pq()?, generation };
        self.replace_pq(stored, &pq).await?;
        Ok(pq)
    }

    /// The secrets this device held before the one it holds now, the
    /// latest replaced first: at most [`EARLIER_MAX`], none replaced
    /// [`EARLIER_SECS`] ago or longer. **For opening only** — a wrap or an
    /// envelope sealed to the key of an earlier generation that was still
    /// on its way when the secret changed; nothing is sealed to them and
    /// no record of them is published. A stored form that does not read
    /// is no secret at all, never an error: opening goes on with the
    /// secret of now. The errors of the store itself (a closed lock) are
    /// errors.
    pub async fn pq_earlier(&self) -> Result<Vec<PqIdentity>> {
        Ok(self.pq_earlier_at().await?.into_iter().map(|(pq, _)| pq).collect())
    }

    /// [`Self::pq_earlier`], each with when it was replaced here (unix
    /// seconds): what tells a wrap sealed to it after it was replaced from
    /// one sealed before and fetched late (the review of task 5б, row 84).
    pub async fn pq_earlier_at(&self) -> Result<Vec<(PqIdentity, i64)>> {
        self.require_identity().await?;
        let at = now().secs();
        let mut kept = self.read_earlier().await?;
        kept.prune(at);
        Ok(kept
            .entries()
            .iter()
            .map(|e| (PqIdentity { secret: e.identity.secret.clone(), generation: e.identity.generation }, e.replaced_at))
            .collect())
    }

    /// Removes the earlier secrets whose term is over from the store (and
    /// a stored value of them that does not read: a broken form, or the
    /// store's `Crypto`, a value no key of this device opens; a store that
    /// fails — a host whose vault waits for a replaced key among them — is
    /// the error, and nothing goes). Whether anything went:
    /// [`Self::pq_changes`] moved then.
    pub async fn pq_prune_earlier(&self) -> Result<bool> {
        self.prune_earlier_at(now().secs()).await
    }

    async fn prune_earlier_at(&self, at: i64) -> Result<bool> {
        let _one = self.pq_lock.lock().await;
        self.require_identity().await?;
        let read = match self.secrets.get(PQ_EARLIER_REF).await {
            Ok(Some(bytes)) => EarlierSecrets::from_stored(&bytes).map_err(|_| ()),
            Ok(None) => return Ok(false),
            Err(MessengerError::Crypto(_)) => Err(()),
            Err(e) => return Err(e),
        };
        match read {
            Ok(mut kept) => {
                if !kept.prune(at) {
                    return Ok(false);
                }
                self.write_earlier(&kept).await?;
            }
            Err(_) => self.secrets.delete(PQ_EARLIER_REF).await?,
        }
        self.pq_changes.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    }

    /// A number that changes whenever `identity.pq` may have (written or
    /// removed through this service), for the fingerprint of the push
    /// handler's keys: costs no secret.
    pub fn pq_changes(&self) -> u64 {
        self.pq_changes.load(Ordering::SeqCst)
    }

    async fn require_identity(&self) -> Result<repo::IdentityRow> {
        repo::get(&self.store).await?.ok_or(MessengerError::NotLoggedIn)
    }

    async fn read_pq(&self) -> Result<Option<PqIdentity>> {
        match self.read_stored().await? {
            StoredPq::Nothing => Ok(None),
            StoredPq::Secret(pq) => Ok(Some(pq)),
            StoredPq::Unreadable => Err(MessengerError::Crypto(format!("{PQ_SECRET_REF}: the stored secret is corrupt"))),
        }
    }

    /// What the store holds under `identity.pq` (see [`Self::pq_stored`]);
    /// the other errors of the store itself (a closed lock, a database that
    /// does not answer) are errors.
    async fn read_stored(&self) -> Result<StoredPq> {
        match self.secrets.get(PQ_SECRET_REF).await {
            Ok(None) => Ok(StoredPq::Nothing),
            Ok(Some(bytes)) => Ok(match PqIdentity::from_stored(&bytes) {
                Ok(pq) => StoredPq::Secret(pq),
                Err(_) => StoredPq::Unreadable,
            }),
            Err(MessengerError::Crypto(_)) => Ok(StoredPq::Unreadable),
            Err(e) => Err(e),
        }
    }

    async fn write_pq(&self, pq: &PqIdentity) -> Result<()> {
        self.secrets.put(PQ_SECRET_REF, &pq.to_stored()[..]).await?;
        self.pq_changes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// `pq` takes the place of `replaced` (`None`: nothing readable was
    /// stored). The replaced secret joins the earlier ones first, so that
    /// nothing in between leaves the device without it: stopped after the
    /// first write, the device holds it twice, which opens the same.
    async fn replace_pq(&self, replaced: Option<PqIdentity>, pq: &PqIdentity) -> Result<()> {
        if let Some(replaced) = replaced {
            let mut kept = self.read_earlier().await?;
            kept.keep(replaced, now().secs());
            self.write_earlier(&kept).await?;
        }
        self.write_pq(pq).await
    }

    /// The earlier secrets as stored, their terms not looked at; none
    /// when nothing is stored or what is stored does not read (a broken
    /// form, or the store's `Crypto`: a value no key of this device opens).
    /// Any other failure of the store is the error: it says nothing of
    /// what is stored.
    async fn read_earlier(&self) -> Result<EarlierSecrets> {
        Ok(match self.secrets.get(PQ_EARLIER_REF).await {
            Ok(Some(bytes)) => EarlierSecrets::from_stored(&bytes).unwrap_or_default(),
            Ok(None) | Err(MessengerError::Crypto(_)) => EarlierSecrets::default(),
            Err(e) => return Err(e),
        })
    }

    async fn write_earlier(&self, kept: &EarlierSecrets) -> Result<()> {
        if kept.is_empty() {
            return self.secrets.delete(PQ_EARLIER_REF).await;
        }
        self.secrets.put(PQ_EARLIER_REF, &kept.to_stored()[..]).await
    }

    /// The secret of the account goes, and the earlier ones with it: they
    /// are the same account's, and no secret of it outlives its key.
    async fn remove_pq(&self) -> Result<()> {
        self.secrets.delete(PQ_EARLIER_REF).await?;
        self.secrets.delete(PQ_SECRET_REF).await?;
        self.pq_changes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Signing keys for the session. Fails with `NotLoggedIn` when no
    /// identity exists and with `SecretsLocked` when the host is locked.
    pub async fn load_keys(&self) -> Result<Keys> {
        let row = repo::get(&self.store).await?.ok_or(MessengerError::NotLoggedIn)?;
        let bytes = self
            .secrets
            .get(&row.nsec_ref)
            .await?
            .ok_or_else(|| MessengerError::SecretMissing(row.nsec_ref.clone()))?;
        let keys = keys::from_secret_bytes(&bytes)?;
        if keys.public_key().to_hex() != row.pubkey_hex {
            return Err(MessengerError::Crypto(ERR_KEY_OF_ANOTHER.into()));
        }
        Ok(keys)
    }

    async fn ensure_absent(&self) -> Result<()> {
        if repo::get(&self.store).await?.is_some() {
            return Err(MessengerError::Invalid(ERR_IDENTITY_EXISTS.into()));
        }
        self.ensure_unlocked().await
    }

    async fn ensure_unlocked(&self) -> Result<()> {
        if !self.secrets.is_unlocked().await {
            return Err(MessengerError::SecretsLocked);
        }
        Ok(())
    }

    /// The key of an import. With no identity here it becomes one
    /// ([`Self::persist`]). With one here it is refused (`Invalid`,
    /// [`ERR_IDENTITY_EXISTS`]) and nothing changes: another key always,
    /// the identity's own key while the stored one reads. The identity's
    /// own key, when the stored one does not read, is written into the
    /// store again, and nothing else is touched — the row, the chats, the
    /// post-quantum secret stay. A stored key that reads and is another
    /// account's ([`ERR_KEY_OF_ANOTHER`]) is a key, not a value that went
    /// bad: it is never written over, the import is refused with that
    /// error.
    ///
    /// One at a time with a removal (`key_lock`): the key is not written
    /// into an identity that is being removed.
    ///
    /// That is the way back for a device whose stored key no longer reads
    /// while the account is still here: the host's vault keeps the value
    /// under a key that waits for a PIN the person forgot (`Storage`), the
    /// value went bad (`Crypto`) or was given up (`SecretMissing`).
    /// Removing the identity to import it again is refused there, since
    /// it would delete what was never read; the person's own backup of
    /// the key loses nothing. The store writes under the key it has open
    /// now, so the key reads again at once.
    async fn take(&self, keys: &Keys) -> Result<Identity> {
        let _key = self.key_turn().await;
        let Some(row) = repo::get(&self.store).await? else {
            return self.persist(keys).await;
        };
        if row.pubkey_hex != keys.public_key().to_hex() {
            return Err(MessengerError::Invalid(ERR_IDENTITY_EXISTS.into()));
        }
        match self.load_keys().await {
            Ok(_) => return Err(MessengerError::Invalid(ERR_IDENTITY_EXISTS.into())),
            Err(MessengerError::SecretsLocked) => return Err(MessengerError::SecretsLocked),
            Err(MessengerError::Crypto(m)) if m == ERR_KEY_OF_ANOTHER => return Err(MessengerError::Crypto(m)),
            Err(_) => {}
        }
        let secret: Zeroizing<[u8; 32]> = Zeroizing::new(keys.secret_key().to_secret_bytes());
        self.secrets.put(&row.nsec_ref, secret.as_slice()).await?;
        Ok(row_to_identity(row))
    }

    /// The key becomes the identity. The data the store holds is of one
    /// identity (`account::owner`): that of another key, or of nobody known,
    /// is wiped first (nobody known: when it holds any); the same key
    /// keeps it.
    ///
    /// The post-quantum secret is the recorded owner's: the same key keeps
    /// it, any other key — or one made while nobody is recorded — finds
    /// none (`identity.pq` is removed before its key is written).
    async fn persist(&self, keys: &Keys) -> Result<Identity> {
        let npub = keys::npub(keys);
        let pubkey_hex = keys.public_key().to_hex();
        let owner = account::owner(&self.store).await?;
        let theirs = match &owner {
            Some(owner) => *owner != pubkey_hex,
            None => account::holds_data(&self.store).await?,
        };
        if owner.as_deref() != Some(pubkey_hex.as_str()) {
            let _one = self.pq_lock.lock().await;
            self.remove_pq().await?;
        }
        if theirs {
            account::wipe(&self.store).await?;
            self.wiped.store(true, Ordering::SeqCst);
        }
        let secret: Zeroizing<[u8; 32]> = Zeroizing::new(keys.secret_key().to_secret_bytes());
        self.secrets.put(SECRET_KEY_REF, secret.as_slice()).await?;
        let created_at = now();
        let row = repo::IdentityRow {
            id: "primary".to_string(),
            npub: npub.clone(),
            pubkey_hex: pubkey_hex.clone(),
            nsec_ref: SECRET_KEY_REF.to_string(),
            created_at: created_at.secs(),
        };
        if let Err(e) = repo::insert(&self.store, &row).await {
            // Do not leave an orphan secret behind.
            let _ = self.secrets.delete(SECRET_KEY_REF).await;
            return Err(e);
        }
        account::set_owner(&self.store, &pubkey_hex).await?;
        Ok(row_to_identity(row))
    }
}

fn fresh_pq() -> Result<AccountSecret> {
    AccountSecret::generate().map_err(|e| MessengerError::Crypto(e.to_string()))
}

async fn spawn_kdf(keys: Keys, password: String, log_n: u8) -> Result<String> {
    tokio::task::spawn_blocking(move || keys::encrypt_ncryptsec(&keys, &password, log_n))
        .await
        .map_err(|e| MessengerError::Other(e.to_string()))?
}

fn row_to_identity(row: repo::IdentityRow) -> Identity {
    Identity {
        npub: row.npub,
        pubkey: PubKey::parse(&row.pubkey_hex).expect("stored pubkey is valid hex"),
        created_at: Timestamp(row.created_at),
    }
}

fn now() -> Timestamp {
    use messenger_core::Clock;
    messenger_core::traits::SystemClock.now()
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_testkit::MemorySecretStore;

    async fn service(locked: bool) -> (IdentityService, Arc<MemorySecretStore>) {
        let store = Store::open_in_memory().await.unwrap();
        let secrets = Arc::new(if locked { MemorySecretStore::locked() } else { MemorySecretStore::unlocked() });
        (IdentityService::new(store, secrets.clone()), secrets)
    }

    #[tokio::test]
    async fn create_persists_public_half_and_secret_separately() {
        let (svc, secrets) = service(false).await;
        assert!(svc.get().await.unwrap().is_none());

        let created = svc.create("backup-pw").await.unwrap();
        assert!(created.identity.npub.starts_with("npub1"));
        assert!(created.ncryptsec.starts_with("ncryptsec1"));

        let got = svc.get().await.unwrap().unwrap();
        assert_eq!(got, created.identity);
        assert!(secrets.get(SECRET_KEY_REF).await.unwrap().is_some());

        let keys = svc.load_keys().await.unwrap();
        assert_eq!(keys.public_key().to_hex(), created.identity.pubkey.as_hex());
    }

    /// F1 of the QA of 2026-12-10: a new account got its secret only after
    /// the first start, so the backup shown there did not carry it and the
    /// screen of the protection came over the wizard to ask for another.
    /// Made protected, the account holds generation 1 from its first moment
    /// and the backup is the v2 that carries that very secret.
    #[tokio::test]
    async fn an_account_made_protected_holds_its_secret_and_its_backup_carries_it() {
        let (svc, _) = service(false).await;
        let (created, pq) = svc.create_protected("backup-pw", 4).await.unwrap();
        assert!(created.ncryptsec.starts_with("vbackup1"), "the key backup v2");
        assert_eq!((created.pq_generation, pq.generation), (Some(1), 1));
        let held = svc.pq().await.unwrap().expect("the secret is stored with the key");
        assert_eq!((held.generation, *held.secret.to_bytes()), (1, *pq.secret.to_bytes()));
        let (keys, carried) = keys::decrypt_backup(&created.ncryptsec, "backup-pw").unwrap();
        assert_eq!(keys.public_key().to_hex(), created.identity.pubkey.as_hex());
        let (secret, generation) = carried.expect("the backup carries the secret");
        assert_eq!((*secret, generation), (*pq.secret.to_bytes(), 1));
        // One identity as always: a second is refused, and so is a locked store.
        assert!(matches!(svc.create_protected("x", 4).await, Err(MessengerError::Invalid(_))));
        let (locked, _) = service(true).await;
        assert!(matches!(locked.create_protected("x", 4).await, Err(MessengerError::SecretsLocked)));
    }

    #[tokio::test]
    async fn second_identity_is_refused() {
        let (svc, _) = service(false).await;
        svc.create("x").await.unwrap();
        let err = svc.create("y").await.unwrap_err();
        assert!(matches!(err, MessengerError::Invalid(_)));
    }

    #[tokio::test]
    async fn locked_secrets_block_creation() {
        let (svc, _) = service(true).await;
        assert!(matches!(svc.create("x").await, Err(MessengerError::SecretsLocked)));
    }

    #[tokio::test]
    async fn export_import_roundtrip_through_ncryptsec() {
        // The key taken in as an nsec: `create` would make a backup of its
        // own first, one more scrypt of seconds in a debug build that this
        // test does not look at (the test above does).
        let (a, _) = service(false).await;
        let created = a.import_nsec(&keys::nsec(&keys::generate())).await.unwrap();
        let backup = a.export_ncryptsec("pw-b").await.unwrap();

        let (b, _) = service(false).await;
        assert!(b.import_ncryptsec(&backup, "wrong").await.is_err());
        let imported = b.import_ncryptsec(&backup, "pw-b").await.unwrap();
        assert_eq!(imported.npub, created.npub);
    }

    #[tokio::test]
    async fn import_nsec_and_delete() {
        let (svc, secrets) = service(false).await;
        let keys = keys::generate();
        let nsec = keys::nsec(&keys);
        let id = svc.import_nsec(&nsec).await.unwrap();
        assert_eq!(id.npub, keys::npub(&keys));

        svc.delete().await.unwrap();
        assert!(svc.get().await.unwrap().is_none());
        assert!(secrets.get(SECRET_KEY_REF).await.unwrap().is_none());
        assert!(matches!(svc.load_keys().await, Err(MessengerError::NotLoggedIn)));
    }

    /// The stored key no longer reads while the account is still here (in
    /// the app: the host's vault keeps it under a key that waits for a
    /// forgotten PIN). The person's backup of the same key is taken: the
    /// key is written again and reads, and the row, the chats and the
    /// post-quantum secret are as they were. Another key is refused as
    /// before and changes nothing.
    #[tokio::test]
    async fn the_same_key_imported_over_its_identity_is_written_again_and_nothing_else_changes() {
        let (svc, secrets) = service(false).await;
        let created = svc.create("backup words").await.unwrap();
        let pq = svc.pq_create().await.unwrap();
        let keys = svc.load_keys().await.unwrap();
        messenger_store::chats::ensure_dm(&svc.store, "bb", None).await.unwrap();
        secrets.spoil(SECRET_KEY_REF);
        assert!(matches!(svc.load_keys().await, Err(MessengerError::Crypto(_))));

        let other = keys::generate();
        for refused in [
            svc.import_nsec(&keys::nsec(&other)).await,
            svc.import_mnemonic("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about", "").await,
        ] {
            assert!(matches!(refused, Err(MessengerError::Invalid(m)) if m == ERR_IDENTITY_EXISTS));
        }
        assert!(matches!(svc.load_keys().await, Err(MessengerError::Crypto(_))), "nothing was written");

        let back = svc.import_ncryptsec(&created.ncryptsec, "backup words").await.unwrap();
        assert_eq!(back, created.identity, "the row is the one that was here");
        assert_eq!(svc.load_keys().await.unwrap().secret_key(), keys.secret_key());
        assert!(!svc.take_wiped());
        assert_eq!(chats(&svc).await, 1);
        assert!(svc.pq().await.unwrap().unwrap().same_secret(&pq.secret));

        // By the nsec as well, and when the value is gone; over a key
        // that reads the import is refused, as it always was.
        secrets.spoil(SECRET_KEY_REF);
        assert_eq!(svc.import_nsec(&keys::nsec(&keys)).await.unwrap(), created.identity);
        secrets.delete(SECRET_KEY_REF).await.unwrap();
        assert!(matches!(svc.load_keys().await, Err(MessengerError::SecretMissing(_))));
        assert_eq!(svc.import_nsec(&keys::nsec(&keys)).await.unwrap(), created.identity);
        assert_eq!(svc.load_keys().await.unwrap().secret_key(), keys.secret_key());
        assert!(matches!(
            svc.import_nsec(&keys::nsec(&keys)).await,
            Err(MessengerError::Invalid(m)) if m == ERR_IDENTITY_EXISTS
        ));
        assert_eq!(chats(&svc).await, 1);

        // Behind a closed store nothing is taken.
        secrets.set_unlocked(false);
        assert!(matches!(svc.import_nsec(&keys::nsec(&keys)).await, Err(MessengerError::SecretsLocked)));
    }

    /// Review round 3, m2: the store holds a key that reads and is not the
    /// key of the identity here. That is a key of another account, maybe
    /// its only copy — not a value that went bad: the identity's own key
    /// imported over it is refused, and the stored key stays as it is.
    #[tokio::test]
    async fn a_stored_key_of_another_account_that_reads_is_not_written_over() {
        let (svc, secrets) = service(false).await;
        let mine = keys::generate();
        let created = svc.import_nsec(&keys::nsec(&mine)).await.unwrap();
        let other = keys::generate();
        let theirs = other.secret_key().to_secret_bytes();
        secrets.put(SECRET_KEY_REF, &theirs).await.unwrap();
        assert!(matches!(svc.load_keys().await, Err(MessengerError::Crypto(m)) if m == ERR_KEY_OF_ANOTHER));

        assert!(matches!(
            svc.import_nsec(&keys::nsec(&mine)).await,
            Err(MessengerError::Crypto(m)) if m == ERR_KEY_OF_ANOTHER
        ));
        assert_eq!(secrets.get(SECRET_KEY_REF).await.unwrap().unwrap().as_slice(), theirs.as_slice());
        assert_eq!(svc.get().await.unwrap().unwrap(), created);

        // Review round 4, m6: the screens get a stable code for it, not
        // the English text; every other error of the identity has none.
        let refused = svc.import_nsec(&keys::nsec(&mine)).await.unwrap_err();
        assert_eq!(error_code(&refused), Some("identity_other_account"));
        assert_eq!(error_code(&svc.load_keys().await.unwrap_err()), Some("identity_other_account"));
        let exists = svc.import_nsec(&keys::nsec(&other)).await.unwrap_err();
        assert!(matches!(&exists, MessengerError::Invalid(m) if m == ERR_IDENTITY_EXISTS));
        assert_eq!(error_code(&exists), None);
        assert_eq!(error_code(&MessengerError::Crypto("a value that went bad".into())), None);
    }

    /// The two refusals of a key backup the screens word reach them as
    /// stable codes, not as English text they would have to match: a wrong
    /// password (`backup_wrong_password`) and a string that is no backup
    /// (`backup_not_backup`). These are the very errors of `decrypt_backup`,
    /// which the import of the account and the secret taken from a backup
    /// (`MessengerRuntime::identity_import_backup`, `pq_take_backup`) pass
    /// on unchanged to `map_err` of the app, and of the NIP-49 import of
    /// this service. A backup of another version is neither.
    #[tokio::test]
    async fn the_refusals_of_a_key_backup_have_their_codes() {
        let k = keys::generate();
        let vbackup =
            keys::encrypt_backup_with(&k, Some((&[7u8; 32], 1)), "the password", 4).unwrap();
        let ncryptsec = keys::encrypt_ncryptsec(&k, "the password", 8).unwrap();
        let code =
            |text: &str| error_code(&keys::decrypt_backup(text, "the password").unwrap_err());
        let wrong =
            |text: &str| error_code(&keys::decrypt_backup(text, "another one").unwrap_err());

        assert_eq!(wrong(&vbackup), Some(CODE_WRONG_PASSWORD));
        assert_eq!(wrong(&ncryptsec), Some(CODE_WRONG_PASSWORD));
        for text in [
            keys::nsec(&k),
            String::new(),
            "vbackup1qqqqqqqq".into(),
            "ncryptsec1qqqqqqqq".into(),
        ] {
            assert_eq!(code(&text), Some(CODE_NOT_A_BACKUP), "{text}");
        }
        assert_eq!(
            error_code(&keys::decrypt_ncryptsec(&vbackup, "the password").unwrap_err()),
            Some(CODE_NOT_A_BACKUP)
        );

        // Another version of the backup: refused, and not as «no backup».
        let (hrp, mut bytes) = bech32::decode(&vbackup).unwrap();
        bytes[0] = keys::BACKUP_VERSION + 1;
        let newer = bech32::encode::<bech32::Bech32>(hrp, &bytes).unwrap();
        assert!(matches!(
            keys::decrypt_backup(&newer, "the password"),
            Err(MessengerError::Invalid(_))
        ));
        assert_eq!(code(&newer), None);

        // The NIP-49 import of the service: the same code, and no identity.
        let (svc, _) = service(false).await;
        let refused = svc
            .import_ncryptsec(&ncryptsec, "another one")
            .await
            .unwrap_err();
        assert_eq!(error_code(&refused), Some(CODE_WRONG_PASSWORD));
        assert!(svc.get().await.unwrap().is_none());
        let refused = svc
            .import_ncryptsec(&vbackup, "the password")
            .await
            .unwrap_err();
        assert_eq!(error_code(&refused), Some(CODE_NOT_A_BACKUP));
    }

    /// Review round 3, m2: an import and a removal are one at a time. The
    /// key of the identity is gone (given up, a reset), the person imports
    /// their backup, and while the store writes the key the watcher of the
    /// lock — which looked before the import — removes the identity whose
    /// key is gone. The removal waits for the import: with `delete` the
    /// identity and its key go together, no key is left without an
    /// identity; with `delete_lost` the key reads by then and the identity
    /// stays.
    ///
    /// No clock in it (review round 4): inside the write the test waits
    /// until the removal either ran to its end or found the lock of the
    /// key taken and waits for its turn (`key_waits`). Without the lock on
    /// either side the removal runs to its end inside the write, and the
    /// key is then written into nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_import_and_a_removal_are_one_at_a_time() {
        for lost in [false, true] {
            let (svc, secrets) = service(false).await;
            let svc = Arc::new(svc);
            let keys = keys::generate();
            let created = svc.import_nsec(&keys::nsec(&keys)).await.unwrap();
            secrets.delete(SECRET_KEY_REF).await.unwrap();

            let removal = Arc::new(std::sync::Mutex::new(None));
            {
                let (svc, waits, removal) = (svc.clone(), svc.clone(), removal.clone());
                secrets.before_next_put(move || async move {
                    let mut removing = tokio::spawn(async move {
                        if lost {
                            svc.delete_lost().await.unwrap();
                        } else {
                            svc.delete().await.unwrap();
                        }
                    });
                    tokio::select! {
                        ended = &mut removing => ended.unwrap(),
                        _ = waits.key_waits.notified() => *removal.lock().unwrap() = Some(removing),
                    }
                });
            }
            assert_eq!(svc.import_nsec(&keys::nsec(&keys)).await.unwrap(), created);
            let removing = removal.lock().unwrap().take();
            let waited = removing.is_some();
            if let Some(removing) = removing {
                removing.await.unwrap();
            }
            assert!(waited, "the removal waited for the import to end");

            let here = svc.get().await.unwrap().is_some();
            let key = secrets.get(SECRET_KEY_REF).await.unwrap().is_some();
            assert_eq!(here, key, "a key and its identity are here together or not at all");
            assert_eq!(here, lost, "the identity whose key reads again is not a lost one");
        }
    }

    async fn chats(svc: &IdentityService) -> usize {
        messenger_store::chats::list(&svc.store, true).await.unwrap().len()
    }

    /// The key went (a reset of the lock, the demo data): the chats stay
    /// for the same key imported again, and go before another key is made
    /// or imported — another account never sees them.
    #[tokio::test]
    async fn another_key_wipes_the_data_of_the_one_before_and_the_same_key_keeps_it() {
        let (svc, _) = service(false).await;
        let a = keys::generate();
        svc.import_nsec(&keys::nsec(&a)).await.unwrap();
        assert!(!svc.take_wiped(), "a fresh store has nothing to wipe");
        messenger_store::chats::ensure_dm(&svc.store, "bb", None).await.unwrap();
        svc.delete().await.unwrap();

        // The same key keeps everything.
        svc.import_nsec(&keys::nsec(&a)).await.unwrap();
        assert!(!svc.take_wiped());
        assert_eq!(chats(&svc).await, 1);
        svc.delete().await.unwrap();

        // Another key, created: the chats go.
        let created = svc.create("pw").await.unwrap();
        assert!(svc.take_wiped());
        assert!(!svc.take_wiped(), "told once");
        assert_eq!(chats(&svc).await, 0);
        assert_eq!(
            messenger_store::account::owner(&svc.store).await.unwrap().as_deref(),
            Some(created.identity.pubkey.as_hex())
        );

        // And imported: the chats of the created one go too.
        messenger_store::chats::ensure_dm(&svc.store, "cc", None).await.unwrap();
        svc.delete().await.unwrap();
        svc.import_nsec(&keys::nsec(&a)).await.unwrap();
        assert!(svc.take_wiped());
        assert_eq!(chats(&svc).await, 0);
    }

    /// A store from before the record of its owner: the identity went with
    /// nothing written; the author of a message sent from here tells whose
    /// the data is, and with nothing to tell the data goes.
    #[tokio::test]
    async fn a_store_from_before_the_record_is_told_by_what_it_sent() {
        let (svc, _) = service(false).await;
        let a = keys::generate();
        let sent = |id: &'static str, author: String| {
            let store = svc.store.clone();
            async move {
                messenger_store::chats::ensure_dm(&store, "bb", None).await.unwrap();
                sqlx_insert_sent(&store, id, &author).await;
            }
        };
        sent("m1", a.public_key().to_hex()).await;
        svc.import_nsec(&keys::nsec(&a)).await.unwrap();
        assert!(!svc.take_wiped());
        assert_eq!(chats(&svc).await, 1);

        // Gone without a record (as before this version), another key comes.
        forget_unrecorded(&svc).await;
        svc.create("pw").await.unwrap();
        assert!(svc.take_wiped());
        assert_eq!(chats(&svc).await, 0);

        // Nothing sent: nobody is known and the data goes.
        messenger_store::chats::ensure_dm(&svc.store, "dd", None).await.unwrap();
        forget_unrecorded(&svc).await;
        svc.import_nsec(&keys::nsec(&a)).await.unwrap();
        assert!(svc.take_wiped());
        assert_eq!(chats(&svc).await, 0);
    }

    /// The identity removed as the builds before removed it: no record of the owner.
    async fn forget_unrecorded(svc: &IdentityService) {
        svc.delete().await.unwrap();
        messenger_store::settings::delete(&svc.store, messenger_store::account::KEY_OWNER).await.unwrap();
    }

    async fn sqlx_insert_sent(store: &Store, id: &str, author: &str) {
        let m = messenger_store::messages::NewMessage {
            id: id.into(),
            chat_id: "dm:bb".into(),
            wire_id: None,
            direction: "out".into(),
            status: "sent".into(),
            content_type: "text".into(),
            text: Some("hi".into()),
            envelope_json: "{}".into(),
            sender_pubkey: author.into(),
            reply_to_id: None,
            target_id: None,
            created_at: 1,
            is_hidden: false,
            outbox_local_id: None,
            media_json: None,
        };
        assert!(messenger_store::messages::insert(store, &m).await.unwrap());
    }

    #[tokio::test]
    async fn tampered_secret_is_detected() {
        let (svc, secrets) = service(false).await;
        svc.create("x").await.unwrap();
        let other = keys::generate();
        secrets.put(SECRET_KEY_REF, &other.secret_key().to_secret_bytes()).await.unwrap();
        assert!(matches!(svc.load_keys().await, Err(MessengerError::Crypto(_))));
    }

    // ─── The post-quantum secret ────────────────────────────────────────────

    async fn signed_in() -> (IdentityService, Arc<MemorySecretStore>, Keys) {
        let (svc, secrets) = service(false).await;
        let keys = keys::generate();
        svc.import_nsec(&keys::nsec(&keys)).await.unwrap();
        (svc, secrets, keys)
    }

    async fn stored(secrets: &MemorySecretStore) -> Option<Vec<u8>> {
        secrets.get(PQ_SECRET_REF).await.unwrap().map(|b| b.to_vec())
    }

    fn refusal<T: std::fmt::Debug>(r: Result<T>) -> Option<PqRefusal> {
        PqRefusal::of(&r.unwrap_err())
    }

    #[tokio::test]
    async fn the_secret_is_stored_as_37_bytes_beside_the_key_and_read_back() {
        let (svc, secrets, _) = signed_in().await;
        assert!(svc.pq().await.unwrap().is_none());
        let made = svc.pq_create().await.unwrap();
        assert_eq!(made.generation, 1);

        let raw = stored(&secrets).await.unwrap();
        assert_eq!(raw.len(), 37);
        assert_eq!(raw[0], 0x01);
        assert_eq!(&raw[1..5], &[0, 0, 0, 1]);
        assert_eq!(&raw[5..], &made.secret.to_bytes()[..]);

        let read = svc.pq().await.unwrap().unwrap();
        assert_eq!(read.generation, 1);
        assert!(read.same_secret(&made.secret));
        assert!(secrets.get(SECRET_KEY_REF).await.unwrap().is_some(), "the key stays where it was");
    }

    /// What is stored, read by what was read and not by the error: nothing,
    /// the secret, or a value that does not read — its stored form broken,
    /// or a value the store no longer decrypts (`Crypto` of the store).
    /// A store that fails otherwise is an error. A secret brought from
    /// elsewhere never takes the place of either kind that does not read
    /// (`PqRefusal::Unreadable`, nothing written); the reset of the
    /// account writes over it (`pq_install_over_unreadable`).
    #[tokio::test]
    async fn what_is_stored_is_told_by_what_was_read() {
        let (svc, secrets, _) = signed_in().await;
        assert!(matches!(svc.pq_stored().await.unwrap(), StoredPq::Nothing));
        let made = svc.pq_create().await.unwrap();
        assert!(matches!(svc.pq_stored().await.unwrap(), StoredPq::Secret(pq) if pq.same_secret(&made.secret)));
        secrets.fail_next_get(PQ_SECRET_REF);
        assert!(matches!(svc.pq_stored().await, Err(MessengerError::Storage(_))));
        secrets.put(PQ_SECRET_REF, b"broken").await.unwrap();
        assert!(matches!(svc.pq_stored().await.unwrap(), StoredPq::Unreadable));
        assert_eq!(refusal(svc.pq_install([5u8; 32], 2).await), Some(PqRefusal::Unreadable));
        assert_eq!(stored(&secrets).await.as_deref(), Some(&b"broken"[..]), "nothing was written");
        assert_eq!(svc.pq_install_over_unreadable([5u8; 32], 2).await.unwrap().generation, 2);
        secrets.spoil(PQ_SECRET_REF);
        assert!(matches!(svc.pq_stored().await.unwrap(), StoredPq::Unreadable));
        assert!(matches!(svc.pq().await, Err(MessengerError::Crypto(_))), "pq() says it as before");
        assert_eq!(refusal(svc.pq_install([6u8; 32], 3).await), Some(PqRefusal::Unreadable), "nor over a value the store no longer decrypts");
        // A store that fails says nothing of what it holds: even the reset writes nothing.
        secrets.fail_next_get(PQ_SECRET_REF);
        assert!(matches!(svc.pq_install_over_unreadable([6u8; 32], 3).await, Err(MessengerError::Storage(_))));
        assert!(matches!(svc.pq_stored().await.unwrap(), StoredPq::Unreadable));
        assert_eq!(svc.pq_install_over_unreadable([6u8; 32], 3).await.unwrap().generation, 3);
        assert!(matches!(svc.pq_stored().await.unwrap(), StoredPq::Secret(pq) if pq.generation == 3));
    }

    #[tokio::test]
    async fn a_stored_form_that_does_not_read_is_corrupt_and_names_no_byte_of_it() {
        let (svc, secrets, _) = signed_in().await;
        let good = svc.pq_create().await.unwrap().to_stored();
        let mut forms: Vec<Vec<u8>> = vec![Vec::new(), good[..36].to_vec(), [&good[..], &[9]].concat()];
        let mut version = good.to_vec();
        version[0] = 0x02;
        forms.push(version);
        let mut zero = good.to_vec();
        zero[1..5].copy_from_slice(&[0; 4]);
        forms.push(zero);
        for form in forms {
            secrets.put(PQ_SECRET_REF, &form).await.unwrap();
            let e = svc.pq().await.unwrap_err();
            assert!(matches!(e, MessengerError::Crypto(_)), "{e}");
            assert_eq!(e.to_string(), "crypto error: identity.pq: the stored secret is corrupt");
            // Nothing is made over it, nor anew from an unknown generation…
            assert!(matches!(svc.pq_create().await, Err(MessengerError::Crypto(_))));
            assert!(matches!(svc.pq_reset().await, Err(MessengerError::Crypto(_))));
        }
        // …nor brought from elsewhere; the reset of the account takes its place.
        assert_eq!(refusal(svc.pq_install([5u8; 32], 4).await), Some(PqRefusal::Unreadable));
        let brought = svc.pq_install_over_unreadable([5u8; 32], 4).await.unwrap();
        assert_eq!(brought.generation, 4);
        assert_eq!(svc.pq().await.unwrap().unwrap().generation, 4);
    }

    #[tokio::test]
    async fn create_refuses_a_second_secret() {
        let (svc, _, _) = signed_in().await;
        let first = svc.pq_create().await.unwrap();
        assert_eq!(refusal(svc.pq_create().await), Some(PqRefusal::Exists));
        assert!(svc.pq().await.unwrap().unwrap().same_secret(&first.secret), "the first one stays");
    }

    #[tokio::test]
    async fn install_stores_a_secret_when_none_is_stored() {
        let (svc, _, _) = signed_in().await;
        let pq = svc.pq_install([1u8; 32], 3).await.unwrap();
        assert_eq!(pq.generation, 3);
        let read = svc.pq().await.unwrap().unwrap();
        assert_eq!(read.generation, 3);
        assert_eq!(&read.secret.to_bytes()[..], &[1u8; 32]);
    }

    #[tokio::test]
    async fn install_of_a_greater_generation_replaces_the_secret() {
        let (svc, _, _) = signed_in().await;
        svc.pq_create().await.unwrap();
        svc.pq_install([2u8; 32], 2).await.unwrap();
        let read = svc.pq().await.unwrap().unwrap();
        assert_eq!(read.generation, 2);
        assert_eq!(&read.secret.to_bytes()[..], &[2u8; 32]);
    }

    #[tokio::test]
    async fn install_of_the_same_secret_under_the_same_generation_changes_nothing() {
        let (svc, _, _) = signed_in().await;
        svc.pq_install([3u8; 32], 5).await.unwrap();
        let before = svc.pq_changes();
        let again = svc.pq_install([3u8; 32], 5).await.unwrap();
        assert_eq!(again.generation, 5);
        assert_eq!(svc.pq_changes(), before, "nothing was written");
    }

    #[tokio::test]
    async fn install_of_another_secret_under_the_same_generation_is_refused() {
        let (svc, _, _) = signed_in().await;
        svc.pq_install([3u8; 32], 5).await.unwrap();
        assert_eq!(refusal(svc.pq_install([4u8; 32], 5).await), Some(PqRefusal::Conflict));
        assert_eq!(&svc.pq().await.unwrap().unwrap().secret.to_bytes()[..], &[3u8; 32]);
    }

    #[tokio::test]
    async fn install_of_a_lower_generation_is_refused() {
        let (svc, _, _) = signed_in().await;
        svc.pq_install([3u8; 32], 5).await.unwrap();
        assert_eq!(refusal(svc.pq_install([3u8; 32], 4).await), Some(PqRefusal::Stale));
        assert_eq!(refusal(svc.pq_install([9u8; 32], 1).await), Some(PqRefusal::Stale));
        assert!(matches!(svc.pq_install([9u8; 32], 0).await, Err(MessengerError::Invalid(_))));
        let read = svc.pq().await.unwrap().unwrap();
        assert_eq!((read.generation, read.secret.to_bytes()[0]), (5, 3));
    }

    #[tokio::test]
    async fn the_refusals_are_told_apart_and_from_other_errors() {
        for r in PqRefusal::ALL {
            assert_eq!(PqRefusal::of(&r.error("x")), Some(r));
        }
        assert_eq!(PqRefusal::of(&MessengerError::Invalid("pq_existsx: y".into())), None);
        assert_eq!(PqRefusal::of(&MessengerError::Other("pq_exists: y".into())), None);
        assert_eq!(PqRefusal::of(&MessengerError::NotLoggedIn), None);
    }

    #[tokio::test]
    async fn reset_raises_the_generation_and_changes_the_secret() {
        let (svc, _, _) = signed_in().await;
        let first = svc.pq_reset().await.unwrap();
        assert_eq!(first.generation, 1, "none stored: the first generation");
        let second = svc.pq_reset().await.unwrap();
        assert_eq!(second.generation, 2);
        assert!(!second.same_secret(&first.secret));
        let read = svc.pq().await.unwrap().unwrap();
        assert_eq!(read.generation, 2);
        assert!(read.same_secret(&second.secret));
        assert!(!read.same_secret(&first.secret), "the old one is gone");
        // The old one, brought back by a device that kept it, is refused.
        assert_eq!(refusal(svc.pq_install(*first.secret.to_bytes(), 1).await), Some(PqRefusal::Stale));
    }

    async fn earlier(svc: &IdentityService) -> Vec<(u32, u8)> {
        svc.pq_earlier().await.unwrap().iter().map(|pq| (pq.generation, pq.secret.to_bytes()[0])).collect()
    }

    /// Decision D21: what a greater generation or a reset replaces stays
    /// to open with, the latest two, and is never the secret again.
    #[tokio::test]
    async fn a_replaced_secret_is_kept_to_open_with_the_latest_two_and_never_becomes_the_secret_again() {
        let (svc, secrets, _) = signed_in().await;
        assert!(earlier(&svc).await.is_empty());
        svc.pq_install([1u8; 32], 1).await.unwrap();
        assert!(earlier(&svc).await.is_empty(), "the first secret replaced nothing");
        assert!(secrets.get(PQ_EARLIER_REF).await.unwrap().is_none());

        // The same secret brought again replaces nothing.
        svc.pq_install([1u8; 32], 1).await.unwrap();
        assert!(earlier(&svc).await.is_empty());

        svc.pq_install([2u8; 32], 2).await.unwrap();
        assert_eq!(earlier(&svc).await, vec![(1, 1)]);
        assert_eq!(secrets.get(PQ_EARLIER_REF).await.unwrap().unwrap().len(), 2 + 44);

        let third = svc.pq_reset().await.unwrap();
        assert_eq!(third.generation, 3);
        assert_eq!(earlier(&svc).await, vec![(2, 2), (1, 1)]);

        // The third replacement drops the oldest.
        let fourth = svc.pq_reset().await.unwrap();
        let kept = svc.pq_earlier().await.unwrap();
        assert_eq!(kept.iter().map(|pq| pq.generation).collect::<Vec<_>>(), vec![3, 2]);
        assert!(kept[0].same_secret(&third.secret));
        assert_eq!(secrets.get(PQ_EARLIER_REF).await.unwrap().unwrap().len(), 2 + 44 * EARLIER_MAX);

        // The secret of the device is the last one alone, and an earlier
        // one brought back is refused as before.
        let read = svc.pq().await.unwrap().unwrap();
        assert!(read.generation == 4 && read.same_secret(&fourth.secret));
        assert_eq!(refusal(svc.pq_install([2u8; 32], 2).await), Some(PqRefusal::Stale));
        assert_eq!(refusal(svc.pq_install(*third.secret.to_bytes(), 3).await), Some(PqRefusal::Stale));
    }

    /// Two devices made a secret each under one generation: the one the
    /// account settled on takes the place of the other on its word alone
    /// (`pq_install_settled`), and the other stays to open with — a plain
    /// install refuses it as before.
    #[tokio::test]
    async fn the_secret_the_account_settled_on_takes_the_place_of_one_of_the_same_generation_which_stays_to_open_with() {
        // Two secrets of generation 1, told apart by the rule of their keys.
        let key_of = |b: [u8; 32]| *AccountSecret::from_bytes(b).kem().public_key().as_bytes();
        let (a, b) = ([7u8; 32], [8u8; 32]);
        let (stands, yields) = match messenger_store::pq_keys::outranks(&key_of(a), &key_of(b)) {
            true => (a, b),
            false => (b, a),
        };
        // The device made the one that yields.
        let (svc, _, _) = signed_in().await;
        svc.pq_install(yields, 1).await.unwrap();
        let changes = svc.pq_changes();
        assert_eq!(refusal(svc.pq_install(stands, 1).await), Some(PqRefusal::Conflict));
        assert_eq!(refusal(svc.pq_install_over_unreadable(stands, 1).await), Some(PqRefusal::Conflict));
        assert!(earlier(&svc).await.is_empty());
        assert_eq!(svc.pq_changes(), changes, "nothing was written");

        let settled = svc.pq_install_settled(stands, 1).await.unwrap();
        assert_eq!(settled.generation, 1);
        let read = svc.pq().await.unwrap().unwrap();
        assert!(read.generation == 1 && *read.secret.to_bytes() == stands);
        let kept = svc.pq_earlier().await.unwrap();
        assert_eq!(kept.len(), 1, "the secret this device made is kept");
        assert!(kept[0].generation == 1 && *kept[0].secret.to_bytes() == yields);
        assert_eq!(svc.pq_changes(), changes + 1);

        // The same one again changes nothing; a lower generation is stale.
        svc.pq_install_settled(stands, 1).await.unwrap();
        assert_eq!(svc.pq_changes(), changes + 1);
        assert_eq!(svc.pq_earlier().await.unwrap().len(), 1);
        svc.pq_install([9u8; 32], 2).await.unwrap();
        assert_eq!(refusal(svc.pq_install_settled(stands, 1).await), Some(PqRefusal::Stale));
    }

    /// The rule is checked where the secret is written, whatever the
    /// caller believed: a brought secret whose key yields to the stored
    /// one is refused and nothing moves; and a store that fails at that
    /// read is an error, never «nothing stored».
    #[tokio::test]
    async fn a_settled_install_checks_the_rule_itself_against_what_is_stored() {
        let key_of = |b: [u8; 32]| *AccountSecret::from_bytes(b).kem().public_key().as_bytes();
        let (a, b) = ([7u8; 32], [8u8; 32]);
        let (stands, yields) = match messenger_store::pq_keys::outranks(&key_of(a), &key_of(b)) {
            true => (a, b),
            false => (b, a),
        };
        let (svc, secrets, _) = signed_in().await;
        svc.pq_install(stands, 1).await.unwrap();
        let changes = svc.pq_changes();
        assert_eq!(refusal(svc.pq_install_settled(yields, 1).await), Some(PqRefusal::Conflict));
        assert_eq!(*svc.pq().await.unwrap().unwrap().secret.to_bytes(), stands);
        assert!(earlier(&svc).await.is_empty());
        assert_eq!(svc.pq_changes(), changes, "nothing was written");

        // The store fails as the secret is read under the lock: an error,
        // and what is stored is as it was.
        secrets.fail_next_get(PQ_SECRET_REF);
        let failed = svc.pq_install_settled(yields, 1).await;
        assert!(failed.is_err() && refusal(failed).is_none(), "an error of the store, not a refusal");
        assert_eq!(*svc.pq().await.unwrap().unwrap().secret.to_bytes(), stands);

        // A secret of which no record was ever signed gives way to the one
        // a copy of the account brought, whichever key stands — on the
        // word of the caller — and stays to open with.
        assert_eq!(*svc.pq_install_over_unsigned(yields, 1).await.unwrap().secret.to_bytes(), yields);
        let kept = svc.pq_earlier().await.unwrap();
        assert!(kept.len() == 1 && *kept[0].secret.to_bytes() == stands);
    }

    #[tokio::test]
    async fn an_earlier_secret_goes_after_thirty_days_and_one_that_does_not_read_is_none() {
        let (svc, secrets, _) = signed_in().await;
        svc.pq_install([1u8; 32], 1).await.unwrap();
        svc.pq_install([2u8; 32], 2).await.unwrap();
        let at = now().secs();
        let changes = svc.pq_changes();
        assert!(!svc.prune_earlier_at(at + EARLIER_SECS - 60).await.unwrap());
        assert_eq!((earlier(&svc).await, svc.pq_changes()), (vec![(1, 1)], changes));
        assert!(svc.prune_earlier_at(at + EARLIER_SECS + 60).await.unwrap());
        assert!(earlier(&svc).await.is_empty());
        assert!(secrets.get(PQ_EARLIER_REF).await.unwrap().is_none(), "nothing is left in the store");
        assert!(svc.pq_changes() > changes, "whoever opens reads the keys again");
        assert_eq!(svc.pq().await.unwrap().unwrap().generation, 2, "the secret itself has no term");

        // A stored form that does not read: no earlier secret, no error,
        // and the next replacement starts the list anew.
        for junk in [&[][..], &[0x02, 0][..], &[0x01, 1, 9][..], &[0x01, 3][..]] {
            secrets.put(PQ_EARLIER_REF, junk).await.unwrap();
            assert!(earlier(&svc).await.is_empty());
        }
        assert!(svc.pq_prune_earlier().await.unwrap(), "what does not read is removed");
        assert!(secrets.get(PQ_EARLIER_REF).await.unwrap().is_none());
        secrets.put(PQ_EARLIER_REF, &[0xff; 7]).await.unwrap();
        svc.pq_reset().await.unwrap();
        assert_eq!(earlier(&svc).await, vec![(2, 2)]);

        // Over a secret that does not read nothing is kept: there is nothing to keep.
        secrets.put(PQ_SECRET_REF, &[0x01, 2, 3]).await.unwrap();
        svc.pq_install_over_unreadable([9u8; 32], 7).await.unwrap();
        assert_eq!(earlier(&svc).await, vec![(2, 2)]);
    }

    /// The earlier secrets stored as a value no key of the device opens
    /// (`Crypto` of the store): no earlier secret and no error — opening,
    /// and the handler's bundle, go on with the secret of now — and the
    /// prune removes it. A store that fails (`Storage`: a host whose vault
    /// waits for a replaced key) is the error, and the prune removes
    /// nothing.
    #[tokio::test]
    async fn earlier_secrets_no_key_opens_are_none_and_go_at_the_prune() {
        let (svc, secrets, _) = signed_in().await;
        svc.pq_install([1u8; 32], 1).await.unwrap();
        svc.pq_install([2u8; 32], 2).await.unwrap();
        assert_eq!(earlier(&svc).await, vec![(1, 1)]);

        secrets.fail_next_get(PQ_EARLIER_REF);
        assert!(matches!(svc.pq_earlier().await, Err(MessengerError::Storage(_))));
        secrets.fail_next_get(PQ_EARLIER_REF);
        assert!(matches!(svc.pq_prune_earlier().await, Err(MessengerError::Storage(_))));
        assert_eq!(earlier(&svc).await, vec![(1, 1)], "nothing went");

        secrets.spoil(PQ_EARLIER_REF);
        assert!(svc.pq_earlier().await.unwrap().is_empty());
        let changes = svc.pq_changes();
        assert!(svc.pq_prune_earlier().await.unwrap(), "what no key opens is removed");
        assert!(svc.pq_changes() > changes);
        assert!(secrets.get(PQ_EARLIER_REF).await.unwrap().is_none());

        // Spoilt again, a replacement starts the list anew over it.
        svc.pq_install([3u8; 32], 3).await.unwrap();
        secrets.spoil(PQ_EARLIER_REF);
        svc.pq_install([4u8; 32], 4).await.unwrap();
        assert_eq!(earlier(&svc).await, vec![(3, 3)]);
    }

    #[tokio::test]
    async fn the_earlier_secrets_go_with_the_key_and_are_never_another_keys() {
        let (svc, secrets, keys) = signed_in().await;
        svc.pq_install([1u8; 32], 1).await.unwrap();
        svc.pq_reset().await.unwrap();
        let kept = secrets.get(PQ_EARLIER_REF).await.unwrap().unwrap().to_vec();
        svc.delete().await.unwrap();
        assert!(secrets.get(PQ_EARLIER_REF).await.unwrap().is_none());
        assert!(matches!(svc.pq_earlier().await, Err(MessengerError::NotLoggedIn)));
        // Left behind by a removal that did not finish: another key never sees them.
        secrets.put(PQ_EARLIER_REF, &kept).await.unwrap();
        svc.import_nsec(&keys::nsec(&keys::generate())).await.unwrap();
        assert!(secrets.get(PQ_EARLIER_REF).await.unwrap().is_none());
        assert!(earlier(&svc).await.is_empty());
        let _ = keys;
    }

    #[tokio::test]
    async fn delete_takes_the_secret_with_the_key() {
        let (svc, secrets, keys) = signed_in().await;
        svc.pq_create().await.unwrap();
        let before = svc.pq_changes();
        svc.delete().await.unwrap();
        assert!(stored(&secrets).await.is_none());
        assert!(svc.pq_changes() > before);
        // The same key imported again starts without one.
        svc.import_nsec(&keys::nsec(&keys)).await.unwrap();
        assert!(svc.pq().await.unwrap().is_none());
    }

    /// The identity removed with its key; its secret left behind.
    async fn outlive(svc: &IdentityService, secrets: &MemorySecretStore, kept: &[u8]) {
        svc.delete().await.unwrap();
        secrets.put(PQ_SECRET_REF, kept).await.unwrap();
    }

    /// A secret the store still holds when a key comes (one that outlived its
    /// row) is the recorded owner's: the same key keeps it, another key,
    /// imported or made, never sees it.
    #[tokio::test]
    async fn another_key_takes_the_secret_of_the_one_before_and_the_same_key_keeps_it() {
        let (svc, secrets, a) = signed_in().await;
        let kept = svc.pq_install([7u8; 32], 2).await.unwrap().to_stored();

        // The same key: kept.
        outlive(&svc, &secrets, &kept[..]).await;
        svc.import_nsec(&keys::nsec(&a)).await.unwrap();
        let read = svc.pq().await.unwrap().unwrap();
        assert_eq!((read.generation, read.secret.to_bytes()[0]), (2, 7));

        // Another key, imported: gone before its key is written.
        outlive(&svc, &secrets, &kept[..]).await;
        svc.import_nsec(&keys::nsec(&keys::generate())).await.unwrap();
        assert!(svc.take_wiped());
        assert!(stored(&secrets).await.is_none());
        assert!(svc.pq().await.unwrap().is_none());

        // Another key, made: gone as well.
        outlive(&svc, &secrets, &kept[..]).await;
        svc.create("pw").await.unwrap();
        assert!(stored(&secrets).await.is_none());

        // Nobody recorded (a store from before the record): gone.
        outlive(&svc, &secrets, &kept[..]).await;
        messenger_store::settings::delete(&svc.store, messenger_store::account::KEY_OWNER).await.unwrap();
        svc.import_nsec(&keys::nsec(&a)).await.unwrap();
        assert!(stored(&secrets).await.is_none());
    }

    #[tokio::test]
    async fn without_an_identity_every_pq_call_is_not_logged_in() {
        let (svc, secrets) = service(false).await;
        assert!(matches!(svc.pq().await, Err(MessengerError::NotLoggedIn)));
        assert!(matches!(svc.pq_create().await, Err(MessengerError::NotLoggedIn)));
        assert!(matches!(svc.pq_install([1u8; 32], 1).await, Err(MessengerError::NotLoggedIn)));
        assert!(matches!(svc.pq_reset().await, Err(MessengerError::NotLoggedIn)));
        assert!(stored(&secrets).await.is_none(), "nothing written");
    }

    #[tokio::test]
    async fn a_closed_store_reads_and_writes_no_secret() {
        let (svc, secrets, _) = signed_in().await;
        svc.pq_create().await.unwrap();
        secrets.set_unlocked(false);
        assert!(matches!(svc.pq().await, Err(MessengerError::SecretsLocked)));
        assert!(matches!(svc.pq_install([1u8; 32], 9).await, Err(MessengerError::SecretsLocked)));
        assert!(matches!(svc.pq_reset().await, Err(MessengerError::SecretsLocked)));
    }

    #[tokio::test]
    async fn the_debug_of_the_secret_names_its_generation_alone() {
        let (svc, _, _) = signed_in().await;
        let pq = svc.pq_install([0xab; 32], 6).await.unwrap();
        let text = format!("{pq:?}");
        assert_eq!(text, "PqIdentity { generation: 6, .. }");
        assert!(!text.contains("abab"));
    }

}
