// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The post-quantum secret of the account on its way (task 2д-2 of
//! internal/pq-plan.md; internal/messenger-wire.md §2a, «Секрет: включить,
//! принять, сбросить»): turned on, handed to another holder, taken from
//! one, made anew, and what this device knows of the copies of it.
//!
//! - **Turned on** (decision D27: for everyone, with no switch; it took
//!   the place of D6): by itself, in the loop of the session of a runtime
//!   whose host said so (`MessengerConfig::pq_auto`, the app;
//!   [`crate::pqkeys::enable`]), on a device that stores no secret and
//!   knows of no record of its account — a new account right after it was
//!   made, an account of before after the update. The same flow on the
//!   word of the person ([`MessengerRuntime::pq_enable`]) stays for a
//!   page that wants an answer now. The relays are asked for the record of
//!   the account first, now and not from memory: a record there means
//!   another device turned the protection on, and this one is to be
//!   confirmed, not given a second secret; relays that cannot be asked
//!   mean «later» (asked again after a growing gap, and when a relay
//!   connects), and nothing is created blind; a stored secret that does
//!   not read is never written over without the person. There is no
//!   turning off: a published key is what the peers seal to from then on
//!   (decision D4), and a device that forgot its secret could not read
//!   them.
//! - **Two devices at once**: both may ask before either published, and
//!   each makes a secret of generation 1. One of the two keys stands for
//!   everybody by a rule of the keys alone
//!   (`messenger_store::pq_keys::outranks`): the device whose key stands
//!   stays the holder and writes its record over the other's; the other
//!   is to be confirmed, keeps its secret, and when it takes the secret
//!   that stands ([`MessengerRuntime::pq_adopt`]) its own joins the
//!   earlier ones (decision D21) and goes on opening what was sealed to
//!   it. Nothing either device holds is thrown away.
//! - **Handed on** ([`MessengerRuntime::pq_holding`]): the secret leaves
//!   this device (a device link, the escrow of the twelve words, a key
//!   backup) only while the device is its rightful holder, `Ready` or
//!   `Unpublished`. A device to be confirmed hands on nothing, and says
//!   so, whether or not it still holds an older secret.
//! - **Taken** ([`MessengerRuntime::pq_adopt`]): a secret another holder
//!   brought is checked against the record of the account as the relays
//!   give it now, when they can be reached: under the record's generation
//!   it must be the record's key, and it is never below the record. What
//!   does not agree is not installed and named (`pq_generation_conflict`,
//!   `pq_generation_stale`); the account itself is none the worse.
//! - **Made anew** ([`MessengerRuntime::pq_reset_account`]): a fresh
//!   secret one generation above the greater of the secret held and the
//!   record of the account, on the word of the person and only after the
//!   relays answered what the record is: a generation chosen without the
//!   record would be one the peers refuse. It is also the way out of a
//!   stored secret that no longer reads. What was sealed to the old key
//!   and not yet opened on this device stays closed for good.
//! - **Known copies** ([`MessengerRuntime::pq_status`]): whether this
//!   device holds the secret, and which generation the last key backup
//!   kept from here and the last escrow of the twelve words written here
//!   carried. Only what this device did itself: a backup made elsewhere
//!   is not known here. A key backup counts on the word of the person
//!   alone ([`MessengerRuntime::pq_backup_kept`], the tick «I have saved
//!   it»), or when the secret was taken from one; one only made is no
//!   copy. Copies of a secret the account does not stand for (a device to
//!   be confirmed that keeps its own) carry nothing of the account's. The
//!   screen reads it before a logout and before a reset of the lock, both
//!   of which take the secret off this device with the key
//!   (`IdentityService::delete`). The page is told when they change
//!   ([`UI_EVENT_PQ_COPIES`]).
//! - **Where the secret came from** ([`PqOrigin`], `PqStatus::origin`):
//!   made here, or brought by a device link, the twelve words or a key
//!   backup. Kept beside the store of this device, never on the wire. A
//!   device that made the secret is the one that owes the account a copy
//!   of it; one that was brought it knows that a copy exists.

use std::time::Duration;

use messenger_core::traits::SystemClock;
use messenger_core::{Clock, MessengerError, PubKey, Result, Scope};
use messenger_identity::{keys, Identity, PqRefusal, StoredPq};
use messenger_ingress::filters;
use messenger_store::{pq_keys, settings};
use serde::Serialize;
use veydan_pq::AccountSecret;

use crate::pqkeys::enable::Decided;
use crate::pqkeys::{state_of, Mine, PqState, FETCH_PATIENCE};
use crate::{tempkey, MessengerRuntime};
use messenger_core::traits::UiEvent;
use messenger_identity::PqIdentity;

/// What this device knows of the copies of the secret changed — a key
/// backup made here was said to be kept or one was taken here, the module
/// that writes the escrow of the twelve words told what it carries now or
/// that the words of this device were replaced elsewhere
/// ([`MessengerRuntime::pq_escrow_replaced`]: `escrow_generation` null), or
/// the copies were forgotten: `{"backup_generation", "escrow_generation",
/// "copies_forgotten"}`, as [`PqStatus`] names them. The page reads the
/// status again.
pub const UI_EVENT_PQ_COPIES: &str = "pq.copies";

/// How this device got the secret of the generation it holds
/// ([`PqStatus::origin`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqOrigin {
    /// Made here: turned on (by itself or by the person) or made anew.
    Created,
    /// Brought by another device of the account (a device link).
    Link,
    /// Read from the escrow of the twelve words.
    Words,
    /// Read from a key backup (`vbackup1…`).
    Backup,
}

/// [`PqStatus::origin`] of a secret whose road this device does not know:
/// held from a build before the mark, or taken by a caller that named no
/// road.
pub const ORIGIN_UNKNOWN: &str = "unknown";

impl PqOrigin {
    pub const fn word(self) -> &'static str {
        match self {
            PqOrigin::Created => "created",
            PqOrigin::Link => "link",
            PqOrigin::Words => "words",
            PqOrigin::Backup => "backup",
        }
    }

    fn of_word(word: &str) -> Option<Self> {
        [PqOrigin::Created, PqOrigin::Link, PqOrigin::Words, PqOrigin::Backup].into_iter().find(|o| o.word() == word)
    }
}

/// How this device got the secret it holds: `{"fp", "origin"}`, the
/// fingerprint of the secret (its generation and the hash of its key) the
/// mark is of. Of the account: wiped with it. Local, never on the wire.
const KEY_ORIGIN: &str = "pq.origin";

/// What names the key of a secret where no secret may lie (the card of a
/// device in the sync vault, the note of what an escrow carries): `hex
/// sha256` of the ML-KEM key the secret gives. That key is the one a
/// record of the account carries, so nothing is in the mark that the
/// relays do not show.
pub fn key_mark(secret: &[u8; 32]) -> String {
    key_mark_of(AccountSecret::from_bytes(*secret).kem().public_key())
}

/// [`key_mark`] by the key itself.
pub(crate) fn key_mark_of(key: &veydan_pq::KemPublicKey) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(key.as_bytes()))
}

fn mine_of(pq: &PqIdentity) -> Mine {
    Mine { generation: pq.generation, key: pq.secret.kem().public_key().clone() }
}

/// The road `pq` came to this device by is kept (`None`: not known — the
/// mark of a secret held before goes).
pub(crate) async fn note_origin(store: &messenger_store::Store, pq: &PqIdentity, origin: Option<PqOrigin>) -> Result<()> {
    match origin {
        Some(origin) => {
            let mark = serde_json::json!({ "fp": mine_of(pq).fingerprint(), "origin": origin.word() });
            settings::set(store, KEY_ORIGIN, &mark.to_string()).await
        }
        None => settings::delete(store, KEY_ORIGIN).await,
    }
}

/// The road the secret `mine` came by, when the mark kept is of it.
async fn origin_of(store: &messenger_store::Store, mine: &Mine) -> Result<Option<PqOrigin>> {
    let Some(mark) = settings::get(store, KEY_ORIGIN).await? else { return Ok(None) };
    let Ok(mark) = serde_json::from_str::<serde_json::Value>(&mark) else { return Ok(None) };
    if mark["fp"].as_str() != Some(mine.fingerprint().as_str()) {
        return Ok(None);
    }
    Ok(mark["origin"].as_str().and_then(PqOrigin::of_word))
}

/// The words of a refusal, each the start of a `MessengerError::Invalid`
/// (`"<code>: …"`), as `messenger_identity::PqRefusal` writes its own.
pub mod code {
    /// The account has a key record and this device does not hold its
    /// secret: the device is to be confirmed by one that does, or the
    /// secret made anew. Nothing was created.
    pub const NEEDS_CONFIRM: &str = "pq_needs_confirm";
    /// The relays could not be asked for the record of the account: try
    /// again. Nothing was created.
    pub const RELAYS_UNREACHABLE: &str = "pq_relays_unreachable";
    /// The account has no post-quantum secret: there is nothing to make
    /// anew or to hand on.
    pub const OFF: &str = "pq_off";
    /// A reset without the word of the person ([`super::RESET_WORD`]).
    pub const RESET_UNCONFIRMED: &str = "pq_reset_unconfirmed";
    /// The secret brought is of a generation below the account's.
    pub const STALE: &str = "pq_generation_stale";
    /// The secret brought is another one than the account's under the
    /// same generation.
    pub const CONFLICT: &str = "pq_generation_conflict";
    /// A secret is here already (`pq_create` of the identity).
    pub const EXISTS: &str = "pq_exists";
    /// What this device stores as the secret of the account does not
    /// read: it is replaced by a secret another holder brings, or made
    /// anew by a reset.
    pub const UNREADABLE: &str = "pq_unreadable";
    /// A key backup brought for its secret alone is of another account
    /// than the one on this device. Nothing was taken.
    pub const BACKUP_OTHER_ACCOUNT: &str = "pq_backup_other_account";
    /// A key backup brought for its secret alone carries none (an
    /// `ncryptsec1…`). Nothing was taken.
    pub const BACKUP_NO_SECRET: &str = "pq_backup_no_secret";
    /// The account came from its key backup and the secret the backup
    /// carries did not go in — an error of this device (its store), not a
    /// word of the record of the account. The account is imported; the
    /// secret is taken from the same string again
    /// ([`super::MessengerRuntime::pq_take_backup`]). Never an error of a
    /// command: the word of `pq` in the answer of an import.
    pub const BACKUP_SECRET_FAILED: &str = "pq_backup_secret_failed";
    /// A home relay of the account is connected and does not answer about
    /// its key record (or has not connected yet): the turning on and a
    /// reset are not decided without it. The text names the relays, by
    /// their address without its key; the page offers to turn them off.
    /// Nothing was made.
    pub const RELAY_SILENT: &str = "pq_relay_silent";
    /// The secret brought is another one than the secret of this device
    /// under the same generation, and the key of this device is the one
    /// that stands (`messenger_store::pq_keys::outranks`): the brought one
    /// yields. Nothing was taken; whoever keeps a copy of the brought one
    /// (the escrow of the twelve words) may write the secret of this
    /// device over it.
    pub const YIELDS: &str = "pq_generation_yields";
    /// A QR given for the check of the safety code of a pair is not the
    /// code of now: another pair's, one of a key that changed since, or no
    /// safety code at all (`MessengerRuntime::pq_verify`). Nothing was
    /// written.
    pub const CODE_MISMATCH: &str = "pq_code_mismatch";
    /// There is no safety code to check: a protection key of the pair (the
    /// person's, or the record of my account) is not here. Nothing was
    /// written.
    pub const NO_CODE: &str = "pq_no_code";
    /// This device's protection is not ready (not `Ready`: no secret, a
    /// record of my account it does not hold, or its own record not back
    /// yet): my side of a safety code would be the record of my account as
    /// the relays brought it, which whoever has my nsec can replace — the
    /// code would vouch for their key. Confirm the device first. Nothing
    /// was written.
    pub const DEVICE_NOT_READY: &str = "pq_device_not_ready";
    /// The person says a key backup is kept that no longer carries what
    /// this device would put in one now: the secret it holds changed since
    /// the backup was made (made anew, replaced by another under the same
    /// generation, or this device is to be confirmed now), or it holds one
    /// now that the backup lacks ([`super::MessengerRuntime::pq_backup_kept`]).
    /// Nothing was noted: a new backup is made.
    pub const BACKUP_STALE: &str = "pq_backup_stale";

    pub const ALL: [&str; 17] = [
        NEEDS_CONFIRM,
        RELAYS_UNREACHABLE,
        OFF,
        RESET_UNCONFIRMED,
        STALE,
        CONFLICT,
        EXISTS,
        UNREADABLE,
        BACKUP_OTHER_ACCOUNT,
        BACKUP_NO_SECRET,
        BACKUP_SECRET_FAILED,
        RELAY_SILENT,
        YIELDS,
        CODE_MISMATCH,
        NO_CODE,
        DEVICE_NOT_READY,
        BACKUP_STALE,
    ];
}

/// What [`MessengerRuntime::pq_reset_account`] takes as the word of the
/// person: the page passes it only after the person confirmed the reset
/// in so many words.
pub const RESET_WORD: &str = "reset";

/// The name of a relay as the questions of the session give it
/// (`RelayPool::fetch_answered_by`): no key or query, no trailing slash, in
/// small letters. One name on both sides of a comparison of relays.
pub(crate) fn relay_name(url: &str) -> String {
    let base = url.split(['?', '#']).next().unwrap_or(url);
    base.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// Why the person makes the secret anew
/// ([`MessengerRuntime::pq_reset_account_for`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqResetReason {
    /// The secret may be in other hands: what lay under it is no longer
    /// closed by it, and the sync vault says so until it is made anew
    /// ([`PqVaultKeys::leak_before`], internal/cloud-recovery.md 14.2).
    Leak,
    /// Every device that held it is gone, or what is stored does not
    /// read: nobody else has it.
    Lost,
}

impl PqResetReason {
    /// `lost` is the one word that says the secret is in no other hands;
    /// no word and any other word count as a leak, the careful answer.
    pub fn of(word: Option<&str>) -> PqResetReason {
        match word {
            Some("lost") => PqResetReason::Lost,
            _ => PqResetReason::Leak,
        }
    }
}

/// The generation the last reset for a leak made on this device (absent:
/// none was). Of the account: wiped with it.
const KEY_RESET_LEAK_GEN: &str = "pq.reset_leak_gen";

/// The generation of the secret the last key backup known here carried
/// (`0`: one without it): a backup made here that the person said is kept
/// ([`MessengerRuntime::pq_backup_kept`]), or the one the secret was taken
/// from. Never set when a backup is only made. Of the account: wiped with
/// it.
const KEY_BACKUP_GEN: &str = "pq.backup_gen";
/// The generation under which the copies noted here were forgotten: this
/// device took another secret under the generation it held
/// ([`MessengerRuntime::pq_adopt`]), and the copies were of the one before.
/// Gone with the next copy noted (a key backup, the escrow). Tells a device
/// whose marks were forgotten from one that never had any. Of the account:
/// wiped with it.
const KEY_COPIES_FORGOTTEN: &str = "pq.copies_forgotten";
/// The generation of the secret the last escrow of the twelve words
/// written by this device carried (`0`: written without one). Told by the
/// module that writes the escrow ([`MessengerRuntime::pq_escrow_noted`]);
/// gone, with [`KEY_ESCROW_WITHHELD`], when it tells that the words of this
/// device were replaced on another device
/// ([`MessengerRuntime::pq_escrow_replaced`]).
const KEY_ESCROW_GEN: &str = "pq.escrow_gen";
/// Why that escrow was written without the secret of an account that has
/// one (a word of the module that writes it); absent when it was not.
const KEY_ESCROW_WITHHELD: &str = "pq.escrow_withheld";

/// What the module that keeps the sync vault last told of it
/// ([`MessengerRuntime::pq_vault_noted`]), as JSON of [`PqVault`].
const KEY_VAULT: &str = "pq.vault";
/// The way of the archive of the chats as the vault notes go
/// (`messenger_groups::vault::vault_step`): `open` while it goes into a
/// vault the nsec alone opens; `closing:<T>` while the pass of `T` over the
/// groups is not done. Absent otherwise. Of the account: wiped with it.
const KEY_VAULT_OPEN: &str = "pq.vault_open";

/// One note of the vault at a time: several looks at the end of a
/// re-creation must not make the pass twice.
static VAULT_NOTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How long a call waits for the record of a new secret to come back from
/// the relays before it answers `unpublished`.
const SETTLE: Duration = if cfg!(test) { Duration::from_secs(8) } else { Duration::from_secs(10) };

/// The scrypt cost of a key backup issued here.
const BACKUP_LOG_N: u8 = if cfg!(test) { 4 } else { keys::BACKUP_LOG_N };

pub(crate) fn refusal(code: &str, what: impl std::fmt::Display) -> MessengerError {
    MessengerError::Invalid(format!("{code}: {what}"))
}

/// An error of [`MessengerRuntime::pq_ask_mine`] as the commands answer
/// it: a refusal of its own as it is, anything else «unreachable».
fn unreachable(e: MessengerError) -> MessengerError {
    if code_of(&e).is_some() {
        e
    } else {
        refusal(code::RELAYS_UNREACHABLE, e)
    }
}

/// The word of [`code`] an error starts with, if it is one of them.
pub fn code_of(e: &MessengerError) -> Option<&'static str> {
    let MessengerError::Invalid(m) = e else { return None };
    code::ALL.into_iter().find(|c| m.strip_prefix(c).is_some_and(|rest| rest.starts_with(':')))
}

/// The secret of the account as it travels: to another device, into the
/// escrow, into a backup. Wiped when dropped.
pub struct PqCarried {
    pub generation: u32,
    secret: AccountSecret,
}

impl PqCarried {
    pub fn new(generation: u32, secret: [u8; 32]) -> Self {
        Self { generation, secret: AccountSecret::from_bytes(secret) }
    }

    /// The 32 bytes, in memory that is wiped when the answer is dropped.
    pub fn secret(&self) -> impl std::ops::Deref<Target = [u8; 32]> {
        self.secret.to_bytes()
    }
}

impl std::fmt::Debug for PqCarried {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PqCarried(generation {})", self.generation)
    }
}

/// What this device may hand on of the secret of its account.
#[derive(Debug)]
pub enum PqHolding {
    /// The account has no secret as far as this device knows (`Off`).
    None,
    /// This device is a rightful holder (`Ready`, `Unpublished`).
    Secret(PqCarried),
    /// The account has a secret and this device is to be confirmed
    /// (`NeedsConfirm`), or what it stores as the secret does not read:
    /// it hands on nothing, and a copy made from it (an escrow, a backup)
    /// would lack the secret of the account. `record_gen`: the generation
    /// of the record of the account, 0 when none is known.
    Unconfirmed { record_gen: u32 },
}

/// What became of a secret brought to this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqAdopted {
    /// It is the secret of this device now (or was already).
    Installed { generation: u32 },
    /// Not installed, by the word of [`code`]: `pq_generation_stale` or
    /// `pq_generation_conflict`. The device stays as it was.
    Refused(&'static str),
}

/// The answer of [`MessengerRuntime::pq_enable`] and
/// [`MessengerRuntime::pq_reset_account`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PqEnabled {
    /// The state after the call: `ready` when the record came back from
    /// the relays in time, else `unpublished` (the device goes on
    /// publishing it by itself).
    #[serde(flatten)]
    pub state: PqState,
    /// A secret was made by this call (`false`: this device held one
    /// already and nothing was done).
    pub created: bool,
}

/// What this device knows of the secret and its copies
/// ([`MessengerRuntime::pq_status`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PqStatus {
    #[serde(flatten)]
    pub state: PqState,
    /// The secret store of this device holds a secret of the account
    /// (with `needs_confirm`: an older one, or one of a conflict).
    pub holds_secret: bool,
    /// The generation of the secret held.
    pub generation: Option<u32>,
    /// The generation of the record of the account last seen.
    pub record_generation: Option<u32>,
    /// What this device stores as the secret does not read
    /// (`pq_unreadable`): the state is told as of a device without one.
    pub unreadable: bool,
    /// How this device got the secret it holds ([`PqOrigin`]): `created`
    /// (made here: turned on or made anew), `link`, `words`, `backup`
    /// (brought), or `unknown` ([`ORIGIN_UNKNOWN`]: held from a build
    /// before the mark). `None` while it holds none. The device that made
    /// a generation is the one to make a copy of it; one that was brought
    /// it knows a copy exists.
    pub origin: Option<&'static str>,
    /// On a runtime where the protection turns on by itself
    /// (`MessengerConfig::pq_auto`), while the device is `off`: what that
    /// waits for — `waiting` (the relays are being asked, or its turn has
    /// not come), `relays_unreachable` (no home relay connected, or none
    /// answered to the end: asked again later and when one connects),
    /// `relay_silent` (a home relay does not answer about the record of
    /// the account, `enabling_relays` names it: nothing is decided without
    /// it). `None` otherwise: nothing is being turned on.
    ///
    /// And while the device is `unpublished` — the secret is made and
    /// the publication of its record waits for the home relays — what
    /// that waits for, in the same three words (round 6 of pq/enable,
    /// R6-4): `waiting` (the home relays are being asked, or the record
    /// is being written), `relays_unreachable`, `relay_silent` with
    /// `enabling_relays`. `None` once the record went where it could.
    pub enabling: Option<&'static str>,
    /// With `enabling: "relay_silent"`: the relays, by their address
    /// without its key.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub enabling_relays: Vec<String>,
    /// A key backup made on this device that the person said is kept (or
    /// the one the secret came here from), and the generation of the
    /// secret it carried (`0`: a backup without a secret). `None`: none
    /// known here. A backup that is only made counts for nothing until the
    /// person says so ([`MessengerRuntime::pq_backup_kept`]).
    pub backup_generation: Option<u32>,
    /// The account has a secret that no key backup known to this device
    /// carries: the backup the person keeps restores the key and not the
    /// secret, and a device restored from it has to be confirmed. Also
    /// while this device holds a secret the account does not stand for (it
    /// is to be confirmed, two devices made one each under one generation):
    /// what it made copies of is that secret, never the account's.
    pub backup_predates: bool,
    /// The escrow of the twelve words was written by this device (or the
    /// account came here from it), and the generation of the secret it
    /// carried (`0`: written without one). `None`: none known here — also
    /// once the words of this device were replaced on another device
    /// ([`MessengerRuntime::pq_escrow_replaced`]): what decides then is what
    /// the other devices tell of the escrow they wrote.
    pub escrow_generation: Option<u32>,
    /// That escrow does not carry the secret the account has now: the
    /// twelve words restore the key and not the secret. Also while this
    /// device holds a secret the account does not stand for, as
    /// [`Self::backup_predates`].
    pub escrow_predates: bool,
    /// The copies noted here were forgotten: this device took another
    /// secret under the generation it holds (two devices made one each, and
    /// the other's stands), the copies were of the one before, and none was
    /// noted since. A device that never noted a copy says `false`: what is
    /// missing there is not a copy that was lost.
    pub copies_forgotten: bool,
    /// Why the escrow is written without the secret although this device
    /// holds it, in a word of the module that writes it (`shares`: trusted
    /// people hold shares of the key of the twelve words, and new words
    /// issued now would go to them without it as well;
    /// `shares_unknown`: it cannot be told that nobody does). The secret
    /// then travels by another device or by the key backup only; under
    /// every word but `shares` new words would carry it.
    pub escrow_withheld: Option<String>,
    /// What the module that keeps the sync vault last told of it; `None`
    /// before it told anything (a product without the module never does).
    pub vault: Option<PqVault>,
    /// The form of this device's own keys of presence and focus
    /// (internal/messenger-wire.md §8 «Ключи при защите»): `classical` (no
    /// protection, as before), `asks` (no secret here and no relay answered
    /// yet whether the account has a record: quiet as `waits` until one
    /// does, decision M14), `hybrid` (they stand on the secret too), `waits`
    /// (to be confirmed: this device takes no part in my own presence and
    /// focus). The list of my relations is classical in every form (§3).
    pub own_sync: &'static str,
    /// How many gift wraps a key of a secret this device held before
    /// opened (decision D21; `messenger_ingress::earlier`, setting
    /// `pq.opened_earlier`, which keeps when and from whom the last came):
    /// somebody still seals to a key replaced here. `0`: none.
    pub opened_earlier: u64,
}

impl PqStatus {
    /// This device holds a secret the account does not stand for: it is to
    /// be confirmed while it keeps one of its own (an older generation, or
    /// another key under the generation of the record that outranks it).
    /// The copies it made are of that secret.
    pub fn holds_foreign(&self) -> bool {
        matches!(self.state, PqState::NeedsConfirm { .. }) && self.holds_secret
    }

    /// What the card of this device tells the other devices of the key
    /// backup known here (`veydan_sync_host` `CardCopies`): its generation,
    /// and `0` — «without the secret of the account» — while this device
    /// holds a secret the account does not stand for ([`Self::holds_foreign`]):
    /// a backup of that one is no copy of the account's under the same
    /// number.
    pub fn backup_carried(&self) -> Option<u32> {
        self.backup_generation.map(|g| if self.holds_foreign() { 0 } else { g })
    }

    /// [`Self::backup_carried`] of the escrow of the twelve words.
    pub fn escrow_carried(&self) -> Option<u32> {
        self.escrow_generation.map(|g| if self.holds_foreign() { 0 } else { g })
    }
}

/// A key backup just made ([`MessengerRuntime::pq_backup_export`]): the
/// string, and what names the secret it carries — its generation (`0`:
/// none) and the mark of its key ([`key_mark`], `None` without a secret).
/// The copy counts only once the person says it is kept, named by those
/// two ([`MessengerRuntime::pq_backup_kept`]). No secret is in the names;
/// the string is under the password and never logged.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct PqBackupMade {
    pub line: String,
    pub generation: u32,
    pub mark: Option<String>,
}

impl std::fmt::Debug for PqBackupMade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PqBackupMade(generation {})", self.generation)
    }
}

/// The sync vault the archive of the chats goes into, as the module that
/// keeps it told ([`MessengerRuntime::pq_vault_noted`];
/// internal/cloud-recovery.md 14.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct PqVault {
    /// `none`, `own`, `v1`, `rewrapped`, `v2`, `unknown`.
    pub vault: String,
    /// Closed against whoever computes the nsec later.
    pub closed: bool,
    /// Why it is not, in words.
    #[serde(default)]
    pub exposed: Vec<String>,
    /// This device is bound to a vault: its archive goes there. Not said
    /// (a note kept before the field): bound — missing never means «left».
    #[serde(default = "bound_by_default")]
    pub bound: bool,
    /// Of a closed vault made anew from another one: when, unix seconds; 0
    /// otherwise.
    #[serde(default)]
    pub moved_at: u64,
}

/// [`PqVault::bound`] of a note that does not say it.
fn bound_by_default() -> bool {
    true
}

/// `pq.vault_open` set to `value`, or taken away.
async fn keep_vault_open(store: &messenger_store::Store, value: Option<&str>) -> Result<()> {
    match value {
        Some(value) => settings::set(store, KEY_VAULT_OPEN, value).await,
        None => settings::delete(store, KEY_VAULT_OPEN).await,
    }
}

/// The mark «protected» of a chat or of a group, as a page shows it
/// ([`mark_of`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PqMark {
    /// The way of the messages is protected: what
    /// [`MessengerRuntime::pq_chat_protected`] and the view of a group say.
    pub protected: bool,
    /// The mark is shown.
    pub shown: bool,
    /// Of a chat of two, why the mark is not there while this device does
    /// its part: the newest message of the peer since both keys were here
    /// came under NIP-44 (`DmService::peer_classical`). Absent when it did
    /// not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub peer_classical: bool,
}

/// The rule of the mark, in one place for every page: it speaks of the
/// messages alone — shown when their way is protected, whatever the sync
/// vault of the account is (the owner's word, 2026-12-06, in place of the
/// letter of decision D17 of internal/pq-plan.md). A device without sync
/// shows it too. A vault this device knows to be under the passphrase of
/// before, or to have another way to its key, is a warning of its own in
/// the sync settings (`VaultStatus::warning` of the module that keeps it,
/// internal/cloud-recovery.md 14.6), never a mark hidden on every chat.
pub fn mark_of(protected: bool) -> PqMark {
    PqMark { protected, shown: protected, peer_classical: false }
}

/// The half of the passphrase v2 of the sync vault under the secret of one
/// generation ([`MessengerRuntime::pq_vault_keys`]).
pub struct PqVaultKey {
    pub generation: u32,
    secret: AccountSecret,
}

impl PqVaultKey {
    /// The 32 bytes of the label `vault/1`, in memory that is wiped when
    /// the answer is dropped.
    pub fn key(&self) -> impl std::ops::Deref<Target = [u8; 32]> {
        self.secret.derive(veydan_pq::Label::Vault)
    }
}

/// [`MessengerRuntime::pq_vault_keys`].
#[derive(Default)]
pub struct PqVaultKeys {
    /// Under the secret this device rightfully holds.
    pub current: Option<PqVaultKey>,
    /// Under the secrets of earlier generations it still keeps (decision
    /// D21), the latest first.
    pub earlier: Vec<PqVaultKey>,
    /// The generation a reset for a leak made on this device
    /// ([`PqResetReason::Leak`]): whatever lay under a secret of a
    /// generation before it may be read by who has that secret.
    pub leak_before: Option<u32>,
}

/// An account that came from a key backup.
#[derive(Debug)]
pub struct ImportedBackup {
    pub identity: Identity,
    /// What became of the secret the backup carried; `None`: it carried
    /// none (an `ncryptsec`).
    pub pq: Option<PqAdopted>,
    /// The state of the device after it, against the record of the
    /// account as the relays gave it now when they could be asked:
    /// `needs_confirm` (with the generation of the record) when the
    /// backup did not bring the secret the account has.
    pub state: PqState,
}

/// What became of the secret a key backup carried, on a device that has
/// the account already ([`MessengerRuntime::pq_take_backup`]).
#[derive(Debug)]
pub struct TakenBackup {
    /// Installed, or why the record of the account refused it.
    pub pq: PqAdopted,
    /// The state of the device after it, against the record of the
    /// account as the relays gave it now when they could be asked.
    pub state: PqState,
}

impl MessengerRuntime {
    /// Asks the relays now for the key record of my account and takes
    /// what they hold through the ratchet: the relays that answered. The
    /// relays of the session when one is connected; else those of the
    /// project on a pool of this one question (a device before its first
    /// session, a link in progress). An error when nobody could be asked
    /// or nobody answered to the end.
    ///
    /// The relays of the project are asked in place of the home relays of
    /// the account, and their «no record» says something of the account
    /// only when they are its home relays: every enabled relay of the home
    /// set of this device is among those asked (and there is one). With a
    /// relay of the person's own in the home set, or a home set left from
    /// another region, the record may live where nobody was asked: a
    /// record the project's relays do give is taken and counts, their
    /// silence is no answer at all (an error, as when nobody answered), and
    /// neither the turning on nor a reset is decided on it.
    ///
    /// The home relays of the session are asked as the loop asks them
    /// (`PqKeys::ask_home`): a home relay that is connected and did not
    /// answer to its end, or has not connected yet, makes the answer no
    /// answer for a decision of the person ([`code::RELAY_SILENT`], naming
    /// it) — for turning the protection on when nothing was found, and for
    /// a reset (`need_all`) whatever was found, since the silent one may
    /// hold a newer generation (the second re-review of the branch, 3 and
    /// 11).
    pub(crate) async fn pq_ask_mine(&self, me: &PubKey, need_all: bool) -> Result<Vec<messenger_core::RelayUrl>> {
        Ok(self.pq_ask_mine_read(me, need_all).await?.0)
    }

    /// [`Self::pq_ask_mine`], and whether the relays brought a record of
    /// the account of which none is kept here: one this build does not
    /// read (another version, another form). It is a record all the same
    /// — «seen», never «none» — and nothing is made over it.
    async fn pq_ask_mine_read(&self, me: &PubKey, need_all: bool) -> Result<(Vec<messenger_core::RelayUrl>, bool)> {
        let filter = filters::pq_key_of(me);
        let pool = self.relays().pool().await;
        // The relays of the project only when the session could ask
        // nobody: a session that asked and got a partial answer has its
        // answer, and a pool of one question on the same relays, where the
        // fast one connects first, would make one relay the whole of it
        // (the second re-review of the branch, 2).
        let asked_nobody = pool.is_silent() || pool.connected_in(&Scope::Own).await == 0;
        if !asked_nobody {
            // The one question of every decision, the automatic turning
            // on among them (`PqKeys::ask_decided`).
            let keys = self.session_keys().await.ok();
            let (answered, unread) = match self.pq.ask_decided(keys.as_ref(), me, need_all).await? {
                Decided::Answered { relays, unread } => (relays, unread),
                Decided::Silent(silent) => {
                    return Err(refusal(
                        code::RELAY_SILENT,
                        format!("the home relays {} did not answer about the key record of this account", silent.join(", ")),
                    ))
                }
            };
            return Ok((answered.iter().filter_map(|u| messenger_core::RelayUrl::parse(u)).collect(), unread));
        }
        // An empty answer counts only when every relay asked gave it: one
        // without the record answering before a slower one that holds it
        // is no «none» to decide on (the review of the branch, F3).
        let whole = |(found, answered, asked): (Vec<serde_json::Value>, Vec<messenger_core::RelayUrl>, usize)| {
            if (need_all || found.is_empty()) && answered.len() < asked {
                Err(MessengerError::Transport(format!("{} of {asked} relays answered about the key record of this account", answered.len())))
            } else {
                Ok((found, answered))
            }
        };
        let (found, answered, home) = {
            let first = MessengerError::Transport("no relay of the session connected".into());
            let Ok(relays) = self.project_relays().await else { return Err(first) };
            let keys = self.identity().load_keys().await?;
            // Every relay of the project, or the patience out: an empty
            // answer counts only when all of them gave it.
            let pool = tempkey::open_pool_all(&relays, Some(keys)).await?;
            let answer = pool.fetch_answered(&filter, &Scope::Own, FETCH_PATIENCE).await;
            pool.shutdown().await;
            let (found, answered) = answer?;
            let (found, answered) = whole((found, answered, relays.len()))?;
            (found, answered, self.home_is_among(&relays).await?)
        };
        // A record of mine never tells the page of a «changed key»: the
        // state does.
        let brought = !found.is_empty();
        self.pq.apply_found(me, found, me).await?;
        let kept = pq_keys::get(&self.store, me.as_hex()).await?.is_some();
        if !home && !kept {
            return Err(MessengerError::Transport(
                "the home relays of the account were not reached, and the relays of the project, which are not its home relays, gave no key record".into(),
            ));
        }
        Ok((answered, brought && !kept))
    }

    /// Whether the home set of this device lies within `asked`: it has an
    /// enabled relay, and every one of them is among those.
    async fn home_is_among(&self, asked: &[messenger_transport::RelayConfig]) -> Result<bool> {
        let asked: Vec<&str> = asked.iter().map(|r| r.url.as_str()).collect();
        self.home_within(&asked).await
    }

    /// Whether every enabled relay of the home set of this device is among
    /// `urls`, and there is one. Relays are compared by their name
    /// ([`relay_name`]), as the session's questions name them.
    async fn home_within(&self, urls: &[&str]) -> Result<bool> {
        let home = self.relays().enabled_of(None).await?;
        let urls: Vec<String> = urls.iter().map(|u| relay_name(u)).collect();
        Ok(!home.is_empty() && home.iter().all(|row| urls.contains(&relay_name(&row.url))))
    }

    /// The state once the record of a new secret came back, or what it is
    /// after [`SETTLE`].
    async fn pq_settled(&self, me: &PubKey) -> Result<PqState> {
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            let state = self.pq.state(me).await?;
            if state != PqState::Unpublished || tokio::time::Instant::now() >= deadline {
                return Ok(state);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The generation of the secret this device stores, and whether what
    /// it stores does not read (then no generation is known).
    async fn pq_stored(&self) -> Result<(Option<u32>, bool)> {
        match self.identity().pq().await {
            Ok(pq) => Ok((pq.map(|pq| pq.generation), false)),
            Err(MessengerError::Crypto(_)) => Ok((None, true)),
            Err(e) => Err(e),
        }
    }

    /// The state of this device, and whether what it stores as the secret
    /// does not read: then the state is the one of a device without a
    /// secret (`off`, or `needs_confirm` under the record of the account).
    async fn pq_state_now(&self, me: &PubKey) -> Result<(PqState, bool)> {
        match self.pq.state(me).await {
            Ok(state) => Ok((state, false)),
            Err(MessengerError::Crypto(_)) if self.pq_stored().await?.1 => {
                let row = pq_keys::get(&self.store, me.as_hex()).await?;
                Ok((state_of(None, row.as_ref()), true))
            }
            Err(e) => Err(e),
        }
    }

    /// The state of this device after the relays were asked for the
    /// record of the account, when they can be: what a restore or a link
    /// that brought no secret answers with, so that a device left to be
    /// confirmed is told as one.
    pub async fn pq_look(&self) -> Result<PqState> {
        let me = self.pq_me().await?;
        let _ = self.pq_ask_mine(&me, false).await;
        Ok(self.pq_state_now(&me).await?.0)
    }

    /// [`Self::pq_look`], and whether the relays answered the question
    /// now: without an answer the state is what the device believed
    /// before. A record known after the question always counts; «no
    /// record» counts only when every enabled relay of the home set of
    /// this device is among those that answered — one relay that answers
    /// while another of the home set is out of reach says nothing of the
    /// account (seventh review, F11), nor does a relay of the project
    /// outside the home set (eighth review, 2). What lifts the mark of a
    /// vault joined on silence.
    pub async fn pq_look_answered(&self) -> Result<(PqState, bool)> {
        let me = self.pq_me().await?;
        let answered = match self.pq_ask_mine(&me, false).await {
            Ok(relays) if !relays.is_empty() => {
                let urls: Vec<&str> = relays.iter().map(|r| r.as_str()).collect();
                pq_keys::get(&self.store, me.as_hex()).await?.is_some() || self.home_within(&urls).await?
            }
            _ => false,
        };
        Ok((self.pq_state_now(&me).await?.0, answered))
    }

    /// The keys of the passphrase v2 of the sync vault
    /// (internal/cloud-recovery.md 14.2): the label `vault/1` of the secret
    /// this device is a rightful holder of, and of the secrets of earlier
    /// generations it keeps. From what the device holds and knows now: no
    /// relay is asked, so an account without the protection answers at
    /// once with nothing. A device to be confirmed answers with nothing
    /// too, whatever older secret it still stores: it is not a holder.
    pub async fn pq_vault_keys(&self) -> Result<PqVaultKeys> {
        let current = match self.pq_holding().await? {
            PqHolding::Secret(held) => {
                Some(PqVaultKey { generation: held.generation, secret: held.secret })
            }
            PqHolding::None | PqHolding::Unconfirmed { .. } => None,
        };
        // The secrets of earlier generations the identity service keeps
        // for opening (decision D21), the latest first; none for a device
        // that holds no secret now (seventh review, S3).
        let earlier = match current {
            Some(_) => self
                .identity()
                .pq_earlier()
                .await?
                .into_iter()
                .map(|pq| PqVaultKey { generation: pq.generation, secret: pq.secret })
                .collect(),
            None => Vec::new(),
        };
        let leak_before =
            settings::get(&self.store, KEY_RESET_LEAK_GEN).await?.and_then(|g| g.parse::<u32>().ok());
        Ok(PqVaultKeys { current, earlier, leak_before })
    }

    /// The module that keeps the sync vault tells what it found of it
    /// ([`PqVault`]). Kept for [`Self::pq_status`]; of the account: wiped
    /// with it. The marks of the chats do not read it ([`mark_of`]).
    ///
    /// The archive puts the keys of the groups into the vault
    /// (`group.<id>.key.<kid>`). The way of each note
    /// (`messenger_groups::vault::vault_way`) moves the state kept here
    /// (`pq.vault_open`, `vault_step`): the first note after a vault the
    /// nsec alone opens that says the archive goes there no more (closed,
    /// bound to nothing, the user's own) fixes the moment, kept for good
    /// (`GroupService::note_vault_closed_at`), and makes the pass over the
    /// groups now, before the answer (`GroupsDriver::pq_vault_pass`); a
    /// closed vault made anew from another one gives its moment too
    /// (`moved_at`), for a device that never saw that one open. The groups
    /// then look at their mark again in a task of their own: a manager's
    /// device brings a new key, a member's device asks for one
    /// (internal/messenger-wire.md §4, «Ключ, лежавший в хранилище под
    /// одним nsec»). One note at a time.
    pub async fn pq_vault_noted(&self, vault: &PqVault) -> Result<()> {
        use messenger_groups::vault::{vault_passed, vault_step, vault_way};
        let _one = VAULT_NOTING.lock().await;
        let json = serde_json::to_string(vault).map_err(|e| MessengerError::Other(e.to_string()))?;
        settings::set(&self.store, KEY_VAULT, &json).await?;
        let kept = settings::get(&self.store, KEY_VAULT_OPEN).await?;
        let way = vault_way(&vault.vault, vault.closed, &vault.exposed, vault.bound);
        let lineage = i64::try_from(vault.moved_at).ok().filter(|at| *at > 0);
        let step = vault_step(kept.as_deref(), way, lineage, SystemClock.now().secs());
        if step.keep != kept {
            keep_vault_open(&self.store, step.keep.as_deref()).await?;
        }
        let mut moved = false;
        if let Some(at) = step.closed_at {
            moved = self.groups().note_vault_closed_at(at).await?;
        }
        let mut marked: Vec<String> = Vec::new();
        if let Some(at) = step.pass {
            let (all, got) = self.group_driver.pq_vault_pass(at).await;
            marked = got;
            if all {
                let now_kept = settings::get(&self.store, KEY_VAULT_OPEN).await?;
                let after = vault_passed(now_kept.as_deref(), at);
                if after != now_kept {
                    keep_vault_open(&self.store, after.as_deref()).await?;
                }
            }
        }
        // A moment that moved marks what the journal dates before it, in
        // every group: all of them look; else those the pass marked.
        if moved {
            self.group_driver.pq_look_soon(None);
        } else if !marked.is_empty() {
            self.group_driver.pq_look_soon(Some(marked));
        }
        Ok(())
    }

    /// What was last told of the sync vault; `None` before anything was.
    pub async fn pq_vault(&self) -> Result<Option<PqVault>> {
        Ok(settings::get(&self.store, KEY_VAULT).await?.and_then(|json| serde_json::from_str(&json).ok()))
    }

    /// The mark of the chat with `peer`: the way
    /// ([`Self::pq_chat_protected`]), by [`mark_of`], and whether it is
    /// the peer's newest message that takes it away (`peer_classical`).
    pub async fn pq_chat_mark(&self, peer: &PubKey) -> Result<PqMark> {
        let protected = self.pq_chat_protected(peer).await?;
        let peer_classical = !protected && self.dm.peer_classical(&self.pq_me().await?, peer).await?;
        Ok(PqMark { peer_classical, ..mark_of(protected) })
    }

    /// The mark of a group: the way (`GroupPqView::protected`, the same
    /// answer on the device of every member), by [`mark_of`].
    pub async fn pq_group_mark(&self, group_id: &str) -> Result<PqMark> {
        let protected = self.group_pq_state(group_id).await?.protected;
        Ok(mark_of(protected))
    }

    /// Turns the post-quantum protection of the account on, on the word of
    /// the person (the app does it by itself, by the same rules, in the
    /// loop of its session: `crate::pqkeys::enable`; decision D27):
    /// a secret of generation 1 on this device, whose record the loop of
    /// the session publishes. The answer comes when the record is back
    /// (`ready`) or after a few seconds (`unpublished`).
    ///
    /// Refused, with nothing created: `pq_needs_confirm` when the account
    /// has a record already (kept here, or on the relays asked now):
    /// another device turned the protection on and this one is to be
    /// confirmed; `pq_relays_unreachable` when no relay answered the
    /// question («no answer» is not «no record»); `pq_unreadable` when
    /// the device stores a secret that does not read (the way on is a
    /// confirmation or a reset). A device that holds a secret already
    /// answers with its state and `created: false`.
    pub async fn pq_enable(&self) -> Result<PqEnabled> {
        let me = self.pq_me().await?;
        match self.pq_stored().await? {
            (_, true) => {
                return Err(refusal(code::UNREADABLE, "the secret stored on this device does not read: confirm the device or make the secret anew"))
            }
            (Some(_), _) => return Ok(PqEnabled { state: self.pq.state(&me).await?, created: false }),
            (None, _) => {}
        }
        self.pq_enable_check(&me).await?;
        self.pq_enable_create(&me).await
    }

    /// The first half of [`Self::pq_enable`]: the relays asked, no record.
    pub(crate) async fn pq_enable_check(&self, me: &PubKey) -> Result<()> {
        let exists = || refusal(code::NEEDS_CONFIRM, "the account has a key record already: confirm this device");
        if pq_keys::get(&self.store, me.as_hex()).await?.is_some() {
            return Err(exists());
        }
        let (_, unread) = self.pq_ask_mine_read(me, false).await.map_err(unreachable)?;
        if pq_keys::get(&self.store, me.as_hex()).await?.is_some() {
            return Err(exists());
        }
        if unread {
            // A record of the account this build does not read is a
            // record: another device has the protection on.
            return Err(refusal(code::NEEDS_CONFIRM, "the account has a key record this build does not read: nothing is made over it"));
        }
        Ok(())
    }

    /// The second half of [`Self::pq_enable`]: the secret made, the loop
    /// woken, the state awaited.
    pub(crate) async fn pq_enable_create(&self, me: &PubKey) -> Result<PqEnabled> {
        let created = match self.identity().pq_create().await {
            Ok(pq) => {
                self.pq_origin_noted(&pq, Some(PqOrigin::Created)).await;
                true
            }
            Err(e) if PqRefusal::of(&e) == Some(PqRefusal::Exists) => false,
            Err(e) => return Err(e),
        };
        self.pq.own_seen(me).await;
        self.pq.wake();
        Ok(PqEnabled { state: self.pq_settled(me).await?, created })
    }

    /// What this device may hand on of the secret of its account
    /// ([`PqHolding`]).
    pub async fn pq_holding(&self) -> Result<PqHolding> {
        let me = self.pq_me().await?;
        let (state, unreadable) = self.pq_state_now(&me).await?;
        if unreadable {
            let record_gen = match state {
                PqState::NeedsConfirm { record_gen } => record_gen,
                _ => 0,
            };
            return Ok(PqHolding::Unconfirmed { record_gen });
        }
        Ok(match state {
            PqState::Off => PqHolding::None,
            PqState::NeedsConfirm { record_gen } => PqHolding::Unconfirmed { record_gen },
            PqState::Ready | PqState::Unpublished => match self.identity().pq().await? {
                Some(pq) => PqHolding::Secret(PqCarried { generation: pq.generation, secret: pq.secret }),
                None => PqHolding::None,
            },
        })
    }

    /// Takes the secret another holder brought (a device link, the escrow,
    /// a backup) as the secret of this device, after the record of the
    /// account: asked of the relays now when they can be reached, else as
    /// this device last saw it, else not at all (and then the state says
    /// `needs_confirm` later, if the record turns out to be another).
    ///
    /// - a record of a greater generation: `Refused(pq_generation_stale)`;
    /// - a record of this generation with another key:
    ///   `Refused(pq_generation_conflict)` (unless that key is of the
    ///   secret this device holds: the last case below);
    /// - a record of this generation with this key, of a lower one, or no
    ///   record: installed (`IdentityService::pq_install`, whose own
    ///   refusals against the secret already held are the same two
    ///   words). The same secret under the same generation changes
    ///   nothing;
    /// - what this device stores as the secret does not read: installed
    ///   over it (`IdentityService::pq_install_over_unreadable`; there is
    ///   no stored generation to compare with, the record of the account
    ///   alone is checked), but only when a read just before the write
    ///   says again that no key of this device opens it. A store that
    ///   fails — a host whose vault waits for a replaced key, or moves
    ///   values to its open key — is that error (`Storage`), nothing is
    ///   written, and the caller tries again.
    ///
    /// - this device holds another secret under the very generation
    ///   brought (two devices made a secret each at the same moment): the
    ///   keys alone decide, whatever the relays hold at that moment — of
    ///   two keys under one generation the one that stands is the smaller
    ///   (`messenger_store::pq_keys::outranks`). The brought one stands:
    ///   it is installed, and the secret this device made joins the
    ///   earlier ones (decision D21, `IdentityService::pq_install_settled`,
    ///   which checks the rule again under its lock) and goes on opening
    ///   what was sealed to it. The key of this device stands:
    ///   `Refused(pq_generation_yields)`, nothing is taken, and the copy
    ///   the brought one came from may be written over with the secret of
    ///   this device — unless this device made its secret by itself and
    ///   never showed it to anybody (made here, no record of it ever
    ///   signed, none kept), and the road is named: then the secret a
    ///   copy of the account brought is the account's, and it is
    ///   installed all the same (`IdentityService::pq_install_over_unsigned`).
    ///   The copies noted for the secret of before (the escrow, a key
    ///   backup) are forgotten with it, and the page told (`pq.copies`).
    ///   A record of the account of a third key under that generation
    ///   is `Refused(pq_generation_conflict)`, as on any device.
    ///
    /// What this device stores is read once, and a store that fails is
    /// that error: never «nothing held».
    ///
    /// The loop of the session is woken: the wraps that waited for the
    /// secret open without a restart. The road is not named: the status
    /// says `unknown` of a secret taken so ([`Self::pq_adopt_from`]).
    pub async fn pq_adopt(&self, secret: &[u8; 32], generation: u32) -> Result<PqAdopted> {
        self.pq_adopt_by(secret, generation, None).await
    }

    /// [`Self::pq_adopt`] of a secret that came by `origin` (a device
    /// link, the twelve words, a key backup), which the status tells from
    /// then on ([`PqStatus::origin`]). A secret this device held already
    /// keeps the road it first came by.
    pub async fn pq_adopt_from(&self, secret: &[u8; 32], generation: u32, origin: PqOrigin) -> Result<PqAdopted> {
        self.pq_adopt_by(secret, generation, Some(origin)).await
    }

    async fn pq_adopt_by(&self, secret: &[u8; 32], generation: u32, origin: Option<PqOrigin>) -> Result<PqAdopted> {
        let me = self.pq_me().await?;
        if generation == 0 {
            return Err(MessengerError::Invalid("pq: generation 0 is no generation; the first is 1".into()));
        }
        // What the relays say now is better than what is kept; without
        // them, what is kept decides.
        let _ = self.pq_ask_mine(&me, false).await;
        let key = AccountSecret::from_bytes(*secret).kem().public_key().clone();
        // From here to the install no record is signed for the key of
        // this device (`PqKeys::signing`): «never shown» below is true of
        // the secret that is written over, and a publication that read
        // the key before it waited for the relays signs nothing after.
        // And one adoption at a time, from the read of what is held: the
        // secret weighed below is the one the install writes over, never
        // one another adoption put in its place meanwhile (round 4 of
        // pq/enable, D1 — that one, the account's, would have given way
        // as «made here and never shown», whichever of the keys stands).
        let signing = self.pq.signing().await;
        // What this device stores, read once: a store that fails is that
        // error, never «nothing held» (a value that does not read is
        // written over, as before).
        let held = match self.identity().pq_stored().await? {
            StoredPq::Secret(pq) => Some(mine_of(&pq)),
            StoredPq::Nothing | StoredPq::Unreadable => None,
        };
        // Another secret of this device under the very generation brought.
        let rival = held.as_ref().filter(|m| m.generation == generation && m.key != key);
        let row = pq_keys::get(&self.store, me.as_hex()).await?;
        if let Some(row) = &row {
            if row.generation > generation {
                return Ok(PqAdopted::Refused(code::STALE));
            }
            // The record of the account is of another key under this
            // generation: a conflict, unless that key is this device's
            // own — then the two keys decide, below.
            let own = rival.is_some_and(|m| m.key.as_bytes()[..] == row.kem_key[..]);
            if row.generation == generation && row.kem_key != key.as_bytes() && !own {
                return Ok(PqAdopted::Refused(code::CONFLICT));
            }
        }
        let installed = match rival {
            None => self.identity().pq_install_over_unreadable(*secret, generation).await,
            // Of two keys under one generation the brought one stands.
            Some(m) if pq_keys::outranks(key.as_bytes(), m.key.as_bytes()) => self.identity().pq_install_settled(*secret, generation).await,
            // The key of this device stands. A secret it made by itself
            // and never showed to anybody gives way all the same to the
            // one a copy of the account brought.
            Some(m) => {
                let recorded = row.as_ref().is_some_and(|r| r.kem_key[..] == m.key.as_bytes()[..]);
                let unshown = origin.is_some()
                    && origin_of(&self.store, m).await? == Some(PqOrigin::Created)
                    && !recorded
                    && !self.pq.signed_mine(m).await?;
                if !unshown {
                    return Ok(PqAdopted::Refused(code::YIELDS));
                }
                #[cfg(test)]
                self.pq.gates.pass("adopt").await;
                self.identity().pq_install_over_unsigned(*secret, generation).await
            }
        };
        drop(signing);
        #[cfg(test)]
        self.pq.gates.pass("adopted").await;
        match installed {
            Ok(pq) => {
                // The road of a secret that was not here before; the same
                // one brought again keeps the road it first came by.
                if held.as_ref() != Some(&mine_of(&pq)) {
                    self.pq_origin_noted(&pq, origin).await;
                }
                if rival.is_some() {
                    // The copies noted were of the secret of before.
                    self.pq_copies_forgotten(pq.generation).await;
                }
                self.pq.own_seen(&me).await;
                if rival.is_some() {
                    // Another secret under the same generation: the word
                    // of the state may not move at all, and the page is
                    // told all the same.
                    self.pq.tell_switched(&me).await;
                }
                self.pq.wake();
                Ok(PqAdopted::Installed { generation: pq.generation })
            }
            Err(e) => match PqRefusal::of(&e) {
                Some(PqRefusal::Stale) => Ok(PqAdopted::Refused(code::STALE)),
                Some(PqRefusal::Conflict) => Ok(PqAdopted::Refused(code::CONFLICT)),
                _ => Err(e),
            },
        }
    }

    /// While the answer lives the protection is not turned on by itself:
    /// for a host that is bringing the account by a restore or a device
    /// link, from before the key is in place until the secret the account
    /// has was looked for (and taken, when there is one). Dropped, the
    /// loop of the session looks at once.
    pub fn pq_auto_hold(&self) -> crate::pqkeys::enable::AutoHold {
        self.pq.auto_hold()
    }

    /// The copies of the secret noted on this device (the escrow of the
    /// twelve words, the key backup) were of another secret than the one
    /// it holds now under the same generation: the marks go, the status
    /// says they were forgotten under `generation`
    /// ([`PqStatus::copies_forgotten`]) until a copy is noted again, and
    /// the page is told. Whoever keeps a copy notes it again once it
    /// carries the secret of now.
    async fn pq_copies_forgotten(&self, generation: u32) {
        for key in [KEY_BACKUP_GEN, KEY_ESCROW_GEN, KEY_ESCROW_WITHHELD] {
            if let Err(e) = settings::delete(&self.store, key).await {
                eprintln!("messenger pq: the mark of a copy of the secret of before not dropped: {e}");
            }
        }
        if let Err(e) = settings::set(&self.store, KEY_COPIES_FORGOTTEN, &generation.to_string()).await {
            eprintln!("messenger pq: that the copies were forgotten not kept: {e}");
        }
        self.pq_copies_told().await;
    }

    /// Makes the secret of the account anew: a fresh one, one generation
    /// above the greater of the secret held and the record of the account
    /// as the relays give it now. For the person who lost every device
    /// that held the secret (and came back by the key alone: the record
    /// is then at a generation this device never held), for two devices
    /// that made a secret each under one generation (reset on one, confirm
    /// the other), for a stored secret that does not read, and to replace
    /// a secret that may have leaked.
    ///
    /// `confirm` must be [`RESET_WORD`] (`pq_reset_unconfirmed`); a relay
    /// must have answered what the record is (`pq_relays_unreachable`: no
    /// answer is not «no record», and a generation chosen without the
    /// record is one the peers would refuse or another device took); an
    /// account without a secret anywhere is `pq_off` (turn it on instead).
    /// No other path of this crate makes a secret anew:
    /// `IdentityService::pq_reset`, which knows nothing of the record, is
    /// not called.
    ///
    /// What is lost: every wrap sealed to the old key that this device
    /// had not opened, here and on every device that later takes the new
    /// secret; the escrow and the key backups made before carry the old
    /// secret and restore a device that has to be confirmed.
    pub async fn pq_reset_account(&self, confirm: &str) -> Result<PqEnabled> {
        self.pq_reset_account_for(confirm, PqResetReason::Leak).await
    }

    /// [`Self::pq_reset_account`] with the reason the person gave. A reset
    /// for a leak is remembered by its generation
    /// ([`PqVaultKeys::leak_before`]); one for a lost secret leaves no
    /// trace.
    pub async fn pq_reset_account_for(&self, confirm: &str, reason: PqResetReason) -> Result<PqEnabled> {
        if confirm != RESET_WORD {
            return Err(refusal(code::RESET_UNCONFIRMED, "the reset was not confirmed"));
        }
        let me = self.pq_me().await?;
        let (held, unreadable) = self.pq_stored().await?;
        self.pq_ask_mine(&me, true).await.map_err(unreachable)?;
        let record = pq_keys::get(&self.store, me.as_hex()).await?.map(|r| r.generation);
        if held.is_none() && record.is_none() && !unreadable {
            return Err(refusal(code::OFF, "the account has no post-quantum secret"));
        }
        let next = held
            .unwrap_or(0)
            .max(record.unwrap_or(0))
            .checked_add(1)
            .ok_or_else(|| MessengerError::Invalid("pq: the generation is at its end".into()))?;
        let fresh = AccountSecret::generate().map_err(|e| MessengerError::Crypto(e.to_string()))?;
        // Above what is held, so it replaces it; a stored value that does
        // not read is written over on this word alone — told by a read just
        // before the write: a host whose vault waits for a replaced key
        // answers `Storage`, and nothing is written.
        let made = self.identity().pq_install_over_unreadable(*fresh.to_bytes(), next).await?;
        self.pq_origin_noted(&made, Some(PqOrigin::Created)).await;
        self.pq.own_seen(&me).await;
        if reason == PqResetReason::Leak {
            settings::set(&self.store, KEY_RESET_LEAK_GEN, &next.to_string()).await?;
        }
        self.pq.wake();
        Ok(PqEnabled { state: self.pq_settled(&me).await?, created: true })
    }

    /// What this device knows of the secret and its copies ([`PqStatus`]).
    /// `NotLoggedIn` without an identity: a device that was logged out
    /// holds no secret (`IdentityService::delete`).
    pub async fn pq_status(&self) -> Result<PqStatus> {
        let me = self.pq_me().await?;
        let (state, unreadable) = self.pq_state_now(&me).await?;
        let (generation, _) = self.pq_stored().await?;
        let record_generation = pq_keys::get(&self.store, me.as_hex()).await?.map(|r| r.generation);
        let number = |v: Option<String>| v.and_then(|v| v.parse::<u32>().ok());
        let backup_generation = number(settings::get(&self.store, KEY_BACKUP_GEN).await?);
        let escrow_generation = number(settings::get(&self.store, KEY_ESCROW_GEN).await?);
        let escrow_withheld = settings::get(&self.store, KEY_ESCROW_WITHHELD).await?.filter(|w| !w.is_empty());
        let forgotten = number(settings::get(&self.store, KEY_COPIES_FORGOTTEN).await?);
        let needed = generation.unwrap_or(0).max(record_generation.unwrap_or(0));
        // A secret held that the account does not stand for (to be
        // confirmed, and keeping one of its own): the copies this device
        // made carry that one, never the account's, whatever their number
        // (two devices made one each under one generation, №23 of the
        // review of 2026-12-12).
        let foreign = matches!(state, PqState::NeedsConfirm { .. }) && generation.is_some();
        let origin = match self.pq.mine().await {
            Ok(Some(mine)) => Some(origin_of(&self.store, &mine).await?.map_or(ORIGIN_UNKNOWN, PqOrigin::word)),
            _ => None,
        };
        let enabling = self.pq.enabling(state, unreadable);
        Ok(PqStatus {
            state,
            holds_secret: generation.is_some(),
            generation,
            record_generation,
            unreadable,
            origin,
            enabling: enabling.as_ref().map(|e| e.word),
            enabling_relays: enabling.map(|e| e.relays).unwrap_or_default(),
            backup_generation,
            backup_predates: foreign || needed > backup_generation.unwrap_or(0),
            escrow_generation,
            escrow_predates: escrow_generation.is_some_and(|g| foreign || needed > g),
            escrow_withheld,
            copies_forgotten: forgotten.is_some_and(|g| Some(g) == generation)
                && backup_generation.is_none()
                && escrow_generation.is_none(),
            vault: self.pq_vault().await?,
            own_sync: match state {
                PqState::Off if self.pq.own_classical(&me).await => "classical",
                PqState::Off => "asks",
                PqState::Ready | PqState::Unpublished => "hybrid",
                PqState::NeedsConfirm { .. } => "waits",
            },
            opened_earlier: messenger_ingress::earlier::read(&self.store).await?.map_or(0, |o| o.count),
        })
    }

    /// The module that writes the escrow of the twelve words tells what
    /// its last write carried: the generation of the secret (`0`: none)
    /// and, when the secret of an account that has one was left out on
    /// purpose, the word of why. Kept for [`Self::pq_status`]; no secret
    /// is in it.
    ///
    /// The page is told when it changed what the status says
    /// ([`UI_EVENT_PQ_COPIES`]); a note of the same again (the module
    /// writes one after every look at its escrow) tells nothing.
    pub async fn pq_escrow_noted(&self, generation: u32, withheld: Option<&str>) -> Result<()> {
        let word = withheld.unwrap_or("");
        let was = (settings::get(&self.store, KEY_ESCROW_GEN).await?, settings::get(&self.store, KEY_ESCROW_WITHHELD).await?);
        settings::set(&self.store, KEY_ESCROW_GEN, &generation.to_string()).await?;
        settings::set(&self.store, KEY_ESCROW_WITHHELD, word).await?;
        // A copy is noted again: the marks speak for themselves.
        settings::delete(&self.store, KEY_COPIES_FORGOTTEN).await?;
        if was != (Some(generation.to_string()), Some(word.to_string())) {
            self.pq_copies_told().await;
        }
        Ok(())
    }

    /// The module that writes the escrow of the twelve words learnt that the
    /// words of this device were replaced on another device: what it noted
    /// of that escrow ([`Self::pq_escrow_noted`]) is of words no longer in
    /// force, and nothing is known here of the ones that are. The note goes
    /// — [`PqStatus::escrow_generation`] and [`PqStatus::escrow_withheld`]
    /// say none, the card of this device tells the other devices of no
    /// escrow ([`PqStatus::escrow_carried`]), and the screen takes what the
    /// other devices tell of the escrow they wrote (`escrow_elsewhere`) —
    /// in one write, so that a store that fails keeps the note whole.
    /// [`PqStatus::copies_forgotten`] is not set: no copy of the secret of
    /// this device was lost, the words are another device's now (№3 of the
    /// review of 2026-12-12, the review of the seams).
    ///
    /// The page is told only when a note went; the same word again (the
    /// module says it after every look while the words stay replaced)
    /// tells nothing. A note that comes later — the escrow of this device
    /// stands again — is kept as any.
    pub async fn pq_escrow_replaced(&self) -> Result<()> {
        let was = (settings::get(&self.store, KEY_ESCROW_GEN).await?, settings::get(&self.store, KEY_ESCROW_WITHHELD).await?);
        if was == (None, None) {
            return Ok(());
        }
        settings::delete_all(&self.store, &[KEY_ESCROW_GEN, KEY_ESCROW_WITHHELD]).await?;
        self.pq_copies_told().await;
        Ok(())
    }

    /// The generation the last key backup known here carried is kept, and
    /// the page told ([`UI_EVENT_PQ_COPIES`]). Only for a backup the person
    /// holds: one made here that they said is kept
    /// ([`Self::pq_backup_kept`]), or the one the secret was just taken
    /// from — never for a backup only made.
    async fn pq_backup_noted(&self, generation: u32) -> Result<()> {
        settings::set(&self.store, KEY_BACKUP_GEN, &generation.to_string()).await?;
        settings::delete(&self.store, KEY_COPIES_FORGOTTEN).await?;
        self.pq_copies_told().await;
        Ok(())
    }

    /// [`UI_EVENT_PQ_COPIES`], with what the status says of the copies now:
    /// `{backup_generation, escrow_generation, copies_forgotten}` (the last
    /// as [`PqStatus::copies_forgotten`] would say it of the marks).
    async fn pq_copies_told(&self) {
        let number = |v: Option<String>| v.and_then(|v| v.parse::<u32>().ok());
        let backup = number(settings::get(&self.store, KEY_BACKUP_GEN).await.ok().flatten());
        let escrow = number(settings::get(&self.store, KEY_ESCROW_GEN).await.ok().flatten());
        let forgotten = settings::get(&self.store, KEY_COPIES_FORGOTTEN).await.ok().flatten().is_some() && backup.is_none() && escrow.is_none();
        let payload = serde_json::json!({ "backup_generation": backup, "escrow_generation": escrow, "copies_forgotten": forgotten });
        let _ = self.ui.send(UiEvent { name: UI_EVENT_PQ_COPIES.into(), payload });
    }

    /// [`note_origin`], a failure of which only leaves the status saying
    /// `unknown`: the secret is in place whatever becomes of the mark.
    async fn pq_origin_noted(&self, pq: &PqIdentity, origin: Option<PqOrigin>) {
        if let Err(e) = note_origin(&self.store, pq, origin).await {
            eprintln!("messenger pq: how this device got its secret not kept: {e}");
        }
    }

    /// The key backup of the account under `password`: `vbackup1…` with
    /// the secret when this device is its rightful holder, else the
    /// `ncryptsec1…` an account always got; a device to be confirmed
    /// issues an `ncryptsec`. Nothing is noted (№1 and №2 of the review of
    /// 2026-12-12): a string made and not kept — the screen left before
    /// the tick, the app closed — is no copy, and
    /// [`PqStatus::backup_generation`] moves only on the word of the
    /// person ([`Self::pq_backup_kept`]), given with the generation and
    /// the mark this answer names.
    pub async fn pq_backup_export(&self, password: &str) -> Result<PqBackupMade> {
        let keys = self.identity().load_keys().await?;
        let carried = match self.pq_holding().await? {
            PqHolding::Secret(c) => Some(c),
            PqHolding::None | PqHolding::Unconfirmed { .. } => None,
        };
        let generation = carried.as_ref().map_or(0, |c| c.generation);
        let mark = carried.as_ref().map(|c| key_mark(&c.secret()));
        let password = password.to_string();
        let line = tokio::task::spawn_blocking(move || {
            let secret = carried.as_ref().map(|c| (c.secret.to_bytes(), c.generation));
            keys::encrypt_backup_with(&keys, secret.as_ref().map(|(s, g)| (&**s, *g)), &password, BACKUP_LOG_N)
        })
        .await
        .map_err(|e| MessengerError::Other(e.to_string()))??;
        Ok(PqBackupMade { line, generation, mark })
    }

    /// The person says the key backup made here is kept (the tick «I have
    /// saved it»): `generation` and `mark` as [`Self::pq_backup_export`]
    /// (or [`Self::identity_create`]) named it. Only then does the copy
    /// count ([`PqStatus::backup_generation`], the card of this device for
    /// the other devices, the wrap of the sync vault that waits for a copy),
    /// and the page is told ([`UI_EVENT_PQ_COPIES`]).
    ///
    /// The backup must carry what this device would put in one now: the
    /// secret it rightfully holds, of that generation and that key — or,
    /// on a device that holds none it may hand on, no secret at all
    /// (`generation` 0, noted as «a backup without the secret»). Anything
    /// else is [`code::BACKUP_STALE`] and nothing is noted: the secret was
    /// made anew or replaced since the string was made, or this device is
    /// to be confirmed now, and the string the person keeps is no copy of
    /// the secret of now. The generation of whatever the device holds at
    /// the moment of the word is never what is noted.
    pub async fn pq_backup_kept(&self, generation: u32, mark: Option<&str>) -> Result<()> {
        let stale = || refusal(code::BACKUP_STALE, "the key backup does not carry the secret this device holds now");
        match self.pq_holding().await? {
            PqHolding::Secret(c) => {
                if generation != c.generation || mark != Some(key_mark(&c.secret()).as_str()) {
                    return Err(stale());
                }
            }
            PqHolding::None | PqHolding::Unconfirmed { .. } => {
                if generation != 0 {
                    return Err(stale());
                }
            }
        }
        self.pq_backup_noted(generation).await
    }

    /// An account from its key backup, either string: the key imported as
    /// `import_nsec` does (refused when an identity is here, unless the key
    /// is its own and the stored one does not read: then it is written
    /// again and the account goes on as it was), then the
    /// secret a `vbackup1…` carries taken by [`Self::pq_adopt`]. A secret
    /// the record of the account refuses leaves the account imported and
    /// the device to be confirmed; the answer names the refusal and the
    /// state the device is left in (`needs_confirm` with the generation
    /// of the record, also after an `ncryptsec` of an account that has a
    /// secret): an import is never told as a success of the protection
    /// when it is not one. No session is started here: the secret is in
    /// place before the first one publishes anything.
    ///
    /// Once the key is in, nothing fails the import: an error on the way
    /// of the secret (the store, a secret that does not go in) leaves the
    /// account imported and is told as a refusal is — `pq` is
    /// `Refused(pq_backup_secret_failed)`, the state is the one the
    /// device is left in — so that the caller starts the session and the
    /// person takes the secret from the same string again
    /// ([`Self::pq_take_backup`]), with no «an identity already exists»
    /// in the way.
    pub async fn identity_import_backup(&self, text: &str, password: &str) -> Result<ImportedBackup> {
        let here = self.identity().get().await?;
        let (text, password) = (text.trim().to_string(), password.to_string());
        let (keys, pq) = tokio::task::spawn_blocking(move || keys::decrypt_backup(&text, &password))
            .await
            .map_err(|e| MessengerError::Other(e.to_string()))??;
        // Another account is on the device: refused before its secret is
        // looked at. The backup of the account that is here goes on to
        // `import_nsec`, which takes it only when the stored key does not
        // read.
        if here.is_some_and(|here| here.pubkey.as_hex() != keys.public_key().to_hex()) {
            return Err(MessengerError::Invalid(messenger_identity::ERR_IDENTITY_EXISTS.into()));
        }
        let identity = self.identity().import_nsec(&keys::nsec(&keys)).await?;
        // The key is committed: from here on every error is an answer.
        let me = PubKey::parse(&keys.public_key().to_hex());
        let pq = match pq {
            Some((secret, generation)) => Some(match self.pq_adopt_from(&secret, generation, PqOrigin::Backup).await {
                Ok(adopted) => {
                    if matches!(adopted, PqAdopted::Installed { .. }) {
                        // The string just used is a backup that carries
                        // it, and the person holds it: they brought it
                        // here. A mark that is not written only makes the
                        // status ask for a backup again.
                        let _ = self.pq_backup_noted(generation).await;
                    }
                    adopted
                }
                Err(_) => PqAdopted::Refused(code::BACKUP_SECRET_FAILED),
            }),
            None => None,
        };
        let state = match (&pq, &me) {
            // `pq_adopt` asked the relays already.
            (Some(_), Some(me)) => self.pq_state_now(me).await.map(|(state, _)| state),
            _ => self.pq_look().await,
        };
        // A state that cannot be read is told as the one of a device that
        // took nothing: the next look of the status corrects it.
        let state = state.unwrap_or(match pq {
            Some(PqAdopted::Installed { .. }) => PqState::Unpublished,
            _ => PqState::Off,
        });
        Ok(ImportedBackup { identity, pq, state })
    }

    /// A new account on this device, protected from its first moment (F1
    /// of the QA of 2026-12-10, decision D38 of internal/pq-plan.md): the
    /// key, the post-quantum secret of generation 1, and the key backup v2
    /// that carries both (`IdentityService::create_protected`), which the
    /// first start shows the person to keep. A key made this moment has no
    /// record anywhere, so no relay is asked: the loop of the session
    /// publishes the record as for a secret turned on (D27). The status
    /// says `origin: created`, and the backup the person is shown is the
    /// copy of the secret once they say it is kept: the answer names it
    /// (`pq_generation`, `pq_mark`) for [`Self::pq_backup_kept`], as a
    /// backup made later is. Until then no copy is known (№1 of the review
    /// of 2026-12-12, in place of the mark at creation of row 226 of §11):
    /// an app closed before the tick knows of none, and neither does any
    /// other device. No session is started here: the caller starts it.
    pub async fn identity_create(&self, password: &str) -> Result<messenger_identity::CreatedIdentity> {
        let (mut created, pq) = self.identity().create_protected(password, BACKUP_LOG_N).await?;
        self.pq_origin_noted(&pq, Some(PqOrigin::Created)).await;
        created.pq_mark = Some(key_mark_of(pq.secret.kem().public_key()));
        self.pq.own_seen(&created.identity.pubkey).await;
        self.pq.wake();
        Ok(created)
    }

    /// The secret of the account from its key backup, on a device that has
    /// the account already — signed in by the key alone, or left to be
    /// confirmed — without a logout: the string is opened with its
    /// password, the key in it must be the key of this account
    /// (`pq_backup_other_account`), it must carry a secret
    /// (`pq_backup_no_secret`: an `ncryptsec1…` has no place for one), and
    /// the secret is then taken by [`Self::pq_adopt`] as one brought by
    /// any other road: installed, or refused by the record of the account
    /// with its word. The answer names it and the state the device is
    /// left in, as an import does. Nothing of the identity is touched,
    /// whatever the answer: neither the key, nor the session, nor a
    /// secret this device holds by right (a backup of an earlier
    /// generation is `pq_generation_stale`).
    pub async fn pq_take_backup(&self, text: &str, password: &str) -> Result<TakenBackup> {
        let me = self.pq_me().await?;
        let (text, password) = (text.trim().to_string(), password.to_string());
        let (keys, pq) = tokio::task::spawn_blocking(move || keys::decrypt_backup(&text, &password))
            .await
            .map_err(|e| MessengerError::Other(e.to_string()))??;
        if keys.public_key().to_hex() != me.as_hex() {
            return Err(refusal(code::BACKUP_OTHER_ACCOUNT, "the key backup is of another account than the one on this device"));
        }
        let Some((secret, generation)) = pq else {
            return Err(refusal(code::BACKUP_NO_SECRET, "the key backup carries no post-quantum secret"));
        };
        let pq = self.pq_adopt_from(&secret, generation, PqOrigin::Backup).await?;
        if matches!(pq, PqAdopted::Installed { .. }) {
            // The string just used is a backup that carries it, and the
            // person holds it: they brought it here.
            self.pq_backup_noted(generation).await?;
        }
        // `pq_adopt` asked the relays already.
        let state = self.pq_state_now(&me).await?.0;
        Ok(TakenBackup { pq, state })
    }
}
