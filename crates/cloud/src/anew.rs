// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The sync vault of Veydan Cloud started anew (internal/cloud-recovery.md
//! 14.13; row 136 of §11 of internal/pq-plan.md, the owner's decision of
//! 2026-12-06): the vault of the account opens with nothing — the secret
//! it was wrapped under is lost and so is its master key, on every device
//! and in every escrow — and the account is given a new, empty vault `N`
//! in a catalogue `v2-<P>/` of the root. The old vault `O` is not read,
//! not carried and not touched: it lies where it was for seven days (the
//! window of a re-creation, [`recreate::KEEP_OLD`]) and is then removed.
//! What was only in `O` is gone, and the person is told so before the
//! start.
//!
//! **Data is lost here, so the start is refused whenever anything may
//! still open `O`.** Every fact of [`facts`] is read at the moment of the
//! start, and a fact that could not be read is a refusal, never «it does
//! not open». Nothing is offered or run when: this device is bound to a
//! vault, a re-creation or a restore stands on it, it is not the holder of
//! the secret by an answer the relays give now, a key it keeps opens the
//! manifest (the passphrase of before among them), another catalogue lies
//! in the root (a re-creation of a device that has the key), the twelve
//! words kept here open an escrow that names the vault or carries a secret
//! that opens it, an escrow of the account stands and the person did not
//! say its words are lost, or an object of `O` was written within the last
//! day (a device still syncs it). The switch is made only inside the call
//! of the person ([`start`]); a start cut off before its switch is taken
//! away by the next pass, never finished by it.
//!
//! | № | What it does | Dies right after it |
//! |---|---|---|
//! | 0 | [`facts`], the words of the person; nothing is written | nothing was done |
//! | 1 | the ids, the manifest and the key of `N`: the course and the box | the next pass forgets them |
//! | 2 | the manifest and the origin of `N` in its catalogue | a catalogue nobody points to: the next pass removes it |
//! | 3 | the root read again (the very bytes, no other catalogue), one PUT of the pointer, the root read back | the next pass finds the root naming `P` (switched) or not (the catalogue goes) |
//! | 4 | this device is bound to `N`; its first cycle publishes what it holds | the next pass binds it |
//! | 5 | seven days later by the clock of this device and by the clock of the server, on a root that names `N` or a vault made from it, and when nothing was written into `O` since the switch: the objects of `O` go, exactly those step 9 of a re-creation removes | the deletion goes on |
//!
//! The origin of `N` is `born`, sealed by the holder, and names `O` beside
//! the seal ([`Replaced`], with the manifest of the root of before): a
//! device bound to `O` that meets it is told `vault_started_anew` and
//! stays where it is (`vault::successor`), and `O` is of the line of every
//! device of `N` (`recreate::own_line`), so its catalogue is never taken
//! for a re-creation of another device. That device has the key of `O`:
//! it says in `O` that it is there ([`mark_old`], the one object it
//! writes), and while its mark lies there, or anything was written into
//! `O` since the switch, nothing of `O` goes by itself ([`old_held`]) —
//! only on the word of the person, who is told what may be lost with it
//! ([`delete_old`]).
//! Until the deletion begins the device that made the start takes it back
//! ([`undo`]): the root names `O` again and `N` goes.

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Sqlite};
use tauri::{AppHandle, Manager, Runtime};
use veydan_core::{settings, AppError, Core};
use veydan_recovery::rk;
use veydan_shell::seams::{code, CloudError, PqHeld, VaultKey, VaultKeys};
use veydan_shell::sync_config as config;
use veydan_sync::keys::MANIFEST_KEY;
use veydan_sync::origin::{self, Origin, Replaced};
use veydan_sync::rooted::catalogue_of;
use veydan_sync::{Engine, Manifest, Storage, Vmk};
use veydan_sync_host::SyncManager;
use zeroize::Zeroizing;

use crate::api::{AccountState, Usage};
use crate::escrow::EscrowStore;
use crate::recreate::{self, paused, Ground, Stop};
use crate::vault::{self, VaultStatus};

/// The words of a start anew that is not offered, not made or not taken
/// back. A storage that did not answer is `vault_unreachable`, a closed
/// lock `locked`; the words of a vault and of a re-creation keep their
/// meaning (`vault_needs_confirm`, `vault_relays_unreachable`,
/// `vault_downgraded`, `vault_move_running`, `vault_move_elsewhere`,
/// `vault_not_cloud`, `vault_read_only`, `vault_server_not_ready`).
pub mod words {
    /// Something this device keeps opens the vault, or it is bound to one:
    /// there is nothing to start anew.
    pub const VAULT_OPENS: &str = "anew_vault_opens";
    /// The only key of this device that opens the vault is one of a secret
    /// below the floor of a leak: a join never tries it, and the vault is
    /// not lost — nothing is started anew over what this device can read.
    pub const VAULT_OPENS_LEAKED: &str = "anew_vault_opens_leaked";
    /// The account has no post-quantum secret: its vault opens with the
    /// key of the identity.
    pub const NOT_PROTECTED: &str = "anew_not_protected";
    /// The storage of the account holds no vault: one is made as always.
    pub const NO_VAULT: &str = "anew_no_vault";
    /// The vault in the storage is not the one the person was shown.
    pub const CHANGED: &str = "anew_changed";
    /// The twelve words kept on this device open an escrow that names the
    /// vault, or one that carries a secret which opens it: the vault is
    /// restored with them.
    pub const WORDS_OPEN: &str = "anew_words_open";
    /// An escrow of the twelve words of the account stands, and the person
    /// did not say that the words are lost.
    pub const WORDS_UNSAID: &str = "anew_words_unsaid";
    /// The person did not say that no other device of the account is left.
    pub const WORD_MISSING: &str = "anew_word_missing";
    /// The storage does not tell when its objects were written: the vault
    /// is watched for a day (`watch_until` of the status) before a start.
    pub const WATCHING: &str = "anew_watching";
    /// An object of the vault was written within the last day
    /// (`last_write_at` of the status): another device still syncs it, and
    /// this one is to be confirmed from that one.
    pub const IN_USE: &str = "anew_vault_in_use";
    /// A start anew stands on this device already.
    pub const RUNNING: &str = "anew_running";
    /// A restore of the account waits to be finished on this device.
    pub const RESTORE_PENDING: &str = "anew_restore_pending";
    /// No start anew stands on this device: nothing to take back.
    pub const NONE: &str = "anew_none";
    /// The deletion of the old vault began: the start is not taken back.
    pub const DELETING: &str = "anew_deleting";
    /// The vault started anew was made anew since (a re-creation from it):
    /// the start is not taken back.
    pub const SUPERSEDED: &str = "anew_superseded";
    /// Another device wrote into the vault started anew: taken back only
    /// on the person's word (`drop_new`), what that device wrote there
    /// alone goes with it.
    pub const JOINED: &str = "anew_joined";
    /// The manifest of the root of before, which the course keeps for the
    /// undo, does not read whole or does not name the old vault: nothing is
    /// put back and nothing removed.
    pub const ROOT_LOST: &str = "anew_root_lost";
    /// `cloud_vault_start_anew_delete_old` without the word of the person
    /// (`confirm`): nothing is read and nothing done.
    pub const DELETE_UNCONFIRMED: &str = "anew_delete_unconfirmed";
    /// The course does not wait on the old vault being in use (the pause
    /// `old_in_use`): there is nothing the word of the person is for —
    /// the old vault goes by itself on its day.
    pub const DELETE_NOT_WAITING: &str = "anew_delete_not_waiting";
    /// The seven days of the old vault have not passed on the clock of
    /// the server: it is not deleted before, whatever the person says.
    pub const DELETE_EARLY: &str = "anew_delete_early";
    /// The root names neither the vault started anew nor a vault made
    /// from it (the old vault again, a third one, one that cannot be
    /// told): nothing of the old vault is deleted on a word.
    pub const DELETE_ROOT: &str = "anew_delete_root";
    /// What stands in the old vault is not what the person was shown: the
    /// word names another reading than the last one (`read_at` of
    /// `way_out`), none was made, or the old vault read again under the
    /// word holds a mark or a write that reading did not have. Nothing is
    /// deleted; the status tells what stands there now.
    pub const DELETE_STALE: &str = "anew_delete_stale";
}

/// What the word «delete the old vault anyway» may lose
/// ([`WayOut::may_lose`]): the same two things whatever the vault, told to
/// the person before the word is taken.
pub mod may_lose {
    /// Rows other devices wrote into the old vault that no device which
    /// is still there pulled: they lie in the old vault alone.
    pub const ROWS_NOT_PULLED: &str = "rows_not_pulled";
    /// Bytes of files no device that is still there downloaded
    /// (attachments and large files are fetched when they are opened).
    pub const FILES_NOT_DOWNLOADED: &str = "files_not_downloaded";
}

/// The word of [`WayOut::word`]: `cloud_vault_start_anew_delete_old`.
pub const WORD_DELETE_OLD: &str = "delete_old";
/// How many marks a status tells of.
const MARKS_TOLD: usize = 32;

/// The stages of [`AnewStatus::stage`].
pub mod stage {
    pub const NONE: &str = "none";
    /// The ids and the key are kept; the root is not switched.
    pub const MADE: &str = "made";
    /// The root names the new vault; the old one waits for its day.
    pub const SWITCHED: &str = "switched";
    /// The old vault is being removed.
    pub const DELETING: &str = "deleting";
    /// Another device made the start: this one stays in its vault.
    pub const ELSEWHERE: &str = "elsewhere";
}

/// The master key of the vault started anew, in the box `cloud` of the lock.
pub(crate) const KEY_NEW: &str = "vault_anew_to";
/// The course of this device.
const COURSE_KEY: &str = "cloud_vault_anew";
/// What the last look found ([`Look`]).
const LOOK_KEY: &str = "cloud_vault_anew_look";
/// [`OldSeen`].
const OLD_KEY: &str = "cloud_vault_anew_old";
/// The listing of a vault whose storage tells no times ([`Watched`]).
const SEEN_KEY: &str = "cloud_vault_anew_seen";
/// The vault a cycle of this device met in place of its own ([`Met`]).
const MET_KEY: &str = "cloud_vault_anew_elsewhere";
/// The root this device put back when it took its start back.
const UNDONE_KEY: &str = "cloud_vault_anew_undone";

const DAY: u64 = 24 * 3600;
/// For how long a look of the status goes by the listing of the old vault
/// a look before made: a status asked again does not list every object of
/// the vault again. A start always lists.
const LISTED_FOR: u64 = 600;
/// The object a device bound to a vault that was replaced writes among
/// its own in that vault (`devices/<id>/seen`): the one thing it writes
/// there, so that the device that made the start reads, before anything
/// of the vault goes, that a device with its key is still there.
pub(crate) const MARK: &str = "seen";
/// How long a start or an undo waits for a running cycle of sync.
const CYCLE_WAIT: Duration = Duration::from_secs(20);

/// `anew` of the status of the vault (14.6, 14.13).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AnewStatus {
    /// A word of [`stage`].
    pub stage: String,
    /// A start is offered: every fact was read now and none stands
    /// against it. The words of the person are still to be said.
    #[serde(default)]
    pub offered: bool,
    /// Why it is not offered: a word of [`words`] or of the vault.
    #[serde(default)]
    pub why_not: Option<String>,
    /// The sha256 of the manifest of the vault that would be replaced, in
    /// hex: the word `manifest` of `cloud_vault_start_anew`.
    #[serde(default)]
    pub manifest: Option<String>,
    /// `none`, or `stands`: an escrow of the twelve words of the account
    /// is on the server, and the start needs the word `words_lost`.
    #[serde(default)]
    pub escrow: Option<String>,
    /// With `anew_watching`: when the watch ends, unix seconds.
    #[serde(default)]
    pub watch_until: Option<u64>,
    /// The newest write into the vault that would be replaced, unix
    /// seconds, when the storage tells it.
    #[serde(default)]
    pub last_write_at: Option<u64>,
    /// When the start was made (here, or on the device that made it).
    #[serde(default)]
    pub at: u64,
    /// When the old vault is removed: by the clock of the device that made
    /// the start. On a device bound to the old vault (`elsewhere`): seven
    /// days after the start, the time until which it is taken back there.
    #[serde(default)]
    pub delete_at: u64,
    /// The old vault is still on the server.
    #[serde(default)]
    pub old_left: bool,
    /// Why the course waits: a word of `recreate::paused`.
    #[serde(default)]
    pub paused: Option<String>,
    /// `cloud_vault_start_anew_undo` may be asked on this device.
    #[serde(default)]
    pub can_undo: bool,
    /// With `paused = old_in_use` on the device that made the start, when
    /// a pass found what keeps the old vault: what the person is shown
    /// before the word that ends the pause.
    #[serde(default)]
    pub way_out: Option<WayOut>,
}

/// The way out of the pause `old_in_use` that needs the word of the
/// person: the old vault is deleted though a device says it is there or
/// wrote into it (`cloud_vault_start_anew_delete_old { confirm: true }`).
/// The other ways need none: the start is taken back, or the device that
/// left its mark is moved to the new vault and takes it away.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WayOut {
    /// [`WORD_DELETE_OLD`].
    pub word: String,
    /// The devices that said in the old vault that they are there, as the
    /// last pass read them (the first [`MARKS_TOLD`]).
    #[serde(default)]
    pub marks: Vec<MarkSeen>,
    /// An object of the old vault was written after the switch.
    #[serde(default)]
    pub written_after: bool,
    /// What the word may lose: words of [`may_lose`].
    #[serde(default)]
    pub may_lose: Vec<String>,
    /// The reading this is of, unix seconds and never twice the same: the
    /// word `read_at` of `cloud_vault_start_anew_delete_old`, which is
    /// taken only for the last reading.
    #[serde(default)]
    pub read_at: u64,
}

/// A device that left its mark in the old vault ([`mark_old`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MarkSeen {
    /// The id of the device (`devices/<id>/seen`).
    pub device: String,
    /// Its name, when this device knows it. The card of a device lies
    /// under the key of the old vault, which the device that made the
    /// start does not have: none today.
    #[serde(default)]
    pub name: Option<String>,
    /// When it wrote the mark, by its own clock; 0: the mark did not read.
    #[serde(default)]
    pub at: u64,
}

/// What a pass found on the day of the old vault that keeps it
/// ([`old_held`]), kept in the course for the status.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Held {
    #[serde(default)]
    marks: Vec<MarkSeen>,
    #[serde(default)]
    written_after: bool,
    #[serde(default)]
    at: u64,
}

/// The course of a start anew on the device that made it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Course {
    stage: String,
    /// The account that began it (its public key, hex).
    npub: String,
    /// The vault that is replaced and the catalogue it lives in (empty:
    /// the root).
    old_id: String,
    old_root: String,
    /// The catalogue of the new vault and its id.
    catalogue: String,
    to_id: String,
    /// The manifest of the new vault, as written.
    manifest: String,
    generation: u32,
    /// The manifest of the root before the switch, base64: the bytes the
    /// switch is made over, and what an undo puts back.
    root_before: String,
    started_at: u64,
    #[serde(default)]
    switched_at: u64,
    /// The switch by the clock of the server: when the storage says the
    /// pointer was written, else the time of the server right after. The
    /// seven days are counted on that clock too, and what was written into
    /// the old vault since is told against it.
    #[serde(default)]
    switched_server: u64,
    /// When the old vault goes, by the clock of this device.
    #[serde(default)]
    delete_at: u64,
    /// This device was bound to the new vault by the course.
    #[serde(default)]
    bound: bool,
    /// The root named neither the new vault nor the old one when it was
    /// last read: the start is not taken back ([`take_back`] answers
    /// `anew_superseded`), and the status does not offer it.
    #[serde(default)]
    root_other: bool,
    #[serde(default)]
    paused: String,
    #[serde(default)]
    why: String,
    /// What the last pass found in the old vault on its day: with the
    /// pause `old_in_use`, the way out the status tells.
    #[serde(default)]
    held: Option<Held>,
    /// [`Held::at`] of the last reading kept: the next one is told apart
    /// from it, also within the same second.
    #[serde(default)]
    held_at: u64,
}

impl Course {
    /// Keeps what a reading of the old vault found, as a reading of its
    /// own: its time is above the time of every reading before.
    fn hold(&mut self, mut held: Held) {
        held.at = held.at.max(self.held_at.saturating_add(1));
        self.held_at = held.at;
        self.held = Some(held);
    }

    /// The manifest of the root of before, when what the course keeps
    /// reads whole and names the place of the old vault. Anything else is
    /// never put back: an empty or foreign root in place of the pointer,
    /// and then the removal of the new vault, would leave the account with
    /// no vault at all.
    fn root_before(&self) -> Option<Vec<u8>> {
        let bytes = base64::engine::general_purpose::STANDARD.decode(&self.root_before).ok()?;
        let manifest = Manifest::from_json(&bytes).ok()?;
        (manifest.vault_id == self.old_place()).then_some(bytes)
    }

    /// Where the old vault is named by the root: its catalogue, or itself.
    fn old_place(&self) -> &str {
        if self.old_root.is_empty() {
            &self.old_id
        } else {
            &self.old_root
        }
    }
}

/// What a look read on its way, told by the status whatever it ended with.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Seen {
    #[serde(default)]
    manifest: Option<String>,
    #[serde(default)]
    escrow: Option<bool>,
    #[serde(default)]
    last_write_at: Option<u64>,
    #[serde(default)]
    watch_until: Option<u64>,
}

/// The last look of a device bound to nothing, kept for the status.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct Look {
    npub: String,
    offered: bool,
    #[serde(default)]
    why_not: Option<String>,
    #[serde(default)]
    seen: Seen,
    /// The manifest no key of the device opened, with what was tried: a
    /// status asked again does not derive every key again.
    #[serde(default)]
    closed: Option<Closed>,
    /// The escrow at the address of the words kept here that was read and
    /// opens nothing of the vault, by its `ETag`: it is not fetched again
    /// for a status (each `GET` tells the other devices of a read).
    #[serde(default)]
    escrow_read: Option<(String, String)>,
    /// The listing of the old vault a look made, for the looks of the
    /// next minutes ([`LISTED_FOR`]).
    #[serde(default)]
    listed: Option<Listed>,
}

/// [`Look::listed`]: what a listing of the vault `vault` under the root
/// `root` (the sha256 of its manifest) told, and when it was made by the
/// clock of this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Listed {
    vault: String,
    root: String,
    at: u64,
    /// The newest write, when the storage tells times.
    newest: Option<u64>,
    /// The sha256 of the names, when it does not.
    names: Option<String>,
}

impl Listed {
    /// Made for this vault under this root, minutes ago at most.
    fn fresh(&self, vault: &str, root: &str) -> bool {
        self.vault == vault && self.root == root && vault::now().abs_diff(self.at) < LISTED_FOR
    }
}

/// [`Look::closed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Closed {
    manifest: String,
    generation: u32,
    earlier: Vec<u32>,
}

/// [`SEEN_KEY`]: the names of the objects of a vault, and since when they
/// are the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Watched {
    vault: String,
    sha256: String,
    since: u64,
}

/// [`MET_KEY`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Met {
    from: String,
    to: String,
    at: u64,
    /// The catalogue the vault of this device lives in (empty: the root).
    #[serde(default)]
    root: String,
    /// The object this device wrote into its vault to say it is there
    /// ([`mark_old`]), as a key of the storage of the account.
    #[serde(default)]
    mark: Option<String>,
    /// Nothing of that vault lies there any more: no mark is written.
    #[serde(default)]
    gone: bool,
    /// The vault the root points to did not open with a key of this
    /// device ([`note_closed`]): what it is — a vault started anew or one
    /// made from the vault of this device — is not known yet, and the
    /// status says nothing of a start.
    #[serde(default)]
    closed: bool,
}

/// What the person said ([`start`]).
#[derive(Debug, Clone, Copy)]
pub struct Asked<'a> {
    /// The sha256 of the manifest they were shown (`anew.manifest`).
    pub manifest: &'a str,
    /// «No other device of mine is left that syncs.»
    pub no_other_device: bool,
    /// «The twelve words are lost», when an escrow stands.
    pub words_lost: bool,
}

fn hex(bytes: &[u8]) -> String {
    crate::nip98::hex(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// A refusal with its word.
fn no(word: &str, message: impl Into<String>) -> Stop {
    Stop::Error(recreate::refused(word, message))
}

fn of_cloud(e: CloudError) -> Stop {
    Stop::Error(AppError::other(e))
}

/// A failure of a look in the words of the commands: a storage that did
/// not answer is `vault_unreachable`, what the signer refused keeps the
/// word of the seams.
fn told(stop: Stop) -> CloudError {
    match stop {
        Stop::Pause(paused::LOCKED, why) => CloudError::new(code::LOCKED, why),
        Stop::Pause(paused::NO_IDENTITY, why) => CloudError::new(code::NO_IDENTITY, why),
        Stop::Pause(paused::OFFLINE | paused::KEY_UNREADABLE, why) => {
            CloudError::new(crate::escrow::words::VAULT_UNREACHABLE, why)
        }
        Stop::Pause(word, why) => CloudError::new(&format!("vault_{word}"), why),
        Stop::Error(e) => to_cloud(e),
    }
}

/// An error of the course in the words of the seams: a word of [`words`],
/// of the vault or of the seams keeps its code.
pub(crate) fn to_cloud(e: AppError) -> CloudError {
    const SEAMS: [&str; 6] =
        [code::LOCKED, code::NO_IDENTITY, code::MESSENGER_STOPPED, code::TRANSPORT, code::NO_HOST, code::NOT_SUPPORTED];
    let text = e.to_string();
    match text.split_once(": ") {
        Some((word, rest))
            if (word.starts_with("anew_") || word.starts_with("vault_") || SEAMS.contains(&word))
                && !word.contains(' ') =>
        {
            CloudError::new(word, rest)
        }
        _ => crate::restore::app_error(e),
    }
}

async fn load(db: &Pool<Sqlite>) -> Result<Option<Course>, Stop> {
    match settings::try_get(db, COURSE_KEY).await? {
        None => Ok(None),
        Some(json) => serde_json::from_str(&json)
            .map(Some)
            .map_err(|e| Stop::Error(AppError::Db(format!("the course of a start anew does not read: {e}")))),
    }
}

async fn save(db: &Pool<Sqlite>, c: &Course) -> Result<(), Stop> {
    Ok(settings::set_json(db, COURSE_KEY, c).await?)
}

/// The course here waits for the network: `recreate::watch` asks it again
/// in a minute, not in an hour.
pub(crate) async fn waits_for_network(db: &Pool<Sqlite>) -> bool {
    load(db).await.ok().flatten().is_some_and(|c| c.paused == paused::OFFLINE)
}

/// The course and its key go.
async fn forget(g: &Ground<'_>) -> Result<(), Stop> {
    settings::delete(g.sources.db, COURSE_KEY).await?;
    g.boxed.delete(KEY_NEW).await.map_err(recreate::of_box)
}

/// A test stops the course right after a step, as a device that dies
/// there, or changes the storage at that moment, as another device would.
#[cfg(test)]
pub(crate) type Hook = Box<dyn Fn(u8) -> bool + Send + Sync>;

#[cfg(test)]
pub(crate) static HOOK: std::sync::Mutex<Option<Hook>> = std::sync::Mutex::new(None);

#[cfg(test)]
fn halted(after: u8) -> Result<(), Stop> {
    let stop = HOOK.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|hook| hook(after));
    match stop {
        true => Err(Stop::Error(AppError::other(format!("halted after step {after}")))),
        false => Ok(()),
    }
}

#[cfg(not(test))]
fn halted(_after: u8) -> Result<(), Stop> {
    Ok(())
}

/// How far the clock of the device of a test is ahead, seconds.
#[cfg(test)]
pub(crate) static CLOCK_AHEAD: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// The clock of this device, which the days of the course are counted on
/// together with the clock of the server ([`server_now`]).
fn local_now() -> u64 {
    #[cfg(test)]
    let ahead = CLOCK_AHEAD.load(std::sync::atomic::Ordering::SeqCst);
    #[cfg(not(test))]
    let ahead = 0i64;
    u64::try_from(vault::now() as i64 + ahead).unwrap_or(0)
}

/// The time of the server now (`as_of` of its usage). Not told: a pause,
/// and nothing that waits for a day goes on.
async fn server_now(g: &Ground<'_>) -> Result<u64, Stop> {
    server_usage(g).await.map(|usage| usage.as_of)
}

/// The usage of the account as the server tells it now: its clock and
/// the state of the account.
async fn server_usage(g: &Ground<'_>) -> Result<Usage, Stop> {
    let Some(api) = g.escrow else {
        return Err(Stop::Pause(paused::OFFLINE, "no way to the server to ask its time".into()));
    };
    api.usage().await.map_err(recreate::of_signer)
}

/// Where the objects of the vault in the catalogue `old_root` (empty: at
/// the root) lie, the manifest of the root apart.
fn old_prefixes(old_root: &str) -> Vec<String> {
    match old_root.is_empty() {
        true => [origin::ORIGIN_KEY, veydan_sync::names::NAMES_KEY, "devices/", "blobs/", "large-files/"]
            .map(str::to_string)
            .to_vec(),
        false => vec![format!("{}/", catalogue_of(old_root))],
    }
}

/// `devices/<id>/seen`, at the root or in a catalogue.
pub(crate) fn is_mark(key: &str) -> bool {
    let rest = match key.split_once('/') {
        Some((first, rest)) if first.starts_with(veydan_sync::rooted::CATALOGUE_PREFIX) => rest,
        _ => key,
    };
    let parts: Vec<&str> = rest.split('/').collect();
    matches!(parts.as_slice(), ["devices", _, name] if *name == MARK)
}

/// `devices/<id>/card.bin`, at the root or in a catalogue: the card of a
/// device (platform-spec 9.8). It says what its device holds of the
/// secret, never that the vault is in use: like a mark it is no vault and
/// holds nothing on the day of the old vault.
pub(crate) fn is_card(key: &str) -> bool {
    let rest = match key.split_once('/') {
        Some((first, rest)) if first.starts_with(veydan_sync::rooted::CATALOGUE_PREFIX) => rest,
        _ => key,
    };
    veydan_sync::card::is_card_key(rest)
}

/// An object of the log or the name of a device that left the vault it was
/// carried from (`devices/carried-<…>/`, at the root or in a catalogue):
/// the move to this vault wrote it, never a device that syncs it.
pub(crate) fn is_carried(key: &str) -> bool {
    let rest = match key.split_once('/') {
        Some((first, rest)) if first.starts_with(veydan_sync::rooted::CATALOGUE_PREFIX) => rest,
        _ => key,
    };
    let parts: Vec<&str> = rest.split('/').collect();
    matches!(parts.as_slice(), ["devices", id, ..] if id.starts_with(veydan_sync::carry::CARRIED_PREFIX))
}

/// What lies of a vault in its place `there` (`at_root`: the root of the
/// storage, whose manifest is not told from a pointer): whether anything
/// of it does — an object of a device that is neither a mark nor a card,
/// its origin, in a catalogue its manifest — and the marks of late devices
/// ([`mark_old`]) and the cards of devices found there. Marks and cards
/// alone are no vault.
pub(crate) async fn lies(there: &dyn Storage, at_root: bool) -> Result<(bool, Vec<String>), veydan_sync::SyncError> {
    let (marks, objects): (Vec<String>, Vec<String>) =
        there.list("devices/").await?.into_iter().partition(|key| is_mark(key) || is_card(key));
    if !objects.is_empty() {
        return Ok((true, marks));
    }
    let kept: &[&str] = match at_root {
        true => &[origin::ORIGIN_KEY],
        false => &[origin::ORIGIN_KEY, MANIFEST_KEY],
    };
    for key in kept {
        if there.get(key).await?.is_some() {
            return Ok((true, marks));
        }
    }
    Ok((false, marks))
}

// ── The facts ───────────────────────────────────────────────────────────────

/// What a start stands on, read now.
struct Facts {
    npub: String,
    raw: Arc<dyn Storage>,
    old_id: String,
    old_root: String,
    root_bytes: Vec<u8>,
    /// The sha256 of the manifest of the old vault, hex.
    sha: String,
    keys: VaultKeys,
    phrases: vault::Phrases,
    generation: u32,
    escrow_stands: bool,
}

/// Every fact a start anew needs, read at this moment; the first one that
/// stands against it is the refusal, and one that could not be read is a
/// refusal too. `kept`: the look before, for a status asked again — never
/// given by a start. `shown`: the manifest the person was shown, when a
/// start asks.
async fn facts(
    g: &Ground<'_>,
    usage: &Usage,
    seen: &mut Seen,
    kept: &mut Look,
    shown: Option<&str>,
) -> Result<Facts, Stop> {
    let db = g.sources.db;
    vault::forget_other_account(db, g.sources.signer).await;
    // This device: no start stands on it, it is bound to nothing, and
    // nothing else stands on it.
    if load(db).await?.is_some() {
        return Err(no(words::RUNNING, "a start anew stands on this device"));
    }
    if config::load_binding(db).await.is_some() {
        return Err(no(words::VAULT_OPENS, "this device is bound to a vault: it has its key"));
    }
    if recreate::running(db).await? {
        return Err(no(recreate::words::RUNNING, "a re-creation of the vault runs on this device"));
    }
    if settings::get(db, crate::restore::RESTORE_PENDING).await.is_some() {
        return Err(no(words::RESTORE_PENDING, "a restore of the account waits to be finished on this device"));
    }
    for key in [recreate::KEY_FROM, recreate::KEY_TO] {
        if g.boxed.get(key).await.map_err(recreate::of_box)?.is_some() {
            return Err(no(recreate::words::RUNNING, "the box keeps a key of a re-creation of the vault"));
        }
    }
    // The server counts a vault in a catalogue and takes writes.
    if usage.layout < 2 {
        return Err(no(recreate::words::SERVER_NOT_READY, "the server does not count a vault in a catalogue yet"));
    }
    if matches!(usage.state, AccountState::Grace | AccountState::Suspended) {
        return Err(no(recreate::words::READ_ONLY, "the account takes no writes now"));
    }
    // The holder of the secret of the account, by an answer of now.
    let Some(pq) = g.sources.pq else {
        return Err(no(words::NOT_PROTECTED, "the messenger keeps no post-quantum secret here"));
    };
    let generation = match pq.fresh().await {
        Ok(Some(PqHeld::Secret(carried))) => carried.generation,
        Ok(Some(PqHeld::Unconfirmed { .. })) => return Err(of_cloud(vault::needs_confirm())),
        Ok(Some(PqHeld::None)) => {
            return Err(no(words::NOT_PROTECTED, "the account has no post-quantum secret: its vault opens with the key"))
        }
        Ok(None) | Err(_) => {
            return Err(no(
                vault::words::RELAYS_UNREACHABLE,
                "the relays do not answer now which secret the account has",
            ))
        }
    };
    let keys = vault::keys_of(g.sources).await.map_err(recreate::of_signer)?;
    if keys.current.as_ref().is_none_or(|key| key.generation != generation) {
        return Err(of_cloud(vault::needs_confirm()));
    }
    let phrases = vault::Phrases::of(g.sources.signer, &keys).await.map_err(recreate::of_signer)?;
    let npub = g.sources.signer.pubkey().await.map_err(recreate::of_signer)?;
    let raw: Arc<dyn Storage> =
        Arc::from((g.open)(&npub).map_err(|e| Stop::Pause(paused::OFFLINE, e.to_string()))?);

    // The vault the root names, read now.
    let Some(root_bytes) = raw.get(MANIFEST_KEY).await.map_err(recreate::of_storage)? else {
        return Err(no(words::NO_VAULT, "the storage of the account holds no vault"));
    };
    let unread = |what: &str, e: veydan_sync::SyncError| Stop::Pause(paused::OFFLINE, format!("{what}: {e}"));
    let root = Manifest::from_json(&root_bytes).map_err(|e| unread("the manifest of the root does not read whole", e))?;
    let folder = catalogue_of(&root.vault_id);
    let pointed = raw.get(&format!("{folder}/{MANIFEST_KEY}")).await.map_err(recreate::of_storage)?;
    let (manifest, old_root) = match pointed {
        Some(bytes) => {
            let there = Manifest::from_json(&bytes)
                .map_err(|e| unread("the manifest of the vault the root points to does not read whole", e))?;
            (there, root.vault_id.clone())
        }
        None => {
            // A pointer whose catalogue lost its manifest is no vault at
            // the root: nothing is told of it.
            if !raw.list(&format!("{folder}/")).await.map_err(recreate::of_storage)?.is_empty() {
                return Err(Stop::Pause(
                    paused::OFFLINE,
                    "the catalogue the root points to holds no manifest".into(),
                ));
            }
            (root, String::new())
        }
    };
    let sha = hex(&vault::manifest_sha256(&manifest));
    seen.manifest = Some(sha.clone());
    if shown.is_some_and(|shown| !shown.eq_ignore_ascii_case(&sha)) {
        return Err(no(words::CHANGED, "the vault in the storage is not the one that was shown"));
    }

    // Nothing this device keeps opens it.
    let tried =
        Closed { manifest: sha.clone(), generation, earlier: keys.earlier.iter().map(|key| key.generation).collect() };
    if kept.closed.as_ref() != Some(&tried) {
        kept.closed = None;
        match vault::opened_by(&phrases, &keys, &manifest).await.map_err(|e| unread("the manifest was not tried", e))? {
            vault::Opened::No => kept.closed = Some(tried),
            vault::Opened::Before if old_root.is_empty() => {
                return Err(no(
                    vault::words::DOWNGRADED,
                    "the vault opens with the key of the identity alone: it is joined on your word, not replaced",
                ))
            }
            vault::Opened::Leaked => {
                return Err(no(
                    words::VAULT_OPENS_LEAKED,
                    "the vault opens with a key this device keeps of a secret that may have leaked: it is not lost",
                ))
            }
            _ => return Err(no(words::VAULT_OPENS, "a key this device keeps opens the vault")),
        }
    }

    // No other catalogue: a re-creation made by a device that has the key.
    // The catalogues and the objects of the vault are listed whole, and a
    // status is asked often: a look goes by the listings of a look of the
    // last minutes under the same root, which were made past this very
    // check. A start has no look before, and lists.
    let root_sha = sha256_hex(&root_bytes);
    if !kept.listed.as_ref().is_some_and(|listed| listed.fresh(&manifest.vault_id, &root_sha)) {
        kept.listed = None;
        let except: Vec<&str> = [old_root.as_str()].into_iter().filter(|id| !id.is_empty()).collect();
        if !recreate::catalogues(raw.as_ref(), &except, &[]).await?.is_empty() {
            return Err(no(
                recreate::words::ELSEWHERE,
                "another catalogue lies in the storage: a device that has the key of the vault makes it anew",
            ));
        }
    }

    // The twelve words kept here open nothing of it.
    let store = g.store.map(|store| store(&npub));
    let own = words_here(g, store.as_deref(), &phrases, &manifest, kept).await?;
    // An escrow of the account whose words are not here.
    let escrow_stands = escrow_stands(g, store.as_deref(), own.as_deref()).await?;
    seen.escrow = Some(escrow_stands);

    // No device wrote into it within the last day.
    last_write(db, raw.as_ref(), (&manifest.vault_id, &old_root, &root_bytes), usage.as_of, seen, kept).await?;

    Ok(Facts {
        npub,
        raw,
        old_id: manifest.vault_id,
        old_root,
        root_bytes,
        sha,
        keys,
        phrases,
        generation,
        escrow_stands,
    })
}

/// The twelve words kept on this device and the escrow at their address,
/// read now: one that names the vault, or carries a secret that opens its
/// manifest, is the way to the vault and a refusal. Returns the address
/// of the words kept here, when there are any.
async fn words_here(
    g: &Ground<'_>,
    store: Option<&dyn EscrowStore>,
    phrases: &vault::Phrases,
    manifest: &Manifest,
    kept: &mut Look,
) -> Result<Option<String>, Stop> {
    let Some(words) = crate::escrow::load_rk(g.boxed).await.map_err(recreate::of_box)? else {
        return Ok(None);
    };
    let unread = |e: CloudError| Stop::Pause(paused::OFFLINE, format!("the escrow of the words kept here was not read: {e}"));
    let Some(store) = store else {
        return Err(Stop::Pause(paused::OFFLINE, "no way to the hosts of the escrow".into()));
    };
    let address = crate::escrow::address_of_key(&words).map_err(of_cloud)?;
    let Some(etag) = store.head(&address).await.map_err(unread)? else {
        return Ok(Some(address));
    };
    let etag = etag.trim().trim_matches('"').to_string();
    let known = (address.clone(), etag.clone());
    if !etag.is_empty() && kept.escrow_read.as_ref() == Some(&known) {
        return Ok(Some(address));
    }
    kept.escrow_read = None;
    match crate::escrow::look(store, &words, None, true).await.map_err(unread)? {
        crate::escrow::Standing::Read(plain, _) => {
            if plain.base.sync.vault_id == manifest.vault_id {
                return Err(no(
                    words::WORDS_OPEN,
                    "the twelve words kept on this device open an escrow with the key of this vault: restore with them",
                ));
            }
            if let Some(secret) = plain.pq.as_ref() {
                let key = VaultKey { generation: secret.generation(), key: rk::vault_key(secret.secret()) };
                let opens = vault::opens_with(phrases, &key, manifest)
                    .await
                    .map_err(|e| Stop::Pause(paused::OFFLINE, format!("the secret of the escrow was not tried: {e}")))?;
                if opens {
                    return Err(no(
                        words::WORDS_OPEN,
                        "the twelve words kept on this device open an escrow with the secret this vault is wrapped under: restore with them",
                    ));
                }
            }
            kept.escrow_read = Some(known);
        }
        crate::escrow::Standing::Unopened(_) => kept.escrow_read = Some(known),
        crate::escrow::Standing::Nothing | crate::escrow::Standing::Known => {}
    }
    Ok(Some(address))
}

/// Whether an escrow of the twelve words of the account stands whose words
/// are not on this device (`own`: the address of those that are, read and
/// found to open nothing of the vault). A doubt is «it stands».
async fn escrow_stands(g: &Ground<'_>, store: Option<&dyn EscrowStore>, own: Option<&str>) -> Result<bool, Stop> {
    let unread = |e: CloudError| Stop::Pause(paused::OFFLINE, format!("whether the account has an escrow was not answered: {e}"));
    match (own, store) {
        (Some(own), Some(store)) => match store.held().await.map_err(unread)? {
            Some(held) if held.across_hosts => Ok(held.ids.iter().any(|id| id != own)),
            _ => Ok(true),
        },
        (Some(_), None) => Ok(true),
        (None, _) => match g.escrow {
            Some(api) => recreate::escrow_exists(api, store, g.boxed).await.map_err(unread),
            None => Ok(true),
        },
    }
}

/// The newest write into the old vault, as the storage tells it: within
/// the last day of the server's clock is a vault another device still
/// syncs. A storage that tells no times is watched instead: the names of
/// its objects must stay the same for a day. The logs carried into the
/// vault on a move to it ([`is_carried`]) are no device that syncs.
async fn last_write(
    db: &Pool<Sqlite>,
    raw: &dyn Storage,
    (old_id, old_root, root_bytes): (&str, &str, &[u8]),
    now: u64,
    seen: &mut Seen,
    kept: &mut Look,
) -> Result<(), Stop> {
    let mut prefixes = vec![MANIFEST_KEY.to_string()];
    prefixes.extend(old_prefixes(old_root));
    let root = sha256_hex(root_bytes);
    // The listing of a look of the last minutes, for a look of the status
    // (a start gives none: it lists).
    let at = vault::now();
    let listed = match kept.listed.take().filter(|listed| listed.fresh(old_id, &root)) {
        Some(listed) => listed,
        None => {
            // The root this device put back itself when it took a start
            // back is no write of another device.
            let undone: Option<String> = settings::get(db, UNDONE_KEY).await;
            let own_root = undone.as_deref() == Some(root.as_str());
            let mut newest = Some(0u64);
            for prefix in &prefixes {
                match raw.list_dated(prefix).await.map_err(recreate::of_storage)? {
                    None => {
                        newest = None;
                        break;
                    }
                    Some(dated) => {
                        for (key, at) in dated {
                            if !(own_root && key == MANIFEST_KEY) && !is_carried(&key) {
                                newest = newest.map(|n| n.max(at));
                            }
                        }
                    }
                }
            }
            // No times: the names.
            let mut names = None;
            if newest.is_none() {
                let mut all = vec![root.clone()];
                for prefix in &prefixes {
                    let mut keys = raw.list(prefix).await.map_err(recreate::of_storage)?;
                    keys.retain(|key| !is_carried(key));
                    keys.sort();
                    all.extend(keys);
                }
                names = Some(sha256_hex(all.join("\n").as_bytes()));
            }
            Listed { vault: old_id.to_string(), root, at, newest, names }
        }
    };
    kept.listed = Some(listed.clone());
    if let Some(newest) = listed.newest {
        let _ = settings::delete(db, SEEN_KEY).await;
        seen.last_write_at = Some(newest);
        if newest.saturating_add(DAY) > now {
            return Err(no(
                words::IN_USE,
                "the vault was written within the last day: another device still syncs it — confirm this device from that one",
            ));
        }
        return Ok(());
    }
    let sha256 = listed.names.unwrap_or_default();
    let watched: Option<Watched> = settings::get_json(db, SEEN_KEY).await;
    match watched.filter(|w| w.vault == old_id) {
        Some(w) if w.sha256 == sha256 && w.since.saturating_add(DAY) <= now => Ok(()),
        Some(w) if w.sha256 == sha256 => {
            seen.watch_until = Some(w.since.saturating_add(DAY));
            Err(no(words::WATCHING, "the storage tells no times: the vault is watched for a day before a start"))
        }
        changed => {
            let since = Watched { vault: old_id.to_string(), sha256, since: now };
            settings::set_json(db, SEEN_KEY, &since).await?;
            seen.watch_until = Some(now.saturating_add(DAY));
            match changed {
                Some(_) => Err(no(
                    words::IN_USE,
                    "the vault changed while it was watched: another device still syncs it — confirm this device from that one",
                )),
                None => {
                    Err(no(words::WATCHING, "the storage tells no times: the vault is watched for a day before a start"))
                }
            }
        }
    }
}

/// Keeps what a look found, for the status.
async fn keep_look(db: &Pool<Sqlite>, npub: &str, found: &Result<Facts, Stop>, seen: Seen, mut kept: Look) {
    kept.npub = npub.to_string();
    kept.seen = seen;
    match found {
        Ok(_) => (kept.offered, kept.why_not) = (true, None),
        Err(stop) => {
            let word = match stop {
                Stop::Pause(word, why) => told(Stop::Pause(word, why.clone())).code,
                Stop::Error(e) => to_cloud(AppError::other(e.to_string())).code,
            };
            (kept.offered, kept.why_not) = (false, Some(word));
        }
    }
    let _ = settings::set_json(db, LOOK_KEY, &kept).await;
}

/// The look of a status: whether a start may be offered, kept for
/// [`fill`]. Nothing is written into the storage.
pub async fn look(g: &Ground<'_>, usage: &Usage) -> Result<(), CloudError> {
    let _lane = recreate::LANE.lock().await;
    let db = g.sources.db;
    let npub = g.sources.signer.pubkey().await?;
    let mut kept: Look = settings::get_json(db, LOOK_KEY).await.filter(|look: &Look| look.npub == npub).unwrap_or_default();
    let mut seen = Seen::default();
    let found = facts(g, usage, &mut seen, &mut kept, None).await;
    keep_look(db, &npub, &found, seen, kept).await;
    Ok(())
}

// ── The start ───────────────────────────────────────────────────────────────

/// `cloud_vault_start_anew` over the ground: the facts, the words of the
/// person, then the steps 1–4. Returns once this device is bound to the
/// new vault, or with the refusal and nothing changed.
pub async fn start(g: &Ground<'_>, sync: &SyncManager, usage: &Usage, asked: Asked<'_>) -> Result<(), CloudError> {
    let _lane = recreate::LANE.lock().await;
    begin(g, sync, usage, asked).await.map_err(told)
}

async fn begin(g: &Ground<'_>, sync: &SyncManager, usage: &Usage, asked: Asked<'_>) -> Result<(), Stop> {
    let db = g.sources.db;
    // A start cut off before: taken away, or found switched.
    leftover(g, sync).await?;
    let (mut seen, mut kept) = (Seen::default(), Look::default());
    let found = facts(g, usage, &mut seen, &mut kept, Some(asked.manifest)).await;
    if let Ok(npub) = g.sources.signer.pubkey().await {
        keep_look(db, &npub, &found, seen, kept).await;
    }
    let facts = found?;
    if !asked.no_other_device {
        return Err(no(words::WORD_MISSING, "a start anew needs the word that no other device of the account is left"));
    }
    if facts.escrow_stands && !asked.words_lost {
        return Err(no(
            words::WORDS_UNSAID,
            "an escrow of the twelve words of the account stands: a start anew needs the word that they are lost",
        ));
    }
    let key = facts
        .keys
        .current
        .as_ref()
        .ok_or_else(|| Stop::Error(AppError::other("no key of the secret of the account")))?;

    // Step 1.
    let (catalogue, to_id) = (Manifest::new_vault_id(), Manifest::new_vault_id());
    let passphrase = facts
        .phrases
        .v2(key, &to_id)
        .ok_or_else(|| Stop::Error(AppError::other("no passphrase for the id of a new vault")))?;
    let id = to_id.clone();
    let (manifest, vmk) = tokio::task::spawn_blocking(move || Manifest::create_with_id(&id, &passphrase))
        .await
        .map_err(AppError::other)?
        .map_err(|e| Stop::Error(AppError::other(e)))?;
    g.boxed.put(KEY_NEW, &Zeroizing::new(vmk.0)[..]).await.map_err(recreate::of_box)?;
    let json =
        String::from_utf8(manifest.to_json().map_err(|e| Stop::Error(AppError::other(e)))?).map_err(AppError::other)?;
    let mut c = Course {
        stage: stage::MADE.into(),
        npub: facts.npub.clone(),
        old_id: facts.old_id.clone(),
        old_root: facts.old_root.clone(),
        catalogue,
        to_id,
        manifest: json,
        generation: facts.generation,
        root_before: base64::engine::general_purpose::STANDARD.encode(&facts.root_bytes),
        started_at: local_now(),
        switched_at: 0,
        switched_server: 0,
        delete_at: 0,
        bound: false,
        root_other: false,
        paused: String::new(),
        why: String::new(),
        held: None,
        held_at: 0,
    };
    save(db, &c).await?;
    halted(1)?;

    // Step 2.
    let folder = recreate::rooted(&facts.raw, &c.catalogue)?;
    if !folder.put_if_absent(MANIFEST_KEY, c.manifest.as_bytes()).await.map_err(recreate::of_storage)? {
        return Err(Stop::Error(AppError::other("the catalogue of the vault started anew holds another vault")));
    }
    let npub = facts.phrases.npub.ok_or_else(|| Stop::Error(AppError::other("no key of the account")))?;
    let mut born = Origin::new(origin::kind::BORN, c.started_at, c.generation);
    // The manifest of the root of before goes with it: the device that
    // makes the start is not the only one that can put the old vault back.
    born.replaced = Some(Replaced {
        vault_id: c.old_id.clone(),
        root: c.old_root.clone(),
        at: c.started_at,
        root_before: Some(c.root_before.clone()),
    });
    vault::seal(&mut born, &c.to_id, key, &npub).map_err(of_cloud)?;
    let device = config::device_id(db).await?;
    Engine::with_key(folder, &vmk, &c.to_id, &device).write_origin(&born).await.map_err(recreate::of_storage)?;
    halted(2)?;

    // Step 3.
    switch(g, &facts.raw, &mut c, &facts.sha).await?;
    halted(4)?;

    // Step 4.
    bind(g, sync, &mut c).await?;
    for key in [LOOK_KEY, SEEN_KEY, UNDONE_KEY] {
        let _ = settings::delete(db, key).await;
    }
    Ok(())
}

/// Step 3: the root is the very one the facts were read of, the manifest
/// of the old vault too, and no other catalogue came; then the one write,
/// and the root read back. Anything else: the catalogue of this start goes
/// and the course with it — the root was never written, or names what
/// another device put there.
async fn switch(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &mut Course, old_sha: &str) -> Result<(), Stop> {
    // A root of before that the course does not keep whole is no root to
    // switch away from: the undo could never put it back.
    let before = c.root_before();
    let same_root = before.is_some()
        && raw.get(MANIFEST_KEY).await.map_err(recreate::of_storage)?.as_deref() == before.as_deref();
    let same_vault = match c.old_root.is_empty() {
        true => true,
        false => {
            let key = format!("{}/{MANIFEST_KEY}", catalogue_of(&c.old_root));
            let there = raw.get(&key).await.map_err(recreate::of_storage)?;
            there.and_then(|bytes| Manifest::from_json(&bytes).ok()).map(|m| hex(&vault::manifest_sha256(&m))).as_deref()
                == Some(old_sha)
        }
    };
    let mut except = vec![c.catalogue.as_str()];
    if !c.old_root.is_empty() {
        except.push(c.old_root.as_str());
    }
    let alone = recreate::catalogues(raw.as_ref(), &except, &[]).await?.is_empty();
    if !(same_root && same_vault && alone) {
        return give_up(g, raw, c, "the storage changed between the look and the switch").await;
    }
    // The pointer: a manifest of version 1 whose key is wrapped under a
    // passphrase thrown away, as a re-creation writes it.
    let catalogue = c.catalogue.clone();
    let (pointer, _) = tokio::task::spawn_blocking(move || {
        let mut thrown = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut thrown[..]).map_err(|e| veydan_sync::SyncError::Crypto(e.to_string()))?;
        Manifest::create_with_id(&catalogue, &Zeroizing::new(hex(&thrown[..])))
    })
    .await
    .map_err(AppError::other)?
    .map_err(|e| Stop::Error(AppError::other(e)))?;
    let bytes = pointer.to_json().map_err(|e| Stop::Error(AppError::other(e)))?;
    raw.put(MANIFEST_KEY, &bytes).await.map_err(recreate::of_storage)?;
    halted(3)?;
    match (recreate::root_names(raw.as_ref()).await?.as_deref() == Some(c.catalogue.as_str()), own_manifest(raw, c).await?) {
        (true, true) => switched(g, raw, c).await,
        _ => give_up(g, raw, c, "the root was written by another device at the same moment").await,
    }
}

/// The switch is made: its time by the clock of this device and by the
/// clock of the server — when the storage says the pointer was written,
/// else the time of the server now. A server that tells neither leaves
/// the course as it is; the next pass finds the root and asks again.
async fn switched(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &mut Course) -> Result<(), Stop> {
    let written = match raw.list_dated(MANIFEST_KEY).await.map_err(recreate::of_storage)? {
        Some(dated) => dated.into_iter().find(|(key, _)| key == MANIFEST_KEY).map(|(_, at)| at).filter(|at| *at > 0),
        None => None,
    };
    let server = match written {
        Some(at) => at,
        None => server_now(g).await?,
    };
    let now = local_now();
    c.stage = stage::SWITCHED.into();
    (c.switched_at, c.switched_server) = (now, server);
    c.delete_at = now + recreate::KEEP_OLD.as_secs();
    save(g.sources.db, c).await
}

/// The catalogue of the course still holds its vault.
async fn own_manifest(raw: &Arc<dyn Storage>, c: &Course) -> Result<bool, Stop> {
    let there = recreate::rooted(raw, &c.catalogue)?.get(MANIFEST_KEY).await.map_err(recreate::of_storage)?;
    Ok(there.and_then(|bytes| Manifest::from_json(&bytes).ok()).is_some_and(|m| m.vault_id == c.to_id))
}

/// The start did not come to its switch, or lost it: the catalogue of this
/// device goes — never one the root names (`recreate::remove_catalogue`) —
/// then the course and its key. The old vault was never touched.
async fn give_up(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &Course, why: &str) -> Result<(), Stop> {
    recreate::remove_catalogue(raw.as_ref(), &c.catalogue).await?;
    forget(g).await?;
    Err(no(recreate::words::ELSEWHERE, why))
}

/// Step 4: this device is bound to the new vault, with the slot of the
/// cycle held; its first cycle publishes what it holds, as after a vault
/// it made.
async fn bind(g: &Ground<'_>, sync: &SyncManager, c: &mut Course) -> Result<(), Stop> {
    let db = g.sources.db;
    let vmk = new_key(g).await?;
    let slot = sync
        .pause(CYCLE_WAIT)
        .await
        .ok_or_else(|| Stop::Pause(paused::OFFLINE, veydan_sync_host::join::ERR_SYNC_RUNNING.into()))?;
    if config::load_binding(db).await.is_none_or(|b| b.vault_id != c.to_id) {
        veydan_sync_host::join::bind(db, sync.registry(), &c.to_id, &vmk).await?;
    }
    config::save_root(db, &c.catalogue).await?;
    drop(slot);
    c.bound = true;
    save(db, c).await
}

async fn new_key(g: &Ground<'_>) -> Result<Vmk, Stop> {
    let bytes = g.boxed.get(KEY_NEW).await.map_err(recreate::of_box)?.ok_or_else(|| {
        Stop::Pause(paused::KEYS_LOST, "the box of the module holds no key of the vault started anew".into())
    })?;
    let raw: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| Stop::Error(AppError::other("the key of the vault started anew in the box is not 32 bytes")))?;
    Ok(Vmk(raw))
}

/// A course cut off before its switch (a device that died between the
/// steps): found switched when the root names its catalogue, else taken
/// away — the person starts again, and the facts are read again. Never
/// finished here: the switch is made only inside a call of the person.
async fn leftover(g: &Ground<'_>, sync: &SyncManager) -> Result<(), Stop> {
    let db = g.sources.db;
    let Some(mut c) = load(db).await? else {
        return Ok(());
    };
    if c.stage != stage::MADE {
        return Ok(());
    }
    let raw = account_storage(g, &c).await?;
    match recreate::root_read(raw.as_ref()).await?.as_deref() == Some(c.catalogue.as_str()) && own_manifest(&raw, &c).await? {
        true => {
            switched(g, &raw, &mut c).await?;
            bind(g, sync, &mut c).await
        }
        false => {
            recreate::remove_catalogue(raw.as_ref(), &c.catalogue).await?;
            forget(g).await
        }
    }
}

/// The storage of the account of the course, when the identity of this
/// device is that account now.
async fn account_storage(g: &Ground<'_>, c: &Course) -> Result<Arc<dyn Storage>, Stop> {
    let npub = g.sources.signer.pubkey().await.map_err(recreate::of_signer)?;
    if npub != c.npub {
        return Err(Stop::Pause(
            paused::NO_IDENTITY,
            "the identity of this device is not the account the vault was started anew for".into(),
        ));
    }
    (g.open)(&c.npub).map(Arc::from).map_err(|e| Stop::Pause(paused::OFFLINE, e.to_string()))
}

// ── The pass ────────────────────────────────────────────────────────────────

/// Goes on with the course of this device: binds it when it died before
/// that, and removes the old vault once its day has come. A wall, the
/// network, a closed lock or a root that names something else is a pause
/// the status shows.
pub async fn advance(g: &Ground<'_>, sync: &SyncManager) -> Result<(), CloudError> {
    let _lane = recreate::LANE.lock().await;
    let db = g.sources.db;
    let out = steps(g, sync).await;
    let (word, why) = match &out {
        Ok(()) => ("", String::new()),
        Err(Stop::Pause(word, why)) => (*word, why.clone()),
        Err(Stop::Error(e)) => ("", e.to_string()),
    };
    if let Ok(Some(mut c)) = load(db).await {
        if (c.paused.as_str(), c.why.as_str()) != (word, why.as_str()) {
            (c.paused, c.why) = (word.to_string(), why);
            let _ = save(db, &c).await;
        }
    }
    match out {
        Ok(()) | Err(Stop::Pause(..)) => Ok(()),
        Err(stop) => Err(told(stop)),
    }
}

async fn steps(g: &Ground<'_>, sync: &SyncManager) -> Result<(), Stop> {
    let db = g.sources.db;
    leftover(g, sync).await?;
    let Some(mut c) = load(db).await? else {
        return Ok(());
    };
    let raw = account_storage(g, &c).await?;
    if c.stage == stage::SWITCHED && !c.bound {
        root_ours(g, &raw, &c).await?;
        bind(g, sync, &mut c).await?;
    }
    if c.stage == stage::SWITCHED && local_now() >= c.delete_at {
        // What a pass before found in the old vault is found again by
        // this one, or is there no longer.
        if c.held.take().is_some() {
            save(db, &c).await?;
        }
        root_ours(g, &raw, &c).await?;
        // The seven days have passed by the clock of the server too: a
        // clock of this device that was set, or runs wrong, deletes
        // nothing early. A course that kept no time of the server waits
        // its days from now.
        let usage = server_usage(g).await?;
        let server = usage.as_of;
        if c.switched_server == 0 {
            c.switched_server = server;
        }
        let due = c.switched_server.saturating_add(recreate::KEEP_OLD.as_secs());
        if server < due {
            c.delete_at = local_now().saturating_add(due - server);
            return save(db, &c).await;
        }
        // An account that takes no writes now (its grace, suspended) is one
        // whose person may not be able to take the start back or to move a
        // device: nothing of the old vault goes while it lasts, as no start
        // is made then ([`facts`]).
        if matches!(usage.state, AccountState::Grace | AccountState::Suspended) {
            return Err(Stop::Pause(
                paused::READ_ONLY,
                "the account takes no writes now: nothing of the old vault is deleted".into(),
            ));
        }
        // And no device wrote into the old vault since the switch, nor
        // says it is there: what was found is kept for the status.
        if let Some((held, why)) = old_held(raw.as_ref(), &c).await? {
            c.hold(held);
            save(db, &c).await?;
            return Err(Stop::Pause(paused::OLD_IN_USE, why));
        }
        halted(5)?;
        // The marks are read once more, right before the deletion is
        // decided: the listing above takes its time over a large vault,
        // and a device that came back meanwhile has said so by now.
        if let Err(stop) = marks_none(raw.as_ref(), &c).await {
            if let Some((held, _)) = old_held(raw.as_ref(), &c).await? {
                c.hold(held);
                save(db, &c).await?;
            }
            return Err(stop);
        }
        c.stage = stage::DELETING.into();
        save(db, &c).await?;
    }
    if c.stage == stage::DELETING {
        remove(g, &raw, &c).await?;
    }
    Ok(())
}

/// The deletion of the old vault, decided: its objects go and the course
/// ends. The root is read again before every pass of it — a root that
/// names the old vault again keeps every object of it.
async fn remove(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &Course) -> Result<(), Stop> {
    root_ours(g, raw, c).await?;
    recreate::remove_old(raw.as_ref(), &c.old_root).await?;
    forget(g).await
}

/// What keeps the old vault on its day, if anything: an object of it
/// written since the switch, or the mark a device left there
/// ([`mark_old`]) — a device that is bound to the old vault has its key,
/// and while one says it is there nothing of the vault goes by itself.
/// The start is taken back here, or that device is moved to the new vault
/// (it takes its mark away then), or the person says the old vault goes
/// all the same ([`delete_old`]). With it, why — the pause is
/// `old_in_use`. The whole vault is listed, and every mark read: the
/// status tells the person what stands there before that word. The card
/// of a device (`card.bin`) is no write that keeps the vault.
async fn old_held(raw: &dyn Storage, c: &Course) -> Result<Option<(Held, String)>, Stop> {
    let (mut marks, mut written): (Vec<String>, Option<String>) = (Vec::new(), None);
    for prefix in old_prefixes(&c.old_root) {
        match raw.list_dated(&prefix).await.map_err(recreate::of_storage)? {
            Some(dated) => {
                for (key, at) in dated {
                    if is_mark(&key) {
                        marks.push(key);
                    } else if is_card(&key) {
                        continue;
                    } else if at >= c.switched_server && written.is_none() {
                        written = Some(key);
                    }
                }
            }
            None => marks.extend(raw.list(&prefix).await.map_err(recreate::of_storage)?.into_iter().filter(|key| is_mark(key))),
        }
    }
    let why = match (marks.first(), written.as_ref()) {
        (Some(key), _) => format!("a device bound to the old vault is there ({key}): it has its key"),
        (None, Some(key)) => format!("the old vault was written after the switch ({key})"),
        (None, None) => return Ok(None),
    };
    let mut seen = Vec::new();
    for key in marks.iter().take(MARKS_TOLD) {
        let device = key.rsplit('/').nth(1).unwrap_or_default().to_string();
        // A mark that does not read is a mark all the same.
        let at = match raw.get(key).await {
            Ok(Some(bytes)) => serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|mark| mark.get("at").and_then(serde_json::Value::as_u64))
                .unwrap_or(0),
            _ => 0,
        };
        seen.push(MarkSeen { device, name: None, at });
    }
    Ok(Some((Held { marks: seen, written_after: written.is_some(), at: vault::now() }, why)))
}

// ── The word of the person: the old vault goes all the same ─────────────────

/// `cloud_vault_start_anew_delete_old`: the person's word, on the device
/// that made the start, that the old vault goes though a device says it
/// is there or wrote into it since the switch. What may lie in the old
/// vault alone is lost with it ([`may_lose`]); the status told what stands
/// there ([`WayOut`]). Every guard of the deletion of the day but that one
/// stands: the seven days have passed on the clock of the server, the
/// account takes writes, the root names the vault started anew or one
/// made from it, no re-creation runs on this device. In the lane of the
/// course: a pass that runs ends first, and what it left is read anew.
///
/// The word is for what the person was shown, and for nothing else:
/// `read_at` names the reading the screen showed, and only the last
/// reading is taken — a pass that read the old vault since may have found
/// a device the person never saw. Then the old vault is read once more
/// under the word: a mark or a write that reading did not have is kept
/// for the status as a new reading, and nothing is deleted
/// (`anew_delete_stale`).
pub async fn delete_old(g: &Ground<'_>, sync: &SyncManager, confirm: bool, read_at: u64) -> Result<(), CloudError> {
    let _lane = recreate::LANE.lock().await;
    force(g, sync, confirm, read_at).await.map_err(told)
}

/// Whether `now` holds nothing the person was not shown in `shown`: no
/// device with a mark that `shown` does not name, no write after the
/// switch where `shown` told of none. A mark that went is no news.
fn shown_all(shown: &Held, now: &Held) -> bool {
    now.marks.iter().all(|mark| shown.marks.iter().any(|seen| seen.device == mark.device))
        && (shown.written_after || !now.written_after)
}

async fn force(g: &Ground<'_>, sync: &SyncManager, confirm: bool, read_at: u64) -> Result<(), Stop> {
    let db = g.sources.db;
    if !confirm {
        return Err(no(words::DELETE_UNCONFIRMED, "the old vault is deleted on the word of the person alone"));
    }
    leftover(g, sync).await?;
    let Some(mut c) = load(db).await? else {
        return Err(no(words::NONE, "no start anew stands on this device"));
    };
    match c.stage.as_str() {
        stage::SWITCHED => {}
        stage::DELETING => return Err(no(words::DELETING, "the deletion of the old vault began already")),
        _ => return Err(no(words::NONE, "the start anew of this device has not switched the root")),
    }
    if c.paused != paused::OLD_IN_USE {
        return Err(no(
            words::DELETE_NOT_WAITING,
            "the course does not wait on the old vault being in use: the old vault goes by itself on its day",
        ));
    }
    // The reading the person was shown is the last one made.
    let Some(shown) = c.held.clone().filter(|held| held.at == read_at) else {
        return Err(no(
            words::DELETE_STALE,
            "the old vault was read again since the person was shown what stands in it",
        ));
    };
    if recreate::running(db).await? {
        return Err(no(recreate::words::RUNNING, "a re-creation of the vault runs on this device"));
    }
    let raw = account_storage(g, &c).await?;
    match root_ours(g, &raw, &c).await {
        Ok(()) => {}
        Err(Stop::Pause(paused::OLD_IN_USE | paused::ELSEWHERE, why)) => return Err(no(words::DELETE_ROOT, why)),
        Err(stop) => return Err(stop),
    }
    let usage = server_usage(g).await?;
    if c.switched_server == 0 || usage.as_of < c.switched_server.saturating_add(recreate::KEEP_OLD.as_secs()) {
        return Err(no(
            words::DELETE_EARLY,
            "the seven days of the old vault have not passed on the clock of the server",
        ));
    }
    if matches!(usage.state, AccountState::Grace | AccountState::Suspended) {
        return Err(no(
            recreate::words::READ_ONLY,
            "the account takes no writes now: nothing of the old vault is deleted",
        ));
    }
    // And it is what stands there now: the old vault is read once more.
    if let Some((now, _)) = old_held(raw.as_ref(), &c).await? {
        if !shown_all(&shown, &now) {
            c.hold(now);
            save(db, &c).await?;
            return Err(no(
                words::DELETE_STALE,
                "the old vault holds a mark or a write the person was not shown",
            ));
        }
    }
    halted(6)?;
    c.stage = stage::DELETING.into();
    c.held = None;
    (c.paused, c.why) = (String::new(), String::new());
    save(db, &c).await?;
    remove(g, &raw, &c).await
}

/// No device left its mark in the old vault: its `devices/` alone are
/// listed, the last thing read before the deletion is decided.
async fn marks_none(raw: &dyn Storage, c: &Course) -> Result<(), Stop> {
    let prefix = match c.old_root.is_empty() {
        true => "devices/".to_string(),
        false => format!("{}/devices/", catalogue_of(&c.old_root)),
    };
    match raw.list(&prefix).await.map_err(recreate::of_storage)?.into_iter().find(|key| is_mark(key)) {
        Some(key) => Err(Stop::Pause(
            paused::OLD_IN_USE,
            format!("a device bound to the old vault is there ({key}): it has its key"),
        )),
        None => Ok(()),
    }
}

/// The root names the vault started anew, or a vault made from it (a
/// re-creation by a device that joined it): only then is anything of the
/// old vault removed. The old vault named again is `old_in_use`; anything
/// else — another vault, none, a vault that cannot be told — is the pause
/// `elsewhere`, and nothing goes.
async fn root_ours(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &Course) -> Result<(), Stop> {
    let named = recreate::root_read(raw.as_ref()).await?;
    let known = [c.catalogue.as_str(), c.old_place()];
    note_root(g.sources.db, !named.as_deref().is_some_and(|named| known.contains(&named))).await;
    if named.as_deref() == Some(c.catalogue.as_str()) {
        return Ok(());
    }
    if named.as_deref() == Some(c.old_place()) {
        return Err(Stop::Pause(paused::OLD_IN_USE, "the root names the old vault: it is not deleted".into()));
    }
    if let Some(named) = named.as_deref() {
        if made_from_new(g, raw, c, named).await? == vault::MadeFrom::Yes {
            return Ok(());
        }
    }
    Err(Stop::Pause(
        paused::ELSEWHERE,
        "the root names neither the vault started anew nor one made from it: nothing of the old vault is deleted".into(),
    ))
}

/// Keeps for the status whether the root, as it was read now, names
/// neither the new vault nor the old one ([`Course::root_other`]).
async fn note_root(db: &Pool<Sqlite>, other: bool) {
    if let Ok(Some(mut c)) = load(db).await {
        if c.root_other != other {
            c.root_other = other;
            let _ = save(db, &c).await;
        }
    }
}

/// The look of a status on the device that made a start: the root is
/// read, so that the status offers the undo only where it would be made
/// ([`note_root`]). A root that does not answer leaves what was known.
/// In the lane of the course, as every write of it: a look that read the
/// course before a step and wrote it after would put back the stage the
/// step left (a deletion begun would read as not begun, and the start be
/// taken back over a vault half removed). While a step runs the look
/// waits for nothing and writes nothing; the step reads the root itself.
async fn see_root(g: &Ground<'_>) -> Result<(), Stop> {
    let Ok(_lane) = recreate::LANE.try_lock() else {
        return Ok(());
    };
    let Some(c) = load(g.sources.db).await?.filter(|c| c.stage == stage::SWITCHED) else {
        return Ok(());
    };
    let raw = account_storage(g, &c).await?;
    let named = recreate::root_read(raw.as_ref()).await?;
    let known = [c.catalogue.as_str(), c.old_place()];
    note_root(g.sources.db, !named.as_deref().is_some_and(|named| known.contains(&named))).await;
    Ok(())
}

/// Whether the vault in the catalogue `named` was made from the vault
/// started anew, by its sealed origin.
async fn made_from_new(g: &Ground<'_>, raw: &Arc<dyn Storage>, c: &Course, named: &str) -> Result<vault::MadeFrom, Stop> {
    let there = recreate::rooted(raw, named)?;
    let Some(bytes) = there.get(MANIFEST_KEY).await.map_err(recreate::of_storage)? else {
        return Ok(vault::MadeFrom::Unsealed);
    };
    let Ok(manifest) = Manifest::from_json(&bytes) else {
        return Ok(vault::MadeFrom::Unsealed);
    };
    vault::made_from(g.sources, there.as_ref(), &manifest, &c.to_id).await.map_err(recreate::of_doubt)
}

// ── The undo ────────────────────────────────────────────────────────────────

/// `cloud_vault_start_anew_undo`: the device that made the start takes it
/// back before the deletion of the old vault begins. The root names the
/// old vault again (the very bytes of before), this device leaves the new
/// vault — what it holds stays on it — and the catalogue of the new vault
/// goes. `drop_new`: also when another device wrote into the new vault.
/// A root that names neither the new vault nor the old one is
/// `anew_superseded`: nothing is written and nothing removed — the new
/// vault may be the one another start keeps for its own seven days. A
/// root that names the old vault again only takes the catalogue of the
/// new one and the course away.
pub async fn undo(g: &Ground<'_>, sync: &SyncManager, drop_new: bool) -> Result<(), CloudError> {
    let _lane = recreate::LANE.lock().await;
    take_back(g, sync, drop_new).await.map_err(told)
}

async fn take_back(g: &Ground<'_>, sync: &SyncManager, drop_new: bool) -> Result<(), Stop> {
    let db = g.sources.db;
    leftover(g, sync).await?;
    let Some(c) = load(db).await? else {
        return Err(no(words::NONE, "no start anew stands on this device"));
    };
    if c.stage == stage::DELETING {
        return Err(no(words::DELETING, "the deletion of the old vault began: the start is not taken back"));
    }
    // A re-creation of the new vault that runs on this device has a
    // catalogue of its own: the new vault taken away under it would leave
    // that catalogue with nobody to end it, and it stands against every
    // start after. The re-creation is cancelled first.
    if recreate::running(db).await? {
        return Err(no(
            recreate::words::RUNNING,
            "a re-creation of the vault started anew runs on this device: cancel it first",
        ));
    }
    let raw = account_storage(g, &c).await?;
    let named = recreate::root_read(raw.as_ref()).await?;
    let ours = named.as_deref() == Some(c.catalogue.as_str());
    if !ours && named.as_deref() != Some(c.old_place()) {
        // Neither the new vault nor the old one: a vault made from the new
        // one, a vault started anew in its place (whose own seven days the
        // new one now waits out), or one that cannot be told. Nothing is
        // written and nothing removed.
        note_root(db, true).await;
        return Err(no(
            words::SUPERSEDED,
            "the storage names neither the vault started anew nor the vault before it: the start is not taken back",
        ));
    }
    // What is put back is read whole before anything is written.
    let before = match ours {
        true => Some(c.root_before().ok_or_else(|| {
            no(
                words::ROOT_LOST,
                "the manifest of the root of before is not kept whole on this device: nothing is put back",
            )
        })?),
        false => None,
    };
    // What another device wrote into the new vault goes with it only on
    // the person's word, wherever the root points.
    let device = config::device_id(db).await?;
    let prefix = format!("{}/devices/", catalogue_of(&c.catalogue));
    let others = raw.list(&prefix).await.map_err(recreate::of_storage)?;
    let joined = others.iter().filter_map(|key| key.strip_prefix(&prefix)).any(|rest| rest.split('/').next() != Some(&device));
    if joined && !drop_new {
        return Err(no(words::JOINED, "another device wrote into the vault started anew: taken back only on your word"));
    }
    // The cycle of this device stops before the root changes under it.
    let slot = sync
        .pause(CYCLE_WAIT)
        .await
        .ok_or_else(|| Stop::Pause(paused::OFFLINE, veydan_sync_host::join::ERR_SYNC_RUNNING.into()))?;
    if let Some(before) = before {
        raw.put(MANIFEST_KEY, &before).await.map_err(recreate::of_storage)?;
        if raw.get(MANIFEST_KEY).await.map_err(recreate::of_storage)?.as_deref() != Some(before.as_slice()) {
            return Err(Stop::Pause(paused::OFFLINE, "the root read back is not the one put back".into()));
        }
        settings::set(db, UNDONE_KEY, &sha256_hex(&before)).await?;
    }
    if config::load_binding(db).await.is_some_and(|b| b.vault_id == c.to_id) {
        veydan_sync_host::join::leave(db, sync.registry()).await?;
    }
    if ours {
        // The device stands where it stood before the start: before the
        // vault no key of it opened, as its status says again.
        settings::set(db, vault::REFUSED_KEY, vault::words::OTHER_SECRET).await?;
    }
    drop(slot);
    recreate::remove_catalogue(raw.as_ref(), &c.catalogue).await?;
    forget(g).await
}

// ── What the other parts ask ────────────────────────────────────────────────

/// A cycle of this device met the vault `to`, started anew in place of
/// `from`, the vault it is bound to (`vault::successor`).
pub(crate) async fn note_elsewhere(db: &Pool<Sqlite>, from: &str, to: &str, replaced: &Replaced) {
    let known: Option<Met> = settings::get_json(db, MET_KEY).await.filter(|met: &Met| met.from == from);
    if known.as_ref().is_some_and(|met| met.to == to && !met.closed) {
        return;
    }
    // The mark this device wrote for the same vault of its own stays its
    // mark, whichever vault it meets in place of it now.
    let (mark, gone) = known.map(|met| (met.mark, met.gone)).unwrap_or_default();
    let met = Met {
        from: from.to_string(),
        to: to.to_string(),
        at: replaced.at,
        root: replaced.root.clone(),
        mark,
        gone,
        closed: false,
    };
    let _ = settings::set_json(db, MET_KEY, &met).await;
}

/// A cycle of this device, bound to `from`, met a root that points to the
/// vault `to`, which no key of this device opens (`vault::successor`): a
/// device that is to be confirmed first, or one that missed a change of
/// the secret. Whether `to` was started anew in place of `from` cannot be
/// read — but this device has the key of `from`, and says in it that it is
/// there ([`mark_old`]): a start anew would otherwise remove `from` on its
/// day while a device with its key was waiting to be confirmed. In a
/// re-creation the mark is one object more among those step 9 removes.
pub(crate) async fn note_closed(db: &Pool<Sqlite>, from: &str, to: &str) {
    if config::load_binding(db).await.is_none_or(|binding| binding.vault_id != from) {
        return;
    }
    if settings::get_json::<Met>(db, MET_KEY).await.is_some_and(|met| met.from == from) {
        return;
    }
    let met = Met {
        from: from.to_string(),
        to: to.to_string(),
        at: 0,
        root: config::load_root(db).await,
        mark: None,
        gone: false,
        closed: true,
    };
    let _ = settings::set_json(db, MET_KEY, &met).await;
}

/// What this device noted of its vault `bound` when the root pointed away
/// from it: `Some(true)` — a vault started anew in its place, read under
/// a seal; `Some(false)` — a vault no key of this device opened.
pub(crate) async fn noted(db: &Pool<Sqlite>, bound: &str) -> Option<bool> {
    settings::get_json::<Met>(db, MET_KEY).await.filter(|met| met.from == bound).map(|met| !met.closed)
}

/// The device bound to the vault `from`, which met a vault started anew
/// in its place — or a vault it cannot open ([`note_closed`]) — says so in
/// the old vault: one object among its own
/// (`devices/<id>/seen`) — the only thing it writes there. The device
/// that made the start reads it before anything of the old vault goes
/// ([`old_held`]). Written once; a storage that refuses is asked
/// again at the next cycle. Nothing is written where the old vault no
/// longer lies.
pub(crate) async fn mark_old(db: &Pool<Sqlite>, raw: Box<dyn Storage>, from: &str) {
    let Some(mut met) = settings::get_json::<Met>(db, MET_KEY).await.filter(|met| met.from == from) else {
        return;
    };
    if met.mark.is_some() || met.gone {
        return;
    }
    let Ok(device) = config::device_id(db).await else {
        return;
    };
    let raw: Arc<dyn Storage> = Arc::from(raw);
    let Ok(there) = recreate::rooted(&raw, &met.root) else {
        return;
    };
    let wrote = async {
        if !lies(there.as_ref(), met.root.is_empty()).await?.0 {
            return Ok(None);
        }
        let key = format!("devices/{device}/{MARK}");
        let body = serde_json::json!({ "at": vault::now(), "to": met.to }).to_string();
        there.put(&key, body.as_bytes()).await?;
        Ok::<_, veydan_sync::SyncError>(Some(match met.root.is_empty() {
            true => key,
            false => format!("{}/{key}", catalogue_of(&met.root)),
        }))
    };
    match wrote.await {
        Ok(Some(key)) => met.mark = Some(key),
        Ok(None) => met.gone = true,
        Err(e) => {
            eprintln!("cloud: the device did not say in its vault that it is there: {e}");
            return;
        }
    }
    let _ = settings::set_json(db, MET_KEY, &met).await;
}

/// The device no longer stands before the vault it met: it is bound to
/// that vault now (the person moved it), or the root names its own vault
/// again (the start was taken back). Its mark goes from the old vault —
/// the device that made the start waits for nothing of this device any
/// more — and the note with it. A storage that refuses keeps both for the
/// next look.
pub(crate) async fn forget_elsewhere(db: &Pool<Sqlite>, raw: Option<&dyn Storage>) {
    let Some(met) = settings::get_json::<Met>(db, MET_KEY).await else {
        return;
    };
    if let Some(key) = met.mark.as_deref() {
        match raw {
            Some(raw) if raw.delete(key).await.is_ok() => {}
            _ => return,
        }
    }
    let _ = settings::delete(db, MET_KEY).await;
}

/// The device that met a vault started anew is no longer bound to the
/// vault that was replaced: it is bound to another (`bound`: the person
/// moved it to the vault it met, or to one made from that), or to nothing
/// (it left, and has no key of the old vault any more).
pub(crate) async fn moved_away(db: &Pool<Sqlite>, bound: Option<&str>) -> bool {
    settings::get_json::<Met>(db, MET_KEY).await.is_some_and(|met| bound != Some(met.from.as_str()))
}

/// What a look of the status found of the vault this one was started
/// anew in place of ([`old_waits`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OldSeen {
    vault: String,
    lies: bool,
    at: u64,
    /// The day of that vault (`recreate::old_day`); 0: not known.
    #[serde(default)]
    day: u64,
}

/// Whether the vault `replaced` names still lies in the storage, for the
/// status of a device of the vault started anew: no re-creation is offered
/// while it does (`recreate::words::ANEW_PENDING`) and its day has not
/// come — by the clock of this device here; the start of the re-creation
/// asks the server. Its objects are listed once in some minutes
/// ([`LISTED_FOR`]), and never again once it has gone. A storage that does
/// not answer: it waits.
pub(crate) async fn old_waits(db: &Pool<Sqlite>, raw: &Arc<dyn Storage>, replaced: &Replaced) -> bool {
    let local = local_now();
    let came = |day: u64| day > 0 && local >= day;
    let now = vault::now();
    let seen: Option<OldSeen> = settings::get_json(db, OLD_KEY).await.filter(|seen: &OldSeen| seen.vault == replaced.vault_id);
    if let Some(seen) = seen.as_ref() {
        if !seen.lies || came(seen.day) {
            return false;
        }
        if now.abs_diff(seen.at) < LISTED_FOR {
            return true;
        }
    }
    let Ok(lies) = recreate::old_lies(db, raw, replaced).await else {
        return true;
    };
    // The day by what the storage says of the root, when it tells.
    let day = match lies {
        true => recreate::old_day(raw.as_ref(), replaced).await.ok().flatten().unwrap_or(0),
        false => 0,
    };
    let _ = settings::set_json(db, OLD_KEY, &OldSeen { vault: replaced.vault_id.clone(), lies, at: now, day }).await;
    lies && !came(day)
}

/// The vaults replaced by a start anew that this device knows of: the one
/// of its own course, and the one the origin it accepted of its vault
/// names. Of its line (`recreate::own_line`).
pub(crate) async fn replaced_line(db: &Pool<Sqlite>) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(Some(c)) = load(db).await {
        out.push(c.old_id);
    }
    out.extend(vault::accepted_replaced(db).await);
    out
}

/// The identity of the device is another account: what a look found of
/// the account before says nothing of this one.
pub(crate) async fn forget_account(db: &Pool<Sqlite>) {
    for key in [LOOK_KEY, SEEN_KEY, MET_KEY, UNDONE_KEY, OLD_KEY] {
        let _ = settings::delete(db, key).await;
    }
}

/// `anew` of the status: the course of this device, the start another
/// device made, or what the last look of a device bound to nothing found.
pub(crate) async fn fill(db: &Pool<Sqlite>, status: &mut VaultStatus, bound: bool) {
    if let Ok(Some(c)) = load(db).await {
        status.anew = Some(AnewStatus {
            stage: c.stage.clone(),
            at: c.started_at,
            delete_at: c.delete_at,
            old_left: c.stage != stage::MADE,
            paused: Some(c.paused.clone()).filter(|word| !word.is_empty()),
            // Offered where it would be made: not over a root that names
            // another vault, nor under a re-creation that runs here.
            can_undo: c.stage == stage::SWITCHED && !c.root_other && !recreate::running(db).await.unwrap_or(true),
            // The word that ends the pause, with what the last pass found
            // in the old vault.
            way_out: c.held.as_ref().filter(|_| c.stage == stage::SWITCHED && c.paused == paused::OLD_IN_USE).map(|held| {
                WayOut {
                    word: WORD_DELETE_OLD.into(),
                    marks: held.marks.clone(),
                    written_after: held.written_after,
                    may_lose: [may_lose::ROWS_NOT_PULLED, may_lose::FILES_NOT_DOWNLOADED].map(str::to_string).to_vec(),
                    read_at: held.at,
                }
            }),
            ..AnewStatus::default()
        });
        return;
    }
    if status.why_not.as_deref() == Some("started_anew") {
        // When the old vault goes, as the origin of the new one tells the
        // start: until then the start is taken back on the device that
        // made it.
        let at = settings::get_json::<Met>(db, MET_KEY).await.map_or(0, |met| met.at);
        status.anew = Some(AnewStatus {
            stage: stage::ELSEWHERE.into(),
            at,
            delete_at: if at > 0 { at.saturating_add(recreate::KEEP_OLD.as_secs()) } else { 0 },
            old_left: true,
            ..AnewStatus::default()
        });
        return;
    }
    if bound || status.storage == "own" {
        return;
    }
    if let Some(look) = settings::get_json::<Look>(db, LOOK_KEY).await {
        status.anew = Some(AnewStatus {
            stage: stage::NONE.into(),
            offered: look.offered,
            why_not: look.why_not,
            manifest: look.seen.manifest,
            escrow: look.seen.escrow.map(|stands| if stands { "stands" } else { "none" }.to_string()),
            watch_until: look.seen.watch_until,
            last_write_at: look.seen.last_write_at,
            ..AnewStatus::default()
        });
    }
}

// ── In the app ──────────────────────────────────────────────────────────────

fn stopped(e: CloudError) -> AppError {
    AppError::other(e)
}

/// The look of `cloud_vault_status` on a device bound to nothing whose
/// join was refused with `vault_other_secret`: the one state a start anew
/// is for. Any other device keeps no look.
pub(crate) async fn look_app<R: Runtime>(app: &AppHandle<R>) {
    let Some(core) = app.try_state::<Core>() else {
        return;
    };
    let db = &core.db;
    // On the device that made a start the root is read for `can_undo`.
    if settings::get(db, COURSE_KEY).await.is_some() {
        let _ = recreate::with_ground(app, |g| Box::pin(async move { see_root(g).await.map_err(told).map_err(stopped) })).await;
    }
    let stuck = config::on_cloud(db).await
        && config::load_binding(db).await.is_none()
        && settings::get(db, COURSE_KEY).await.is_none()
        && settings::get(db, vault::REFUSED_KEY).await.as_deref() == Some(vault::words::OTHER_SECRET);
    if !stuck {
        if settings::get(db, LOOK_KEY).await.is_some() {
            let _ = settings::delete(db, LOOK_KEY).await;
        }
        return;
    }
    let found = match crate::client(app).usage().await {
        Ok(usage) => {
            let _ = settings::set(db, recreate::LAYOUT_KEY, &usage.layout.to_string()).await;
            recreate::with_ground(app, |g| Box::pin(async move { look(g, &usage).await.map_err(stopped) }))
                .await
                .map_err(to_cloud)
        }
        Err(e) => Err(e),
    };
    // The server did not answer: the status says so, and offers nothing.
    if let Err(e) = found {
        let mut kept: Look = settings::get_json(db, LOOK_KEY).await.unwrap_or_default();
        (kept.offered, kept.why_not) = (false, Some(crate::escrow::words::VAULT_UNREACHABLE.to_string()));
        let _ = settings::set_json(db, LOOK_KEY, &kept).await;
        eprintln!("cloud: the look of a vault to start anew did not answer: {e}");
    }
}

/// A cycle of sync soon, in the app: the device publishes what it holds.
fn sync_soon<R: Runtime>(app: &AppHandle<R>) {
    if let Some(app) = (app as &dyn Any).downcast_ref::<AppHandle>() {
        recreate::sync_soon(app);
    }
}

/// `cloud_vault_start_anew`: the person's word to start the vault of the
/// account anew (14.13). `manifest` is `anew.manifest` of the status they
/// were shown; `no_other_device` their word that no device of theirs is
/// left that syncs; `words_lost` their word that the twelve words are
/// lost, asked for when `anew.escrow` is `stands`. Every fact is read
/// again now; the answer is the status of the vault, or the word of the
/// refusal with nothing changed.
#[tauri::command]
pub async fn cloud_vault_start_anew<R: Runtime>(
    app: AppHandle<R>,
    manifest: String,
    no_other_device: bool,
    words_lost: Option<bool>,
) -> Result<VaultStatus, CloudError> {
    Box::pin(async move {
        let usage = crate::client(&app).usage().await?;
        let handle = app.clone();
        recreate::with_ground(&app, move |g| {
            Box::pin(async move {
                let sync = handle
                    .try_state::<SyncManager>()
                    .ok_or_else(|| recreate::refused(code::NOT_SUPPORTED, "this app has no sync"))?;
                let asked =
                    Asked { manifest: &manifest, no_other_device, words_lost: words_lost.unwrap_or(false) };
                start(g, &sync, &usage, asked).await.map_err(stopped)
            })
        })
        .await
        .map_err(to_cloud)?;
        sync_soon(&app);
        vault::settle_app(&app).await
    })
    .await
}

/// `cloud_vault_start_anew_undo`: the start is taken back on the device
/// that made it, while the old vault is still there ([`undo`]).
/// `drop_new`: the person's word to drop what another device wrote into
/// the new vault alone.
#[tauri::command]
pub async fn cloud_vault_start_anew_undo<R: Runtime>(
    app: AppHandle<R>,
    drop_new: Option<bool>,
) -> Result<VaultStatus, CloudError> {
    Box::pin(async move {
        let handle = app.clone();
        recreate::with_ground(&app, move |g| {
            Box::pin(async move {
                let sync = handle
                    .try_state::<SyncManager>()
                    .ok_or_else(|| recreate::refused(code::NOT_SUPPORTED, "this app has no sync"))?;
                undo(g, &sync, drop_new.unwrap_or(false)).await.map_err(stopped)
            })
        })
        .await
        .map_err(to_cloud)?;
        vault::settle_app(&app).await
    })
    .await
}

/// `cloud_vault_start_anew_delete_old`: the person's word, on the device
/// that made the start, to delete the old vault though it is in use
/// ([`delete_old`]); asked after the screen that shows `anew.way_out` of
/// the status, with `read_at` of that `way_out`. Without `confirm: true`
/// nothing is done.
#[tauri::command]
pub async fn cloud_vault_start_anew_delete_old<R: Runtime>(
    app: AppHandle<R>,
    confirm: Option<bool>,
    read_at: Option<u64>,
) -> Result<VaultStatus, CloudError> {
    Box::pin(async move {
        let handle = app.clone();
        recreate::with_ground(&app, move |g| {
            Box::pin(async move {
                let sync = handle
                    .try_state::<SyncManager>()
                    .ok_or_else(|| recreate::refused(code::NOT_SUPPORTED, "this app has no sync"))?;
                delete_old(g, &sync, confirm.unwrap_or(false), read_at.unwrap_or(0)).await.map_err(stopped)
            })
        })
        .await
        .map_err(to_cloud)?;
        vault::settle_app(&app).await
    })
    .await
}

/// One pass of the course over the app, when there is one: at every start
/// of the app, every hour, and when the lock opens or the binding changes
/// (the passes of `recreate::watch`).
pub(crate) async fn drive<R: Runtime>(app: &AppHandle<R>) {
    let Some(core) = app.try_state::<Core>() else {
        return;
    };
    if settings::get(&core.db, COURSE_KEY).await.is_none() {
        return;
    }
    let handle = app.clone();
    let went = recreate::with_ground(app, move |g| {
        Box::pin(async move {
            let sync = handle
                .try_state::<SyncManager>()
                .ok_or_else(|| recreate::refused(code::NOT_SUPPORTED, "this app has no sync"))?;
            advance(g, &sync).await.map_err(stopped)
        })
    })
    .await;
    match went {
        Ok(()) => {
            sync_soon(app);
            let _ = vault::settle_app(app).await;
        }
        Err(e) => eprintln!("cloud: the vault started anew did not go on: {e}"),
    }
}

#[cfg(test)]
#[path = "anew_tests.rs"]
mod tests;
