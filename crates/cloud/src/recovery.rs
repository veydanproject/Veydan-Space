// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The commands of the recovery of the account (internal/cloud-recovery.md
//! §3, §4, §7): the Recovery Key issued once and reissued, the restore of a
//! clean install from the 12 words, and the escrow kept current — written
//! again when the lock or the binding of sync changed ([`watch`]) and
//! compared by `HEAD` once a day ([`start_daily`]). The flows are `reissue`,
//! `restore` and `escrow`; this module binds them to the app — the lock,
//! the data file, the sync of the product and the seams of the messenger —
//! and to the screens. One lane ([`Lane`]) keeps a write of the escrow and
//! a reissue from running at once.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use veydan_core::{BoxFuture, Core};
use veydan_lock::{Event, Lock};
use veydan_recovery::{rk, Storage, SyncKeys};
use veydan_shell::seams::{
    code, pq_code, CloudError, LockBox, PeerNotes, PqAccount, PqCarried, PqHeld, SeamFuture, Signer, VaultHosts,
    VaultKey,
};
use veydan_sync::{CloudStorage, Engine, RequestSigner, SignFuture, SyncError, Vmk};
use veydan_sync_host::{config, Host, SyncManager};

use crate::escrow::{self, HttpEscrowStore, Sources, BOX};
use crate::reissue::{self, Env, Issued, NoShares};
use crate::link::VaultEntry;
use crate::restore::{self, adopt_and_bind, NewSecret, Phase, RestoreEnv, Restored, Vault};

/// How often the daily check looks whether a day passed.
const LOOK_EVERY: Duration = Duration::from_secs(3600);
/// How often the escrow in vstore is compared with the last write (§4).
const CHECK_EVERY: Duration = Duration::from_secs(24 * 3600);

/// The one lane of the escrow: a reissue, a write after a change and the
/// daily check take it in turn, so that a write under the old key never
/// lands after the reissue deleted the old escrow.
#[derive(Default)]
pub struct Lane(tokio::sync::Mutex<()>);

/// The lane of the app; a mock app without one is not guarded.
async fn take_lane<R: Runtime>(app: &AppHandle<R>) -> Option<tokio::sync::MutexGuard<'_, ()>> {
    let lane = app.try_state::<Lane>()?;
    Some(lane.inner().0.lock().await)
}

/// The event of the progress of a restore, with a [`RestoreProgress`].
pub const EVENT_RESTORE: &str = "cloud://restore";

/// What the screen of a restore hears.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RestoreProgress {
    pub phase: Phase,
}

/// The Recovery Key as a command hands it out, once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryKeyIssued {
    /// The 12 words, one space between.
    pub words: String,
    pub generation: u32,
    /// The trusted people of this device went stale in this issue, and why
    /// (`turned_off`: their config is gone on vcloud, round 11 of the
    /// review, 2; `turned_off_here`: gone by this device's own DELETE whose
    /// answer was lost, round 12, 4); absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trustees_stale: Option<crate::social::StaleReason>,
    /// Names these words: the screen gives it back to
    /// `cloud_recovery_key_confirm` (and `…_cancel`), so that the words
    /// put in force are the ones it showed.
    pub token: String,
}

impl From<Issued> for RecoveryKeyIssued {
    fn from(issued: Issued) -> Self {
        Self {
            words: issued.words.to_string(),
            generation: issued.generation,
            trustees_stale: issued.trustees_stale,
            token: issued.token,
        }
    }
}

/// What the card «Восстановление» shows of the Recovery Key on this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryKeyStatus {
    /// A key of the cloud is issued on this device: the escrow is written.
    pub issued: bool,
    pub generation: u32,
    /// Unix seconds of the last write of the escrow by this device.
    pub escrow_written_at: Option<u64>,
    /// Unix seconds of the issue of the words in force, when this device
    /// issued them ([`escrow::EscrowState::issued_at`]): what «issued» on
    /// the screen names. None when it did not (a restore, a link, words of
    /// another device) or does not know (words of a build before it): no
    /// date is said then — never that of a later write (QA 2026-12-10, D6).
    pub words_issued_at: Option<u64>,
    /// The second wrap of the lock: `1` a code, `2` the words, none without.
    pub lock_recovery_version: Option<u8>,
    /// Whether the words of the account open the lock of this device
    /// ([`crate::second_wrap::lock_words`]): `no_lock`; `under` — they
    /// do; `none` — the lock has no second wrap and no words open it yet
    /// (`lock_words_wait` says what the module waits for); `other` — the
    /// lock is under other words than the account's in force (the lock
    /// issued its own beside them, before the row said who holds its
    /// recovery, or they were replaced): both sets work as before, and
    /// the screen leads to new words (`cloud_recovery_key_reissue`),
    /// which makes them one; `unknown` — this device cannot tell.
    pub lock_words: &'static str,
    /// With `lock_words: "none"`, why the second wrap is not written,
    /// when known: `no_key_here` (the words were issued on another
    /// device: its next unlock writes the wrap), `words_wait` (new words
    /// wait for the person's word on this device), `not_confirmed` (the
    /// account does not confirm the key of this device as its one key in
    /// force), `other_escrow` (the storage names the escrow of other words
    /// of the account beside it: only new words end it, row 168 of the
    /// plan), `offline` (the storage could not be asked).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_words_wait: Option<&'static str>,
    /// The generation of the post-quantum secret the escrow this device
    /// wrote last carries; 0: it carries none. `None` before any write.
    pub escrow_pq_generation: Option<u32>,
    /// Why this device writes the escrow without the secret it holds:
    /// `shares` (a share of the twelve words left, or may have left, for a
    /// trusted person without the post-quantum seal: they had no key
    /// record, or the device did not know how it left), `answers` (every
    /// share left hybrid, but a share came back to a restore without the
    /// post-quantum seal: a trusted device of an older build) or
    /// `shares_unknown` (it cannot be told that nobody holds a share: the
    /// words were issued before this was kept, or came from an escrow that
    /// does not say — issuing new words settles it). The twelve words then
    /// do not carry the protection: it travels by another device or by the
    /// key backup. `None` also when every share of the words left hybrid
    /// and none came back otherwise ([`Self::shares_hybrid`]): the escrow
    /// carries the secret (cloud-recovery.md 8.7).
    pub escrow_pq_withheld: Option<String>,
    /// Why new words issued now would carry no post-quantum secret either,
    /// decided by the rule of the reissue before any is issued
    /// (`escrow::new_words_withhold`): `shares` — trusted people in place
    /// of whom someone has no key record this device holds, so the shares
    /// of the new words would leave classically to them. The page then
    /// offers no new words for the protection: the key backup, or the four
    /// steps of the vault (rows 276, 277 of §11 of internal/pq-plan.md).
    /// `None` where new words would carry it, and on a device that holds
    /// no secret.
    pub new_words_withheld: Option<String>,
    /// This device is to be confirmed: it writes no escrow, so the copy
    /// under the twelve words does not follow what changes here (the
    /// lock, the vault) until the device is confirmed.
    pub escrow_blocked: bool,
    /// New words «for the trusted people» are the way on
    /// (`escrow::needs_reissue`): an escrow under the twelve words in force
    /// carried the post-quantum secret of the account while shares of them
    /// went, or came back, classically (decision D25,
    /// `escrow_exposed_to_shares`), or the set of the words in force went
    /// all hybrid before the account had the protection
    /// (`escrow_pq_withheld: set_before_protection`): the secret never goes
    /// under these words, new ones carry it. The screen issues them
    /// (`cloud_recovery_key_reissue` with `for_shares`) and sets the people
    /// up after the person wrote them down. Not for an escrow that carried
    /// the secret alone (the owner's variant A, 2026-12-12): a set of such
    /// an account goes under these words with every share hybrid, and
    /// someone without a key record is not added
    /// (`cloud_trustees_setup` answers `trustee_needs_update`).
    pub shares_need_reissue: bool,
    /// Every share of the twelve words in force left hybrid and none came
    /// back to a restore without the post-quantum seal: the escrow carries
    /// the secret though trusted people hold shares (cloud-recovery.md 8.7).
    pub shares_hybrid: bool,
    /// An escrow with the post-quantum secret of the account stood under
    /// the twelve words in force while shares of them are, or were, with
    /// trusted people (`escrow::exposed_to_shares`): whoever holds the
    /// shares and a copy of that object opens the secret. The screen
    /// leads to a secret made anew and to new words.
    pub escrow_exposed_to_shares: bool,
    /// What stands at the address of the twelve words does not open with
    /// them, and this device may not write over it (`escrow_unreadable`):
    /// the copy under the words does not follow this device until it is
    /// confirmed, or until a holder of the secret writes the escrow again.
    pub escrow_unreadable: bool,
    /// New words were shown on this device and wait for the person's word
    /// that they are written down (row 134 of the plan): the words in
    /// force are still the old ones (or none, at a first issue). The
    /// screen shows them again (`cloud_recovery_key_show_once` /
    /// `cloud_recovery_key_reissue`, the same words), confirms
    /// (`cloud_recovery_key_confirm`) or gives them up
    /// (`cloud_recovery_key_cancel`). Also while words the person
    /// confirmed are not in force yet ([`Self::words_confirmed`]).
    pub words_prepared: bool,
    /// The token of those words, while [`Self::words_prepared`]: sent as
    /// `again` with the command that shows them once more, so that a
    /// row older than the box never gets other words in their place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words_token: Option<String>,
    /// The person confirmed the new words and they are still being put in
    /// force (the storage or the trusted people did not answer yet): the
    /// app carries it on by itself at every start and every hour; the old
    /// words are in force until it ends. Only `cloud_recovery_key_cancel`
    /// takes it back.
    pub words_confirmed: bool,
    /// The code the last try to put the confirmed words in force ended
    /// with, while [`Self::words_confirmed`]: `shares_not_acked`, a word
    /// of the network — it finishes by itself —, or what needs the
    /// person: `reissue_secret_needed` (the secret of the lock is asked
    /// again: `cloud_recovery_key_confirm` with `current`),
    /// `recovery_reissue_first`, `pq_needs_confirm`, `escrow_full` (cancel, then
    /// issue anew), `reissue_confirm_again` (the words are shown and
    /// confirmed once more).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words_confirmed_stuck: Option<String>,
    /// Since when the tries of this confirmation end with
    /// `words_confirmed_stuck`, unix seconds: what «finishes by itself»
    /// for longer than a day is shown as a thing for the person to look
    /// at. The wait for the trusted people is counted by the two fields
    /// below.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words_confirmed_stuck_since: Option<u64>,
    /// Since when the trusted people do not answer the confirmed words,
    /// unix seconds: the first try that ended `shares_not_acked`, kept
    /// through tries that ended on the network or a busy server, gone
    /// once their acks came or the set is no more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words_confirmed_people_since: Option<u64>,
    /// The latest try that ended so. A day or more after
    /// `words_confirmed_people_since`: the screen says that the people
    /// do not answer and names what helps without them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words_confirmed_people_last: Option<u64>,
    /// The confirmed words took the place of every other set of the
    /// account in the storage (or the write that does so left this
    /// device): the old words may open nothing any more, and
    /// `cloud_recovery_key_cancel` is refused with `reissue_pending` —
    /// given up, the account would be left without words. What is left
    /// is the lock: the screen offers no cancel and no «issue anew»,
    /// only the words once more with the secret of the lock. `false`
    /// while a cancel still leaves every other set as it was.
    #[serde(default)]
    pub words_final: bool,
    /// This device learnt that its words were replaced on another device
    /// (its escrow is gone from the storage and another one of the
    /// account stands, or its trusted people were dealt anew elsewhere):
    /// it no longer writes its escrow, and a reissue is refused with
    /// `issued_elsewhere` unless asked `anyway`. The way on: restore with
    /// the new words, reissue on the other device, or issue anew here.
    #[serde(default)]
    pub replaced_elsewhere: bool,
    /// No key of the words on this device, and another device of the
    /// account says in its card in the sync vault that it wrote the escrow
    /// of the twelve words (`veydan_sync_host::devices::account_copies`):
    /// the account has words, issued on another device (F2 of the QA of
    /// 2026-12-10). The screens say so in place of «not made yet».
    #[serde(default)]
    pub words_elsewhere: bool,
}

/// What `cloud_recovery_key_confirm` answers: the new words are in force.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryKeyConfirmed {
    pub generation: u32,
    /// As [`RecoveryKeyIssued::trustees_stale`], found at the confirmation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trustees_stale: Option<crate::social::StaleReason>,
}

fn messenger_stopped(what: &str) -> CloudError {
    CloudError::new(
        code::MESSENGER_STOPPED,
        format!("the messenger gives no {what} in this product"),
    )
}

fn seam<S: ?Sized + Send + Sync + 'static, R: Runtime>(
    app: &AppHandle<R>,
    what: &str,
) -> Result<Arc<S>, CloudError> {
    veydan_shell::seam::<S, _, _>(app).ok_or_else(|| messenger_stopped(what))
}

fn lock_of<R: Runtime>(app: &AppHandle<R>) -> Result<tauri::State<'_, Lock>, CloudError> {
    app.try_state::<Lock>()
        .ok_or_else(|| CloudError::new(code::LOCKED, "the app has no lock in place"))
}

fn core_of<R: Runtime>(app: &AppHandle<R>) -> Result<tauri::State<'_, Core>, CloudError> {
    app.try_state::<Core>()
        .ok_or_else(|| CloudError::new(code::STORAGE, "the data file is not open"))
}

/// The store of the escrow over the seams of the messenger.
fn store_of<R: Runtime>(app: &AppHandle<R>) -> Result<HttpEscrowStore, CloudError> {
    Ok(HttpEscrowStore::new(
        seam::<dyn VaultHosts, _>(app, "hosts of the vault")?,
        seam::<dyn Signer, _>(app, "signer")?,
    ))
}

/// The escrow a restore read, kept for its next steps (`escrow::ReadEscrows`).
fn read_escrows<R: Runtime>(app: &AppHandle<R>) -> Arc<escrow::ReadEscrows> {
    app.try_state::<Arc<escrow::ReadEscrows>>().map(|s| s.inner().clone()).unwrap_or_default()
}

/// The box `cloud` of the lock.
fn box_of<R: Runtime>(app: &AppHandle<R>) -> Arc<dyn LockBox> {
    veydan_shell::seams::lock_box(app, BOX)
}

/// The post-quantum secret of the account, the messenger's; none in a
/// product whose messenger keeps none.
fn pq_of<R: Runtime>(app: &AppHandle<R>) -> Option<Arc<dyn PqAccount>> {
    veydan_shell::seam::<dyn PqAccount, _, _>(app)
}

/// Step 5 and the revoke of step 7: the trusted people of this device
/// (social.rs); a product without the seam of the notes has none.
async fn shares_of<R: Runtime>(app: &AppHandle<R>) -> Box<dyn reissue::ShareDelivery> {
    match crate::social::social_of(app).await {
        Ok(social) => Box::new(social),
        Err(_) => Box::new(NoShares),
    }
}

/// The pass of the start and of every hour: a reissue left under way is
/// finished or rolled back ([`reissue::resume`]), and the escrows a
/// reissue retired are deleted, their shares revoked ([`reissue::retire`]).
/// How many retired escrows are left. The trusted people and the marks
/// kept for the pass are settled even when that part fails (second review
/// of the branch, F9), under the same lane; then the second wrap of the
/// lock is put back where its row has none ([`crate::second_wrap`]).
pub async fn settle<R: Runtime>(app: &AppHandle<R>) -> Result<usize, CloudError> {
    let _lane = take_lane(app).await;
    let left = settle_reissue(app).await;
    settle_trustees(app).await;
    settle_later_marks(app).await;
    crate::second_wrap::settle(app).await;
    left
}

/// The part of [`settle`] of the reissues; the caller holds the lane.
async fn settle_reissue<R: Runtime>(app: &AppHandle<R>) -> Result<usize, CloudError> {
    let lock = lock_of(app)?;
    let core = core_of(app)?;
    let signer = seam::<dyn Signer, _>(app, "signer")?;
    let store = store_of(app)?;
    let boxed = box_of(app);
    let pq = pq_of(app);
    let notes = veydan_shell::seam::<dyn PeerNotes, _, _>(app);
    // A revoke marked done must have gone: with the seam of the notes in
    // place, the trusted people are reached or the pass waits for the next.
    let shares: Box<dyn reissue::ShareDelivery> =
        if veydan_shell::seam::<dyn PeerNotes, _, _>(app).is_some() {
            // The pass holds the lane of the commands: it waits for no
            // ack (`Social::impatient`), the next one counts them.
            Box::new(crate::social::social_of(app).await?.impatient())
        } else {
            Box::new(NoShares)
        };
    let env = Env {
        sources: Sources {
            lock: lock.inner(),
            db: &core.db,
            signer: signer.as_ref(),
            pq: pq.as_deref(),
            api: None,
            notes: notes.as_deref(),
        },
        store: &store,
        boxed: boxed.as_ref(),
        shares: shares.as_ref(),
    };
    // A confirmation that cannot end yet does not keep the retired
    // escrows from going.
    let resumed = reissue::resume(&env).await;
    let left = reissue::retire(&env).await;
    // While words wait, both escrows are looked at every hour, the one in
    // force first (row 134 of the plan): vstore keeps two for an account,
    // and what another device writes may push one of them out.
    if reissue::load_pending(env.boxed).await?.is_some_and(|p| p.waits()) {
        for looked in [
            crate::overwritten::check(&env.sources, env.store, env.boxed).await,
            reissue::tend(&env).await,
        ] {
            if let Err(e) = looked {
                if !routine(&e) {
                    eprintln!("cloud: the escrows of the words in force and of the words that wait: {e}");
                }
            }
        }
    }
    resumed?;
    left
}

/// The shares owed to the trusted people after a rollback, and the hash
/// of a set vcloud does not keep yet (review of the branch, 5 and 9): in
/// the hourly pass and when the lock opens. Without the seam of the notes
/// there are no trusted people.
async fn settle_trustees<R: Runtime>(app: &AppHandle<R>) {
    let Ok(social) = crate::social::social_of(app).await else {
        return;
    };
    if let Err(e) = social.settle().await {
        if !routine(&e) {
            eprintln!("cloud: the trusted people were not settled: {e}");
        }
    }
}

/// An issue of the Recovery Key, its first step ([`reissue::prepare`]):
/// the first, or a new one. The words come back and wait for
/// `cloud_recovery_key_confirm`; nothing of the key in force is touched
/// until then (row 134 of the plan). A reissue that was interrupted is
/// rolled back first (see `reissue`). `for_shares`: the key is issued to
/// give shares of it to trusted people (decision D25), and its escrow
/// never carries the post-quantum secret of the account.
async fn issue<R: Runtime>(
    app: &AppHandle<R>,
    current: Option<String>,
    first: bool,
    anyway: bool,
    for_shares: bool,
    again: Option<String>,
) -> Result<RecoveryKeyIssued, CloudError> {
    let lock = lock_of(app)?;
    let core = core_of(app)?;
    let signer = seam::<dyn Signer, _>(app, "signer")?;
    let store = store_of(app)?;
    let boxed = box_of(app);
    let pq = pq_of(app);
    let notes = veydan_shell::seam::<dyn PeerNotes, _, _>(app);
    let shares = shares_of(app).await;
    let env = Env {
        sources: Sources {
            lock: lock.inner(),
            db: &core.db,
            signer: signer.as_ref(),
            pq: pq.as_deref(),
            api: None,
            notes: notes.as_deref(),
        },
        store: &store,
        boxed: boxed.as_ref(),
        shares: shares.as_ref(),
    };
    let _lane = take_lane(app).await;
    reissue::tidy(&env).await?;
    let pending = reissue::load_pending(env.boxed).await?;
    // The screen asks for words it showed before (`again`, their token):
    // those very words, or nothing. The row it was asked from may be
    // older than the box — the pass put the words in force meanwhile, or
    // they were given up —, and other words made in their place would be
    // read as the same ones shown again.
    let for_shares = match again.as_deref() {
        None => for_shares,
        Some(token) => match pending.as_ref().filter(|p| p.address == token && (p.waits() || p.confirmed())) {
            Some(shown) => shown.for_shares,
            None => {
                return Err(CloudError::new(
                    escrow::words::REISSUE_NOT_PREPARED,
                    "the words to show again do not wait on this device any more",
                ))
            }
        },
    };
    // Words already shown here are shown again, whatever the server says
    // of the account now: the person's word was asked when they were made.
    let shown = pending.is_some_and(|p| (p.waits() || p.confirmed()) && p.for_shares == for_shares);
    if !anyway && !shown {
        // An answer of the server that does not come is not a reason to refuse.
        let configured = match crate::client(app).account().await {
            Ok(account) => account.recovery.is_some_and(|r| r.configured),
            Err(_) => false,
        };
        reissue::refuse_elsewhere(&env, configured).await?;
    }
    let current = current.unwrap_or_default();
    let issued = if first {
        reissue::first_prepare(&env, &current, for_shares, anyway).await?
    } else if anyway {
        reissue::prepare_anyway(&env, &current, for_shares).await?
    } else {
        reissue::prepare(&env, &current, for_shares).await?
    };
    Ok(issued.into())
}

/// The second step of an issue, or its giving up, under the lane of the
/// escrow: what `confirm` (with the secret of the lock, when it came) or
/// `cancel` of [`reissue`] says.
async fn settle_issue<R: Runtime>(
    app: &AppHandle<R>,
    token: Option<&str>,
    confirm: Option<Option<String>>,
) -> Result<Option<reissue::Confirmed>, CloudError> {
    let lock = lock_of(app)?;
    let core = core_of(app)?;
    let signer = seam::<dyn Signer, _>(app, "signer")?;
    let store = store_of(app)?;
    let boxed = box_of(app);
    let pq = pq_of(app);
    let notes = veydan_shell::seam::<dyn PeerNotes, _, _>(app);
    let shares = shares_of(app).await;
    let env = Env {
        sources: Sources {
            lock: lock.inner(),
            db: &core.db,
            signer: signer.as_ref(),
            pq: pq.as_deref(),
            api: None,
            notes: notes.as_deref(),
        },
        store: &store,
        boxed: boxed.as_ref(),
        shares: shares.as_ref(),
    };
    let _lane = take_lane(app).await;
    reissue::tidy(&env).await?;
    match confirm {
        Some(current) => {
            let token = token.unwrap_or_default();
            Ok(Some(reissue::confirm(&env, token, current.as_deref().filter(|s| !s.is_empty())).await?))
        }
        None => {
            reissue::cancel(&env, token).await?;
            Ok(None)
        }
    }
}

/// The first setup of the recovery of the cloud on this device: a Recovery
/// Key of 12 words, the second wrap of the lock under it, the escrow in
/// vstore; the words come back once. `current` is the secret of the lock.
/// `for_shares`: the person is about to choose trusted people — the key
/// is one whose shares go out, and its escrow keeps the post-quantum
/// secret of the account out from the start (decision D25), so that the
/// setup of the people needs no second set of words.
#[tauri::command]
pub async fn cloud_recovery_key_show_once<R: Runtime>(
    current: Option<String>,
    anyway: Option<bool>,
    for_shares: Option<bool>,
    again: Option<String>,
    app: AppHandle<R>,
) -> Result<RecoveryKeyIssued, CloudError> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        issue(&app, current, true, anyway.unwrap_or(false), for_shares.unwrap_or(false), again).await
    })
    .await
}

/// A new Recovery Key in place of the one in force, all or nothing (§3).
/// `for_shares`: the new key is issued «for the trusted people» — what
/// the screen does when `cloud_trustees_setup` answered
/// `recovery_reissue_first` (or the status says `shares_need_reissue`):
/// the escrow of the new key never carries the post-quantum secret of the
/// account, the old escrow is deleted and the old words stop working as
/// in any reissue, and the people are set up only after the person has
/// the new words written down (the words come back at the end of this
/// command; no share leaves before the setup that follows it). Without
/// it a new key of an account that has no trusted people carries the
/// secret again, and no share of it may be issued.
///
/// `again` (also of `cloud_recovery_key_show_once`): the token of words
/// this device showed and that are not in force yet (`words_token` of
/// the status) — the screen asks to see those very words once more.
/// They are shown, as issued (`for_shares` is theirs); when the box
/// holds no such words any more — they were put in force meanwhile, or
/// given up — the answer is `reissue_not_prepared` and no other words
/// are made: the screen reads the status again.
#[tauri::command]
pub async fn cloud_recovery_key_reissue<R: Runtime>(
    current: Option<String>,
    anyway: Option<bool>,
    for_shares: Option<bool>,
    again: Option<String>,
    app: AppHandle<R>,
) -> Result<RecoveryKeyIssued, CloudError> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        issue(&app, current, false, anyway.unwrap_or(false), for_shares.unwrap_or(false), again).await
    })
    .await
}

/// «Я записал»: the words `cloud_recovery_key_show_once` or
/// `cloud_recovery_key_reissue` showed are written down, and only now
/// they take the place of the old ones (row 134 of the plan, §3): their
/// escrow written again and seen to stand, the shares of the new key to
/// the trusted people in place, the second wrap of the lock, the old
/// escrow deleted and the old shares revoked. Until this command the old
/// words are in force, so an answer with the new words that never reached
/// the screen loses nothing.
///
/// `token`: of the answer that showed the words. Other words than the
/// ones that wait are `reissue_not_prepared`, and nothing is put in force
/// that the screen did not show. Called twice, the second call answers
/// the same.
///
/// The person's word is kept: a failure before the wrap is written (the
/// storage or the trusted people do not answer) leaves the reissue
/// confirmed and under way — `cloud_recovery_status` says
/// `words_confirmed` — and the app carries it on at every start and every
/// hour; the command may be called again, and only
/// `cloud_recovery_key_cancel` takes it back. `current`, the secret of
/// the lock, is needed only when the lock changed since the words were
/// shown (`reissue_secret_needed` without it; the screen may as well ask
/// for the words again, which asks the secret).
#[tauri::command]
pub async fn cloud_recovery_key_confirm<R: Runtime>(
    token: String,
    current: Option<String>,
    app: AppHandle<R>,
) -> Result<RecoveryKeyConfirmed, CloudError> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let confirmed = settle_issue(&app, Some(&token), Some(current)).await?.ok_or_else(|| {
            CloudError::new(escrow::words::REISSUE_NOT_PREPARED, "no new words are prepared on this device")
        })?;
        // The status the screen reads next says what the lock is under
        // now (`lock_words`): looked at here, not only by the watcher.
        crate::second_wrap::follow(&app).await;
        Ok(RecoveryKeyConfirmed {
            generation: confirmed.generation,
            trustees_stale: confirmed.trustees_stale,
        })
    })
    .await
}

/// The words shown are given up (row 134 of the plan), confirmed or not,
/// as long as they are not in force: their escrow is deleted and they
/// open nothing, shares of them that left are revoked; the old words stay
/// in force as they were all along. `token`: when given, only the words
/// it names (`reissue_not_prepared` for others). Nothing when no words
/// wait.
#[tauri::command]
pub async fn cloud_recovery_key_cancel<R: Runtime>(token: Option<String>, app: AppHandle<R>) -> Result<(), CloudError> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move { settle_issue(&app, token.as_deref(), None).await.map(|_| ()) }).await
}

/// The post-quantum secret of the account alone from the twelve `words`,
/// on a device that has the account (`escrow::take_secret`): `{pq,
/// unconfirmed}`, `pq` being `installed` or the word the record of the
/// account refused the secret with. `bad_words`, `not_found`,
/// `escrow_invalid`, `escrow_other_account`, `escrow_no_secret`. Nothing
/// of a restore is done: no key, lock or vault is touched, and the words
/// are not kept.
#[tauri::command]
pub async fn cloud_recovery_take_secret<R: Runtime>(
    words: String,
    app: AppHandle<R>,
) -> Result<escrow::TakenSecret, CloudError> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let pq = pq_of(&app).ok_or_else(|| messenger_stopped("post-quantum secret of the account"))?;
        let signer = seam::<dyn Signer, _>(&app, "signer")?;
        let store = store_of(&app)?;
        escrow::take_secret(pq.as_ref(), signer.as_ref(), &store, &words).await
    })
    .await
}

/// What this device knows of the Recovery Key of the cloud.
#[tauri::command]
pub async fn cloud_recovery_status<R: Runtime>(
    app: AppHandle<R>,
) -> Result<RecoveryKeyStatus, CloudError> {
    let boxed = box_of(&app);
    let lock_recovery_version = match app.try_state::<Lock>() {
        Some(lock) => lock.status().await.recovery_version,
        None => None,
    };
    let (lock_words, lock_words_wait) = crate::second_wrap::lock_words(&app).await?;
    let state = escrow::load_state(boxed.as_ref()).await?;
    let rk = escrow::load_rk(boxed.as_ref()).await?;
    let pending = reissue::load_pending(boxed.as_ref()).await?;
    let held = match pq_of(&app) {
        Some(pq) => pq.held().await.ok(),
        None => None,
    };
    // As a write of now would decide, not as the last one did: trusted
    // people set up since are said at once.
    let escrow_pq_withheld = match (&rk, &held) {
        (Some(rk), Some(PqHeld::Secret(_))) => escrow::shares_withhold(boxed.as_ref(), &escrow::address_of_key(rk)?)
            .await?
            .map(str::to_string),
        _ => None,
    };
    let shares_hybrid = match &rk {
        Some(rk) => escrow::shares_hybrid(boxed.as_ref(), &escrow::address_of_key(rk)?).await?,
        None => false,
    };
    // What new words would carry: a messenger that cannot answer now (not
    // started, another identity) leaves it unsaid, never the status unread.
    let new_words_withheld = match (&rk, &held) {
        (Some(_), Some(held)) => {
            let notes = veydan_shell::seam::<dyn PeerNotes, _, _>(&app);
            match escrow::new_words_withhold(held, notes.as_deref(), boxed.as_ref()).await {
                Ok(word) => word.map(str::to_string),
                Err(e) => {
                    eprintln!("cloud: what new words would carry is not known: {e}");
                    None
                }
            }
        }
        _ => None,
    };
    Ok(RecoveryKeyStatus {
        issued: rk.is_some(),
        generation: escrow::load_generation(boxed.as_ref()).await?,
        escrow_written_at: state.as_ref().map(|s| s.written_at),
        words_issued_at: match &rk {
            Some(rk) => {
                let address = escrow::address_of_key(rk)?;
                state.as_ref().filter(|s| s.address == address).and_then(|s| s.issued_at)
            }
            None => None,
        },
        lock_recovery_version,
        lock_words,
        lock_words_wait,
        escrow_pq_generation: state.as_ref().map(|s| s.pq_generation),
        escrow_pq_withheld,
        new_words_withheld,
        // Only an escrow that holds a secret this device could neither
        // take nor call dead is left alone (`escrow::learn`).
        escrow_blocked: rk.is_some()
            && !matches!(held, Some(PqHeld::Secret(_)))
            && state.as_ref().is_some_and(|s| s.pq_generation > 0 && s.pq_refused_at.is_some()),
        shares_need_reissue: match &rk {
            Some(rk) => escrow::needs_reissue(boxed.as_ref(), &escrow::address_of_key(rk)?).await?,
            None => false,
        },
        shares_hybrid,
        escrow_exposed_to_shares: match &rk {
            Some(rk) => escrow::exposed_to_shares(boxed.as_ref(), &escrow::address_of_key(rk)?).await?,
            None => false,
        },
        escrow_unreadable: rk.is_some() && state.as_ref().is_some_and(|s| s.unopened_sha256.is_some()),
        words_prepared: pending.as_ref().is_some_and(|p| p.waits() || p.confirmed()),
        words_token: pending.as_ref().filter(|p| p.waits() || p.confirmed()).map(|p| p.address.clone()),
        words_confirmed: pending.as_ref().is_some_and(|p| p.confirmed()),
        words_confirmed_stuck: pending.as_ref().filter(|p| p.confirmed()).and_then(|p| p.stuck.clone()),
        words_confirmed_stuck_since: pending.as_ref().filter(|p| p.confirmed()).and_then(|p| p.stuck_since),
        words_confirmed_people_since: pending.as_ref().filter(|p| p.confirmed()).and_then(|p| p.people_since),
        words_confirmed_people_last: pending.as_ref().filter(|p| p.confirmed()).and_then(|p| p.people_last),
        words_final: pending.as_ref().is_some_and(|p| p.confirmed() && p.replaces()),
        replaced_elsewhere: rk.is_some() && state.as_ref().is_some_and(|s| s.replaced_at.is_some()),
        words_elsewhere: rk.is_none() && words_elsewhere(&app).await,
    })
}

/// Another device of the account told, in its card, of the escrow of the
/// twelve words it wrote ([`RecoveryKeyStatus::words_elsewhere`]).
async fn words_elsewhere<R: Runtime>(app: &AppHandle<R>) -> bool {
    match app.try_state::<Core>() {
        Some(core) => veydan_sync_host::devices::account_copies(&core.db).await.escrow.is_some(),
        None => false,
    }
}

/// [`RequestSigner`] of the backend of the vault over a [`Signer`]: the
/// one in memory during a restore.
struct SignerRequests(Arc<dyn Signer>);

impl RequestSigner for SignerRequests {
    fn authorization<'a>(
        &'a self,
        method: &'a str,
        url: &'a str,
        payload_sha256: Option<[u8; 32]>,
        created_at: u64,
    ) -> SignFuture<'a> {
        Box::pin(async move {
            let event = self
                .0
                .nip98_at(method, url, payload_sha256, created_at)
                .await
                .map_err(|e| SyncError::Auth(e.to_string()))?;
            crate::nip98::authorization(&event).map_err(|e| SyncError::Crypto(e.to_string()))
        })
    }
}

/// [`RestoreEnv`] of the running app.
struct AppRestoreEnv {
    app: AppHandle,
}

impl AppRestoreEnv {
    /// The hosts of `storage[]` of the manifest, for the backend `cloud`.
    async fn vault_hosts(&self) -> Result<Vec<String>, CloudError> {
        Ok(
            seam::<dyn VaultHosts, _>(&self.app, "hosts of the vault")?
                .storage_hosts()
                .await?
                .into_iter()
                .map(|h| h.url)
                .collect(),
        )
    }

    /// Step 3 ([`RestoreEnv::open_vault`]). A storage of the user's own is
    /// found by what the escrow or the link says of it: it must answer and
    /// hold this very vault, or the device would be bound to an empty
    /// place and call it joined. Veydan Cloud too, where a vault made anew
    /// lives in the catalogue the root points to (§14.4): taken there when
    /// it is this vault, `vault_newer` when it is another, out of reach
    /// otherwise. A vault made anew after the one named is taken when the
    /// secret that came vouches for it (third review, D1).
    async fn open_where_it_lives(
        &self,
        signer: Arc<dyn Signer>,
        sync: &SyncKeys,
        pq: Option<&PqCarried>,
    ) -> Result<restore::Taken, CloudError> {
        let device = config::device_id(self.db()).await.map_err(restore::app_error)?;
        if sync.storage == Storage::Cloud {
            let hosts = self.vault_hosts().await?;
            let key = pq.map(|pq| VaultKey { generation: pq.generation, key: rk::vault_key(&pq.secret) });
            return take_on_cloud(&hosts, signer, sync, key.as_ref(), &device).await;
        }
        let mut cfg = config::load_config(self.db()).await;
        escrow::apply_storage(&mut cfg, &sync.storage);
        let storage = config::build_storage(&cfg).map_err(unreachable)?;
        let engine = Engine::with_key(storage, &Vmk(sync.vmk), &sync.vault_id, &device);
        engine.verify_manifest().await.map_err(unreachable)?;
        Ok(restore::Taken { engine, sync: sync.clone(), ancestors: Vec::new(), moves: 0 })
    }
}

/// Step 3 of a restore or a link on Veydan Cloud, as the app makes it
/// (§7, 14.4): the storage of `hosts`, every request signed by `signer` —
/// the nsec of the escrow or of the link, in memory —, and the vault `sync`
/// names taken where it lives, or the successor of it that `key` (of the
/// secret that came) vouches for ([`crate::vault::take`]). `device`: the id
/// of this device.
pub(crate) async fn take_on_cloud(
    hosts: &[String],
    signer: Arc<dyn Signer>,
    sync: &SyncKeys,
    key: Option<&VaultKey>,
    device: &str,
) -> Result<restore::Taken, CloudError> {
    let storage = CloudStorage::new(hosts, Arc::new(SignerRequests(signer.clone())))
        .map_err(|e| CloudError::new(code::NO_HOST, e.to_string()))?;
    let carried = key.map(|key| (signer.as_ref() as &dyn Signer, key));
    let took = crate::vault::take(Box::new(storage), &Vmk(sync.vmk), &sync.vault_id, device, carried).await?;
    Ok(restore::Taken {
        engine: took.engine,
        sync: SyncKeys::cloud(took.vault_id, took.vmk.0),
        ancestors: took.ancestors,
        moves: took.moves,
    })
}

/// A storage of the user's own that does not answer, is not on this device
/// or holds another vault (§7).
fn unreachable(e: impl std::fmt::Display) -> CloudError {
    CloudError::new(escrow::words::VAULT_UNREACHABLE, e.to_string())
}

/// The line of the log of a vault that step 3 of a restore, of a recovery
/// through the trusted people or of a link did not open: the code and the
/// reason, which no screen shows (row 278 of §11 of internal/pq-plan.md:
/// `vault_unreachable` once of three, the reason written nowhere). The
/// reason is what the way to the storage said, through [`loggable`]: on
/// Veydan Cloud the object, the status and the word of vstore, its request
/// id, the addresses of its hosts (`CloudStorage` takes none with a user
/// name or a query); no error of the way carries the words, the nsec, the
/// key of the vault, a header or a signature.
fn not_opened(e: &CloudError, storage: &Storage) -> String {
    format!(
        "cloud: the sync vault was not opened for a restore or a link (storage {}): {}: {}",
        storage.name(),
        e.code,
        loggable(&e.message, storage)
    )
}

/// `text` as the log may keep it: the credentials of a storage of the
/// user's own (the access key and the secret of S3, the user name and the
/// password of WebDAV) put out of it, and so any user name or password
/// written into an address (`https://user:secret@host/` → `https://host/`),
/// where a transport error repeats the address of the storage.
fn loggable(text: &str, storage: &Storage) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + "://".len());
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '(' | ')' | '<' | '>' | '"' | '\'' | ','))
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        out.push_str(authority.rsplit_once('@').map_or(authority, |(_, host)| host));
        rest = &tail[end..];
    }
    out.push_str(rest);
    let credentials: [&str; 2] = match storage {
        Storage::S3 { access_key, secret_key, .. } => [access_key.as_str(), secret_key.as_str()],
        Storage::WebDav { username, password, .. } => [username.as_str(), password.as_str()],
        Storage::Cloud | Storage::Folder { .. } => ["", ""],
    };
    for credential in credentials.into_iter().filter(|c| !c.is_empty()) {
        out = out.replace(credential, "[hidden]");
    }
    out
}

/// [`VaultEntry`] of the running app: the vault of this device for a link
/// (§6) — its keys and storage on the old device, the entry of §7 on the
/// new one.
pub struct AppVault {
    app: AppHandle,
}

impl AppVault {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

impl VaultEntry for AppVault {
    fn keys(&self) -> SeamFuture<'_, Option<SyncKeys>> {
        Box::pin(async move {
            let db = &core_of(&self.app)?.db;
            // The vault of another account is never sent: the device linked
            // joins by the identity, as a first sign-in (platform-spec 9.9).
            if let Some(signer) = veydan_shell::seam::<dyn Signer, _, _>(&self.app) {
                if escrow::own_vault(db, signer.as_ref()).await.is_err() {
                    return Ok(None);
                }
            }
            escrow::sync_keys(db).await
        })
    }

    fn opens_by_nsec(&self) -> SeamFuture<'_, bool> {
        Box::pin(async move { Ok(crate::vault::opens_by_nsec(&core_of(&self.app)?.db).await) })
    }

    fn enter<'a>(
        &'a self,
        nsec: &'a zeroize::Zeroizing<[u8; 32]>,
        sync: &'a SyncKeys,
        pq: Option<&'a PqCarried>,
        password: Option<&'a str>,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let env = AppRestoreEnv {
                app: self.app.clone(),
            };
            let _lane = take_lane(&self.app).await;
            restore::enter(&env, nsec, sync, pq, password).await
        })
    }
}

impl RestoreEnv for AppRestoreEnv {
    fn lock(&self) -> &Lock {
        self.app.state::<Lock>().inner()
    }

    fn db(&self) -> &sqlx::Pool<sqlx::Sqlite> {
        &self.app.state::<Core>().inner().db
    }

    fn has_identity(&self) -> BoxFuture<'_, Result<bool, CloudError>> {
        Box::pin(async move {
            match seam::<dyn Signer, _>(&self.app, "signer")?.pubkey().await {
                Ok(_) => Ok(true),
                Err(e) if e.is(code::NO_IDENTITY) => Ok(false),
                Err(e) => Err(e),
            }
        })
    }

    fn open_vault<'a>(
        &'a self,
        signer: Arc<dyn Signer>,
        sync: &'a SyncKeys,
        pq: Option<&'a PqCarried>,
    ) -> BoxFuture<'a, Result<restore::Taken, CloudError>> {
        Box::pin(async move {
            let opened = self.open_where_it_lives(signer, sync, pq).await;
            // The screen shows the code alone: the reason goes to the log
            // (row 278 of §11 of internal/pq-plan.md).
            if let Err(e) = &opened {
                eprintln!("{}", not_opened(e, &sync.storage));
            }
            opened
        })
    }

    fn adopt_vault_key<'a>(
        &'a self,
        engine: &'a Engine,
        sync: &'a SyncKeys,
    ) -> BoxFuture<'a, Result<bool, CloudError>> {
        Box::pin(async move {
            let core = core_of(&self.app)?;
            let manager = self.app.try_state::<SyncManager>().ok_or_else(|| {
                CloudError::new(code::STORAGE, "the sync of the product is not in place")
            })?;
            // The settings of sync take the storage of the vault before the
            // row is adopted, or the device would stand «joined» on a folder
            // that is not set (seen in E1).
            let mut cfg = config::load_config(&core.db).await;
            escrow::apply_storage(&mut cfg, &sync.storage);
            cfg.enabled = true;
            if sync.storage == Storage::Cloud {
                // The files of profiles stay off on Veydan Cloud until the
                // person says yes (plan 4.7).
                cfg.profile_files = false;
                let hosts = self.vault_hosts().await?;
                config::save_cloud_hosts(&core.db, &hosts)
                    .await
                    .map_err(restore::app_error)?;
            }
            config::save_config(&core.db, &cfg)
                .await
                .map_err(restore::app_error)?;
            let vmk = Vmk(sync.vmk);
            adopt_and_bind(&Host::App(&self.app), engine, &core, manager.registry(), &vmk)
                .await
                .map_err(restore::app_error)
        })
    }

    fn import_identity<'a>(&'a self, nsec: &'a [u8; 32]) -> BoxFuture<'a, Result<(), CloudError>> {
        Box::pin(async move {
            seam::<dyn Signer, _>(&self.app, "signer")?
                .import_for_restore(nsec)
                .await
        })
    }

    fn pq(&self) -> Option<Arc<dyn PqAccount>> {
        pq_of(&self.app)
    }

    fn identity_key(&self) -> BoxFuture<'_, Result<Option<String>, CloudError>> {
        Box::pin(async move {
            match seam::<dyn Signer, _>(&self.app, "signer")?.pubkey().await {
                Ok(key) => Ok(Some(key)),
                Err(e) if e.is(code::NO_IDENTITY) => Ok(None),
                Err(e) => Err(e),
            }
        })
    }

    fn leave_vault<'a>(&'a self, account: &'a str, keep: bool) -> BoxFuture<'a, Result<(), CloudError>> {
        Box::pin(async move {
            let core = core_of(&self.app)?;
            let manager = self.app.try_state::<SyncManager>().ok_or_else(|| {
                CloudError::new(code::STORAGE, "the sync of the product is not in place")
            })?;
            // As a switch: no cycle runs while the device leaves its vault.
            let slot = manager
                .pause(veydan_sync_host::join::SLOT_WAIT)
                .await
                .ok_or_else(|| CloudError::new(code::STORAGE, veydan_sync_host::join::ERR_SYNC_RUNNING))?;
            let left = veydan_sync_host::switch::leave_for(&Host::App(&self.app), &core, manager.registry(), account, keep)
                .await
                .map_err(restore::app_error);
            drop(slot);
            let forgot = left?;
            eprintln!(
                "cloud restore: the vault of the account before is left for the account that comes; {} items of it went from this device, {} stay",
                forgot.removed, forgot.kept
            );
            Ok(())
        })
    }
}

/// Scenario 3 (§7), before anything is written: the 12 words checked, the
/// device found clean, the escrow read and opened — whether the account
/// has a lock, so that the screen asks a secret of it only then.
#[tauri::command]
pub async fn cloud_restore_peek(words: String, app: AppHandle) -> Result<restore::Peeked, CloudError> {
    Box::pin(restore_peek(words, None, app)).await
}

/// [`cloud_restore_peek`]; `account`: the key of a request through the
/// trusted people, which the escrow must be of (N4 of the second
/// re-review).
pub(crate) async fn restore_peek(
    words: String,
    account: Option<[u8; 32]>,
    app: AppHandle,
) -> Result<restore::Peeked, CloudError> {
    let http = store_of(&app)?;
    let read = read_escrows(&app);
    let store = escrow::ReadOnce { inner: &http, read: &read };
    let env = AppRestoreEnv { app: app.clone() };
    let lane = take_lane(&app).await;
    let peeked = restore::peek_for(&env, &store, &words, account.as_ref()).await;
    drop(lane);
    // The card vstore sends of this read is not a warning here (F6).
    if let Ok(core) = core_of(&app) {
        escrow::keep_own_reads(&core.db).await;
    }
    peeked
}

/// Scenario 3 (§7): the 12 words of a clean install, the escrow, the six
/// steps in their order, the secret of the lock — the one it has (`old`),
/// a new one, or none for an account without a lock. The progress goes to
/// the screen as [`EVENT_RESTORE`]. `without_vault` is the person's answer
/// to `vault_unreachable`: the identity and the lock without the storage.
/// Afterwards the escrow is written again when the lock was set up anew
/// around a vault that was joined, so it carries the key in use; whether
/// that worked goes back to the screen as `escrow_refreshed`.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn cloud_restore_with_words(
    words: String,
    password: Option<String>,
    kind: Option<String>,
    hint: Option<String>,
    old: Option<bool>,
    without_vault: Option<bool>,
    app: AppHandle,
) -> Result<Restored, CloudError> {
    restore_with_words(words, None, password, kind, hint, old, without_vault, escrow::ClassicalAnswers::default(), app).await
}

/// [`cloud_restore_with_words`], and through the trusted people:
/// `answers` — the shares of the words that came back in a NIP-44 wrap,
/// written down (the words as classical ones) before any escrow under them
/// is (`escrow::mark_answered_classically`, cloud-recovery.md 8.7).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn restore_with_words(
    words: String,
    account: Option<[u8; 32]>,
    password: Option<String>,
    kind: Option<String>,
    hint: Option<String>,
    old: Option<bool>,
    without_vault: Option<bool>,
    answers: escrow::ClassicalAnswers,
    app: AppHandle,
) -> Result<Restored, CloudError> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let http = store_of(&app)?;
        let read = read_escrows(&app);
        let store = escrow::ReadOnce { inner: &http, read: &read };
        let boxed = box_of(&app);
        let env = AppRestoreEnv { app: app.clone() };
        let progress = {
            let app = app.clone();
            move |phase: Phase| {
                let _ = app.emit(EVENT_RESTORE, RestoreProgress { phase });
            }
        };
        let lane = take_lane(&app).await;
        let restored = restore::restore_for(
            &env,
            &store,
            boxed.as_ref(),
            &words,
            NewSecret {
                password: password.unwrap_or_default().trim().to_string(),
                kind,
                hint,
                old: old == Some(true),
            },
            Vault::of(without_vault),
            &answers,
            account.as_ref(),
            &progress,
        )
        .await;
        // The card vstore sends of this read is not a warning here (F6).
        if let Ok(core) = core_of(&app) {
            escrow::keep_own_reads(&core.db).await;
        }
        let mut restored = restored?;
        read.forget();
        drop(lane);
        // Without the vault there is no binding to write of: the escrow in
        // vstore stands as it was read, and names the vault still; a write
        // it owes (a classical answer) is made once the vault is bound —
        // the binding writes the escrow (`watch`), and only a `PUT` clears
        // the debt (third review, 9).
        let owed = escrow::write_owed(boxed.as_ref()).await.unwrap_or(false);
        if (restored.lock == restore::LockOutcome::Reinstalled || owed) && restored.vault_joined {
            restored.escrow_refreshed = Some(match refresh_escrow(&app).await {
                Ok(_) => true,
                Err(e) => {
                    eprintln!("cloud: the escrow was not written after the restore: {e}");
                    false
                }
            });
        }
        // A device bound to the vault syncs at once, as after a join in the
        // settings (`start_first_cycle`): it waited for its interval, or
        // for «Open» of the done screen, minutes with nothing pulled (QA
        // 2026-12-10, R4-7).
        if restored.vault_joined {
            let _ = app.emit(veydan_sync_host::EVENT_STATUS, ());
            crate::recreate::sync_soon(&app);
        }
        Ok(restored)
    })
    .await
}

/// Runs `work` with the sources of the escrow of this device: the lock,
/// the data file, the signer of the messenger, the store and the box.
async fn with_sources<R, T, F>(app: &AppHandle<R>, work: F) -> Result<T, CloudError>
where
    R: Runtime,
    F: for<'a> FnOnce(
        &'a Sources<'a>,
        &'a HttpEscrowStore,
        &'a dyn LockBox,
    ) -> BoxFuture<'a, Result<T, CloudError>>,
{
    let boxed = box_of(app);
    let lock = lock_of(app)?;
    let core = core_of(app)?;
    let signer = seam::<dyn Signer, _>(app, "signer")?;
    let store = store_of(app)?;
    let pq = pq_of(app);
    let notes = veydan_shell::seam::<dyn PeerNotes, _, _>(app);
    // The server of the account, for what only it says of the trusted
    // people (`escrow::configured_elsewhere`).
    let api = crate::client(app);
    let sources = Sources {
        lock: lock.inner(),
        db: &core.db,
        signer: signer.as_ref(),
        pq: pq.as_deref(),
        api: Some(api.as_ref()),
        notes: notes.as_deref(),
    };
    let _lane = take_lane(app).await;
    work(&sources, &store, boxed.as_ref()).await
}

/// Writes the escrow again when a field changed since the last write by
/// this device (§4); nothing when the recovery is not set up here.
pub async fn refresh_escrow<R: Runtime>(app: &AppHandle<R>) -> Result<bool, CloudError> {
    refresh_escrow_with(app, false).await
}

/// [`refresh_escrow`]; `force`: compared with the server whatever this
/// device wrote last (the step of the deletion of a re-creation).
pub async fn refresh_escrow_with<R: Runtime>(app: &AppHandle<R>, force: bool) -> Result<bool, CloudError> {
    with_sources(app, |sources, store, boxed| {
        // What the look reads is told to the vault: an escrow written over
        // by a device that names a vault before this one (`overwritten`).
        Box::pin(crate::overwritten::refresh(sources, store, boxed, force))
    })
    .await
}

/// Before shares of the Recovery Key in force leave this device for `n`
/// trusted people, `k` of them enough: its escrow is looked at and
/// written, now and not in the background, with the numbers of the
/// trusted people already, and the key is marked as one whose shares are
/// out and how they leave (`escrow::refresh_announcing`). `hybrid`: every
/// share leaves in a hybrid wrap (asked of the relays first,
/// `Social::set_form`), the escrow keeps the post-quantum secret of the
/// account and nothing below applies (cloud-recovery.md 8.7). Otherwise
/// the escrow is written without the secret. A share travels in a NIP-44 wrap;
/// whoever keeps it and later computes the trustees' keys rebuilds the
/// Recovery Key and opens every escrow that ever stood under it — so a
/// key whose escrow carried the secret gets no shares at all (decision
/// D25 of internal/pq-plan.md): `recovery_reissue_first`, by what this
/// device wrote or read under the key or by what the look finds now
/// (another device with the same words may have put the secret there).
/// The person is then given new twelve words «for the trusted people»
/// (`cloud_recovery_key_reissue` with `for_shares`), whose escrow never
/// carries the secret, and sets the people up under those. An escrow
/// that cannot be read or written refuses the setup too: no share is
/// sent.
pub async fn announce_shares<R: Runtime>(app: &AppHandle<R>, k: u8, n: u8, hybrid: bool) -> Result<(), CloudError> {
    let boxed = box_of(app);
    if escrow::load_rk(boxed.as_ref()).await?.is_none() {
        // No key, no shares: the setup says so.
        return Ok(());
    }
    with_sources(app, |sources, store, boxed| {
        // Through `overwritten`, as every look of the escrow in force.
        Box::pin(crate::overwritten::refresh_announcing(sources, store, boxed, k, n, hybrid))
    })
    .await?;
    Ok(())
}

/// A share of the key whose escrow is at `address` came back to this
/// device in a NIP-44 wrap, on the way of the trusted people to its locked
/// screen (cloud-recovery.md 8.7): the key is written down as a classical
/// one and its escrow is written again without the post-quantum secret, in
/// the background.
pub(crate) async fn answered_classically<R: Runtime>(
    app: &AppHandle<R>,
    address: &str,
    answers: &escrow::ClassicalAnswers,
) -> Result<(), CloudError> {
    escrow::mark_answered_classically(box_of(app).as_ref(), address, answers).await?;
    escrow::write_once_more(box_of(app).as_ref(), address).await?;
    crate::social::refresh_escrow_later(app);
    Ok(())
}

/// The marks of classical answers the background of the locked screen
/// gave up on (review of the branch, 14): the hourly pass of this run
/// tries them; a restart loses them, as before.
#[derive(Default)]
pub(crate) struct LaterMarks(std::sync::Mutex<Vec<(String, escrow::ClassicalAnswers)>>);

/// Hands the mark of `answers` under the key at `address` to the hourly
/// pass, once.
pub(crate) fn keep_for_settle<R: Runtime>(app: &AppHandle<R>, address: &str, answers: &escrow::ClassicalAnswers) {
    let Some(later) = app.try_state::<LaterMarks>() else {
        return;
    };
    let mut marks = later.0.lock().unwrap_or_else(|p| p.into_inner());
    if !marks.iter().any(|(a, m)| a == address && m == answers) {
        marks.push((address.to_string(), answers.clone()));
    }
}

/// The hourly pass over [`LaterMarks`]: each is tried once, what does not
/// take stays. How many are left.
pub(crate) async fn settle_later_marks<R: Runtime>(app: &AppHandle<R>) -> usize {
    let Some(later) = app.try_state::<LaterMarks>() else {
        return 0;
    };
    let marks = std::mem::take(&mut *later.0.lock().unwrap_or_else(|p| p.into_inner()));
    let mut left = Vec::new();
    for (address, answers) in marks {
        if let Err(e) = answered_classically(app, &address, &answers).await {
            if !routine(&e) {
                eprintln!("cloud: a classical answer is still not written down: {e}");
            }
            left.push((address, answers));
        }
    }
    let mut marks = later.0.lock().unwrap_or_else(|p| p.into_inner());
    for mark in left {
        if !marks.contains(&mark) {
            marks.push(mark);
        }
    }
    marks.len()
}

/// The daily check of §4: what this device would write is gathered (the
/// lock must be open: while it is closed the check fails silently and is
/// tried again within the hour), then the object in vstore is compared by
/// `HEAD` with the one this device wrote or read last; another one is
/// read, what it teaches is taken, and it is written again only when it
/// differs from what this device would write (`escrow::check`).
pub async fn check_escrow<R: Runtime>(app: &AppHandle<R>) -> Result<bool, CloudError> {
    with_sources(app, |sources, store, boxed| {
        Box::pin(crate::overwritten::check(sources, store, boxed))
    })
    .await
}

/// What a card of another device that tells anew of the escrow it wrote
/// wakes ([`watch`], `veydan_sync_host::devices::escrow_told`): another
/// device may have issued new words, and their confirmation deleted the
/// escrow of the words of this device. That escrow is asked for by a
/// `HEAD` alone — nothing is read, so nothing is told to the devices of
/// the owner — and only when it is gone is the look of [`check_escrow`]
/// made: it writes the escrow again, or learns that the words were
/// replaced (`escrow::write_vanished`) and tells the messenger
/// (`escrow::note`) within the cycle that brought the card, not at the
/// daily look (№3 of the review of 2026-12-12, the review of the seams).
/// Nothing on a device without an escrow, or that knows already that its
/// words were replaced. `true` when the look wrote.
pub(crate) async fn look_when_gone<R: Runtime>(app: &AppHandle<R>) -> Result<bool, CloudError> {
    let boxed = box_of(app);
    let Some(state) = escrow::load_state(boxed.as_ref()).await? else {
        return Ok(false);
    };
    if state.replaced_at.is_some() {
        return Ok(false);
    }
    let store = store_of(app)?;
    if escrow::EscrowStore::head(&store, &state.address).await?.is_some() {
        return Ok(false);
    }
    check_escrow(app).await
}

/// Whether a refusal of a write of the escrow is the ordinary state of a
/// device — the lock closed, no identity, no vault, the messenger off —
/// and not worth a line.
fn routine(e: &CloudError) -> bool {
    [
        code::LOCKED,
        code::NO_IDENTITY,
        code::MESSENGER_STOPPED,
        code::NO_HOST,
        escrow::words::NO_SYNC_VAULT,
        escrow::words::VAULT_MOVED,
        // Another key came; the switch of sync settles it by itself.
        escrow::words::ACCOUNT_SWITCHING,
        // The escrow holds a secret this device can neither take nor
        // call dead, and is left alone: its status says so.
        pq_code::NEEDS_CONFIRM,
        // The account has not settled on the secret of this device yet:
        // written once its record came back (the messenger says so).
        pq_code::UNSETTLED,
        // What stands there does not open and this device may not write
        // over it: its status says so.
        escrow::words::ESCROW_UNREADABLE,
    ]
    .iter()
    .any(|word| e.is(word))
}

/// Writes the escrow again in the background, after a change.
fn refresh_later(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        if let Err(e) = refresh_escrow(&app).await {
            if !routine(&e) {
                eprintln!("cloud: the escrow was not written after a change: {e}");
            }
        }
    });
}

/// [`refresh_later`] with a look at what stands at the address whatever
/// this device wrote last (`HEAD`, and a read of another object).
fn look_later(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        if let Err(e) = refresh_escrow_with(&app, true).await {
            if !routine(&e) {
                eprintln!("cloud: the escrow was not looked at after a change of the post-quantum secret: {e}");
            }
        }
    });
}

/// §4, «перезаписывается при любом изменении поля»: the module hears the
/// lock (`Unlocked` after `set`, `Reset` after `reset` and `wipe`,
/// `Changed` after a synced row or a stored wrap), the binding of sync
/// (saved or cleared) and its settings (where the vault lives), and the
/// post-quantum secret of the account ([`PqAccount::changes`]), and writes
/// the escrow again when a field changed; and the cards of the other
/// devices that tell anew of the escrow they wrote, after which it asks
/// whether its own escrow still stands ([`look_when_gone`]).
/// Called in the setup of the module; the lane is put in place here.
pub fn watch(app: AppHandle) {
    app.manage(Lane::default());
    app.manage(LaterMarks::default());
    app.manage(crate::second_wrap::Passes::default());
    let on_binding = app.clone();
    config::on_binding_changed(Arc::new(move || refresh_later(on_binding.clone())));
    // A card of another device tells anew of the escrow it wrote: whether
    // the escrow of this device still stands is asked now
    // ([`look_when_gone`]), not at the daily look.
    let on_cards = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            veydan_sync_host::devices::escrow_told().notified().await;
            let app = on_cards.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = look_when_gone(&app).await {
                    if !routine(&e) {
                        eprintln!("cloud: the escrow was not looked at after a card of another device: {e}");
                    }
                }
            });
        }
    });
    // The post-quantum secret of the account was made, taken or made anew,
    // the device became one to be confirmed, or its record was written
    // over another one of its generation: the escrow follows, and what
    // stands at its address is looked at whatever this device wrote last
    // — a device that made a secret at the same moment may have put its
    // own there, and which of the two stays is the messenger's to say
    // (`escrow::learn`).
    if let Some(pq) = pq_of(&app) {
        let on_pq = app.clone();
        tauri::async_runtime::spawn(async move {
            let Ok(mut changes) = pq.changes().await else {
                return;
            };
            while changes.recv().await.is_some() {
                look_later(on_pq.clone());
            }
        });
    }
    let Some(lock) = app.try_state::<Lock>() else {
        return;
    };
    let mut events = lock.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(Event::Unlocked) => {
                    crate::second_wrap::later(app.clone());
                    refresh_later(app.clone());
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move { settle_trustees(&app).await });
                }
                Ok(Event::Changed) => {
                    // A row that sync brought, or a wrap stored: whose
                    // the recovery of the lock is, and what its wrap is
                    // under, are looked at again.
                    crate::second_wrap::follow_later(app.clone());
                    refresh_later(app.clone())
                }
                Ok(Event::Reset) => {
                    crate::second_wrap::later(app.clone());
                    refresh_later(app.clone());
                }
                Ok(Event::Locked) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    refresh_later(app.clone())
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

/// At the start and then every hour, [`settle`]: a reissue left under way
/// and the escrows retired, until none is left. Once a day (first an hour
/// after the start): the escrow in vstore is compared by `HEAD` with the
/// last write of this device (§4).
pub fn start_daily(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut checked: Option<Instant> = None;
        loop {
            if let Err(e) = settle(&app).await {
                if !routine(&e) {
                    eprintln!("cloud: the retired escrow of a reissue: {e}");
                }
            }
            tokio::time::sleep(LOOK_EVERY).await;
            if checked.is_some_and(|at| at.elapsed() < CHECK_EVERY) {
                continue;
            }
            match check_escrow(&app).await {
                Ok(_) => checked = Some(Instant::now()),
                Err(e) => {
                    if !routine(&e) {
                        eprintln!("cloud: the daily check of the escrow: {e}");
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A product whose messenger offers no seams: the commands say so, and
    /// the status of a device without a lock is empty.
    /// Review of the branch, 14: a mark the background gave up on waits for
    /// the hourly pass, once however often it is handed over, and stays
    /// while the box is closed.
    #[tokio::test]
    async fn a_mark_that_never_took_waits_for_the_hourly_pass() {
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        handle.manage(LaterMarks::default());
        let answers = escrow::ClassicalAnswers { indexes: vec![1], k: 2 };
        keep_for_settle(&handle, "ab", &answers);
        keep_for_settle(&handle, "ab", &answers);
        assert_eq!(settle_later_marks(&handle).await, 1, "kept while the box is closed, once");
        assert_eq!(settle_later_marks(&handle).await, 1);
    }

    /// Second review of the branch, F9: a pass whose reissue part cannot
    /// run (here: no data file) still reaches what follows it — the marks
    /// kept for it are written down.
    #[tokio::test]
    async fn the_pass_goes_on_past_a_reissue_it_cannot_settle() {
        use veydan_core::{db, Schema};
        let dir = tempfile::tempdir().expect("dir");
        let schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, schema]).await.expect("db");
        let lock = Lock::new(pool.clone());
        lock.open_default().await.expect("open");
        lock.set(Some("4821".into()), None, Some("pin".into()), None).await.expect("set");
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        handle.manage(lock);
        handle.manage(LaterMarks::default());
        let answers = escrow::ClassicalAnswers { indexes: vec![1], k: 2 };
        keep_for_settle(&handle, "ab", &answers);
        let e = settle(&handle).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::STORAGE), "no data file");
        let left = handle.state::<LaterMarks>().0.lock().expect("marks").len();
        assert_eq!(left, 0, "the mark was written down by the pass");
        pool.close().await;
    }

    /// Row 134 of the plan, through the commands of the app, over the real
    /// lock, its real box and the data file: the words a command shows
    /// wait for `cloud_recovery_key_confirm`. An answer that is lost loses
    /// nothing — the old words open the lock, the status says words wait,
    /// the same words are shown again — and words given up
    /// (`cloud_recovery_key_cancel`) leave the old ones in force.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_commands_keep_the_old_words_until_the_new_ones_are_confirmed() {
        use escrow::testing::{signer, FakeVstore};
        use veydan_core::{db, Directory, Schema};
        const PIN: &str = "4821";
        let dir = tempfile::tempdir().expect("dir");
        let schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, schema]).await.expect("db");
        let lock = Lock::new(pool.clone());
        lock.open_default().await.expect("open");
        lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.expect("set");
        config::save_binding(
            &pool,
            &config::VaultBinding {
                vault_id: "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c".into(),
                vmk_b64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x77; 32]),
            },
        )
        .await
        .expect("binding");
        let signer = signer([0x42; 32]);
        let vstore = Arc::new(FakeVstore::default());
        *vstore.identity.lock().expect("identity") = Some(signer.pubkey().await.expect("pubkey"));
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        handle.manage(lock);
        handle.manage(Core::new(pool.clone(), dir.path().to_owned(), Directory::default()));
        veydan_shell::provide::<dyn Signer, _, _>(&handle, signer);
        veydan_shell::provide::<dyn VaultHosts, _, _>(&handle, vstore.clone() as Arc<dyn VaultHosts>);
        let opens = |words: String| {
            let handle = handle.clone();
            async move { handle.state::<Lock>().recovery_check(&words).await.is_ok() }
        };
        let objects = || vstore.objects.lock().expect("objects").len();

        // F2 of the QA of 2026-12-10: no words here, and another device of
        // the account says in its card that it wrote the escrow — the
        // account has words, issued there.
        assert!(!cloud_recovery_status(handle.clone()).await.expect("status").words_elsewhere);
        let others = serde_json::json!([
            { "id": "phone", "name": "Phone", "own": false, "copies": { "escrow": 1 } },
            { "id": "this", "name": "This", "own": true },
        ]);
        veydan_core::settings::set(&pool, "sync_devices", &others.to_string()).await.expect("list");
        let status = cloud_recovery_status(handle.clone()).await.expect("status");
        assert!(status.words_elsewhere && !status.issued, "words of the account, issued on another device");

        // The first issue: shown, then confirmed.
        let first = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, handle.clone()).await.expect("shown");
        let status = cloud_recovery_status(handle.clone()).await.expect("status");
        assert!(status.words_prepared && !status.issued, "the words wait, none are in force");
        cloud_recovery_key_confirm(first.token.clone(), None, handle.clone()).await.expect("confirmed");
        let status = cloud_recovery_status(handle.clone()).await.expect("status");
        assert!(status.issued && !status.words_prepared && !status.words_confirmed);
        assert!(!status.words_elsewhere, "the words in force are this device's");
        assert!(opens(first.words.clone()).await);

        // A reissue whose answer is lost: the old words are in force.
        let lost = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, handle.clone()).await.expect("shown");
        assert_ne!(lost.words, first.words);
        assert!(opens(first.words.clone()).await, "the old words open the lock");
        let status = cloud_recovery_status(handle.clone()).await.expect("status");
        assert!(status.issued && status.words_prepared && status.generation == 1);
        // The hourly pass leaves them waiting.
        settle(&handle).await.expect("the pass");
        assert!(cloud_recovery_status(handle.clone()).await.expect("status").words_prepared);
        // And looks at both escrows while they wait (B1): the one of the
        // words that wait, dropped by the storage, is written again.
        vstore.objects.lock().expect("objects").remove(&lost.token);
        assert_eq!(objects(), 1);
        settle(&handle).await.expect("the pass");
        assert_eq!(objects(), 2, "the escrow of the words that wait is back");
        // Asked again: the same words.
        let again = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, handle.clone()).await.expect("again");
        assert_eq!((again.words.as_str(), again.token.as_str()), (lost.words.as_str(), lost.token.as_str()));
        // A confirmation that names other words than the ones that wait
        // puts nothing in force (M2).
        let other = cloud_recovery_key_confirm(first.token.clone(), None, handle.clone()).await.err().map(|e| e.code);
        assert_eq!(other.as_deref(), Some(escrow::words::REISSUE_NOT_PREPARED));
        assert!(opens(first.words.clone()).await && !opens(lost.words.clone()).await);

        // Given up: the old words stand, the escrow of the others is gone.
        assert_eq!(objects(), 2);
        cloud_recovery_key_cancel(Some(lost.token.clone()), handle.clone()).await.expect("given up");
        assert_eq!(objects(), 1);
        assert!(!cloud_recovery_status(handle.clone()).await.expect("status").words_prepared);
        assert!(opens(first.words.clone()).await);

        // Shown anew and confirmed: only now the old words are retired.
        let next = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, handle.clone()).await.expect("shown");
        assert_ne!(next.words, lost.words);
        let confirmed = cloud_recovery_key_confirm(next.token.clone(), None, handle.clone()).await.expect("confirmed");
        assert_eq!(confirmed.generation, cloud_recovery_status(handle.clone()).await.expect("status").generation);
        assert!(opens(next.words.clone()).await, "the new words open the lock");
        assert!(!opens(first.words.clone()).await, "the old ones do not");
        assert_eq!(objects(), 1, "the old escrow is gone");
        // Said twice, the confirmation answers the same; with nothing to
        // give up the cancel does nothing.
        cloud_recovery_key_confirm(next.token.clone(), None, handle.clone()).await.expect("again");
        cloud_recovery_key_cancel(None, handle.clone()).await.expect("nothing waits");
        assert!(opens(next.words.clone()).await);
        pool.close().await;
    }

    /// Words the person issued on purpose although the account has a
    /// recovery set up elsewhere (`anyway`) wait for the confirmation;
    /// the card was left. Asked again without that word — the page shows
    /// what waits — the same words come: the question "issued on another
    /// device" was answered when they were made. With nothing waiting
    /// the same call is refused as ever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_that_wait_are_shown_again_whatever_the_server_says_of_the_account() {
        use escrow::testing::{signer, FakeVstore};
        use veydan_core::{db, Directory, Schema};
        const PIN: &str = "4821";
        let dir = tempfile::tempdir().expect("dir");
        let schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, schema]).await.expect("db");
        let lock = Lock::new(pool.clone());
        lock.open_default().await.expect("open");
        lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.expect("set");
        config::save_binding(
            &pool,
            &config::VaultBinding {
                vault_id: "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c".into(),
                vmk_b64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x77; 32]),
            },
        )
        .await
        .expect("binding");
        let signer = signer([0x42; 32]);
        let vstore = Arc::new(FakeVstore::default());
        *vstore.identity.lock().expect("identity") = Some(signer.pubkey().await.expect("pubkey"));
        let fake = crate::fake::Fake::start(2).await;
        fake.add_account();
        let api = Arc::new(fake.client());
        crate::api::CloudApi::recovery_config_put(api.as_ref(), 2, 3, 1, None, None, None, None).await.expect("a recovery set up on another device");
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        handle.manage(lock);
        handle.manage(Core::new(pool.clone(), dir.path().to_owned(), Directory::default()));
        veydan_shell::provide::<dyn Signer, _, _>(&handle, signer);
        veydan_shell::provide::<dyn VaultHosts, _, _>(&handle, vstore.clone() as Arc<dyn VaultHosts>);
        veydan_shell::provide::<dyn crate::api::CloudApi, _, _>(&handle, api as Arc<dyn crate::api::CloudApi>);

        let refused = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, handle.clone()).await.err().map(|e| e.code);
        assert_eq!(refused.as_deref(), Some(escrow::words::ISSUED_ELSEWHERE));
        let shown = cloud_recovery_key_show_once(Some(PIN.into()), Some(true), None, None, handle.clone()).await.expect("on purpose");
        let again = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, handle.clone()).await.expect("what waits is shown again");
        assert_eq!((again.words.as_str(), again.token.as_str()), (shown.words.as_str(), shown.token.as_str()));
        cloud_recovery_key_cancel(Some(shown.token), handle.clone()).await.expect("given up");
        let refused = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, handle.clone()).await.err().map(|e| e.code);
        assert_eq!(refused.as_deref(), Some(escrow::words::ISSUED_ELSEWHERE), "nothing waits: asked as ever");
        pool.close().await;
    }

    /// A device of the account at `vstore`, for the commands: its own
    /// data file, lock and box, the identity of the account.
    async fn device_at(
        vstore: &Arc<escrow::testing::FakeVstore>,
    ) -> (tauri::App<tauri::test::MockRuntime>, sqlx::Pool<sqlx::Sqlite>, tempfile::TempDir) {
        use veydan_core::{db, Directory, Schema};
        let dir = tempfile::tempdir().expect("dir");
        let schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, schema]).await.expect("db");
        let lock = Lock::new(pool.clone());
        lock.open_default().await.expect("open");
        lock.set(Some("4821".into()), None, Some("pin".into()), None).await.expect("set");
        config::save_binding(
            &pool,
            &config::VaultBinding {
                vault_id: "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c".into(),
                vmk_b64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x77; 32]),
            },
        )
        .await
        .expect("binding");
        let signer = escrow::testing::signer([0x42; 32]);
        *vstore.identity.lock().expect("identity") = Some(signer.pubkey().await.expect("pubkey"));
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        handle.manage(lock);
        handle.manage(Core::new(pool.clone(), dir.path().to_owned(), Directory::default()));
        veydan_shell::provide::<dyn Signer, _, _>(&handle, signer);
        veydan_shell::provide::<dyn VaultHosts, _, _>(&handle, vstore.clone() as Arc<dyn VaultHosts>);
        (app, pool, dir)
    }

    /// Round 3 of the review, through the commands of the app, two devices
    /// of one account at one vstore.
    ///
    /// B1: the account has words and no trusted people, so vcloud knows of
    /// no recovery. A device signed in by the key alone is refused the
    /// first issue (`issued_elsewhere`: the storage holds an escrow of the
    /// account) — and the same command with `anyway`, the person's word to
    /// issue anew, issues. Round 4: one set of words per account, the last
    /// one confirmed. The words issued anew stand beside those of the
    /// first device until the person confirms — a cancel loses nothing —
    /// and the confirmation makes them the account's only set. A reissue
    /// beside two escrows (`escrow_full`) goes with `anyway` too: handed
    /// out with nothing written, and every other escrow replaced once
    /// confirmed.
    ///
    /// B2 (3): the first device then finds its escrow gone and another in
    /// its place: the status says `replaced_elsewhere`, nothing is written,
    /// and a reissue there is refused until asked `anyway`. Confirmed, its
    /// words are the account's in their turn, and the other device learns
    /// it and writes nothing back: no set is written over another unseen.
    ///
    /// m4: a confirmation that cannot end says why in the status.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_without_the_words_issues_anew_only_on_the_persons_word() {
        const PIN: &str = "4821";
        let vstore = Arc::new(escrow::testing::FakeVstore::default());
        let objects = || vstore.objects.lock().expect("objects").len();
        let keys = || {
            let mut keys: Vec<String> = vstore.objects.lock().expect("objects").keys().cloned().collect();
            keys.sort();
            keys
        };
        let code = |e: CloudError| e.code;
        let (app_a, pool_a, _dir_a) = device_at(&vstore).await;
        let a = app_a.handle().clone();
        let first = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, a.clone()).await.expect("shown");
        cloud_recovery_key_confirm(first.token.clone(), None, a.clone()).await.expect("confirmed");
        assert!(!cloud_recovery_status(a.clone()).await.expect("status").replaced_elsewhere);

        // B1: a new device of the account, signed in by its key.
        let (app_n, pool_n, _dir_n) = device_at(&vstore).await;
        let n = app_n.handle().clone();
        let refused = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, n.clone()).await.err().map(code);
        assert_eq!(refused.as_deref(), Some(escrow::words::ISSUED_ELSEWHERE));
        assert_eq!(objects(), 1, "nothing was written");
        assert!(!cloud_recovery_status(n.clone()).await.expect("status").words_prepared);
        // Issued anew: beside the words of the first device, which
        // nothing replaces before the person confirms — a cancel leaves
        // them as they were.
        let dropped = cloud_recovery_key_show_once(Some(PIN.into()), Some(true), None, None, n.clone()).await.expect("anew");
        assert_eq!(objects(), 2);
        cloud_recovery_key_cancel(Some(dropped.token.clone()), n.clone()).await.expect("given up");
        assert_eq!(keys(), vec![first.token.clone()], "a cancel loses nothing");
        let anew = cloud_recovery_key_show_once(Some(PIN.into()), Some(true), None, None, n.clone()).await.expect("anew");
        assert!(keys().contains(&first.token), "not before the person confirms");
        // Confirmed: the account's one set of words.
        cloud_recovery_key_confirm(anew.token.clone(), None, n.clone()).await.expect("confirmed");
        assert!(cloud_recovery_status(n.clone()).await.expect("status").issued);
        assert_eq!(keys(), vec![anew.token.clone()], "the last words confirmed are the account's");
        // Its next reissue beside two escrows (a record of another
        // device, as a build before the round left it): nothing is
        // replaced unasked, and asked, nothing before the confirmation.
        let other = "ab".repeat(32);
        vstore.objects.lock().expect("objects").insert(other.clone(), vec![1; 64]);
        let full = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, n.clone()).await.err().map(code);
        assert_eq!(full.as_deref(), Some(escrow::words::ESCROW_FULL));
        assert_eq!(objects(), 2);
        let next = cloud_recovery_key_reissue(Some(PIN.into()), Some(true), None, None, n.clone()).await.expect("anew");
        let mut both = vec![other.clone(), anew.token.clone()];
        both.sort();
        assert_eq!(keys(), both, "handed out, and nothing written or replaced");
        assert!(cloud_recovery_status(n.clone()).await.expect("status").words_prepared);
        cloud_recovery_key_confirm(next.token.clone(), None, n.clone()).await.expect("confirmed");
        assert_eq!(keys(), vec![next.token.clone()]);

        // B2 (3): the first device learns that its words were replaced.
        assert!(!check_escrow(&a).await.expect("the daily look"));
        assert_eq!(objects(), 1, "it writes nothing back");
        let status = cloud_recovery_status(a.clone()).await.expect("status");
        assert!(status.issued && status.replaced_elsewhere);
        let refused = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, a.clone()).await.err().map(code);
        assert_eq!(refused.as_deref(), Some(escrow::words::ISSUED_ELSEWHERE));
        let own = cloud_recovery_key_reissue(Some(PIN.into()), Some(true), None, None, a.clone()).await.expect("anew");
        let mut both = vec![next.token.clone(), own.token.clone()];
        both.sort();
        assert_eq!(keys(), both, "beside the words of the other device, until confirmed");

        // m4: the wrap kept is of no use (the key row changed since): the
        // confirmation stays confirmed and the status says what it needs.
        let boxed = box_of(&a);
        let mut pending = reissue::load_pending(boxed.as_ref()).await.expect("pending").expect("waits");
        pending.wrap = None;
        boxed.put(reissue::KEY_PENDING, &serde_json::to_vec(&pending).expect("json")).await.expect("put");
        let needed = cloud_recovery_key_confirm(own.token.clone(), None, a.clone()).await.err().map(code);
        assert_eq!(needed.as_deref(), Some(escrow::words::REISSUE_SECRET_NEEDED));
        let status = cloud_recovery_status(a.clone()).await.expect("status");
        assert!(status.words_confirmed);
        assert_eq!(status.words_confirmed_stuck.as_deref(), Some(escrow::words::REISSUE_SECRET_NEEDED));
        // Round 5: since when, and nothing was replaced yet — a cancel
        // would still leave the other set as it is.
        assert!(status.words_confirmed_stuck_since.is_some());
        assert!(!status.words_final);
        assert_eq!(keys(), both);
        cloud_recovery_key_confirm(own.token.clone(), Some(PIN.into()), a.clone()).await.expect("with the secret");
        let status = cloud_recovery_status(a.clone()).await.expect("status");
        assert!(status.issued && !status.words_confirmed && !status.replaced_elsewhere);
        assert_eq!(status.words_confirmed_stuck, None);
        assert_eq!(keys(), vec![own.token.clone()], "one set of words: the last confirmed");
        // The other device learns it in its turn, and writes nothing back.
        assert!(!check_escrow(&n).await.expect("the daily look"));
        assert!(cloud_recovery_status(n.clone()).await.expect("status").replaced_elsewhere);
        assert_eq!(keys(), vec![own.token.clone()]);
        pool_a.close().await;
        pool_n.close().await;
    }

    /// №3 of the review of 2026-12-12, the review of the seams, through the
    /// commands of the app: two devices of one account at one vstore, each
    /// with the seam of the messenger. A computer updated from 5.2 keeps
    /// the words of before the count of the shares and made the
    /// post-quantum secret itself: its escrow goes without it
    /// (`shares_unknown`), and the messenger is told so. The phone,
    /// confirmed, issues new words with the secret; their confirmation
    /// deletes the escrow of the words of before. An ordinary pass of the
    /// computer learns nothing; the card of the phone wakes the look
    /// ([`look_when_gone`]), which finds the escrow gone and another in its
    /// place, and the messenger is told that nothing is known here of the
    /// words in force — at every pass and look from then on, never the
    /// «no secret» of the words of before, and nothing is written back.
    /// The way back: the escrow of the computer stands again, its daily
    /// look takes the mark back, and the note comes again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_whose_words_were_replaced_elsewhere_tells_the_messenger_it_knows_nothing_of_them() {
        const PIN: &str = "4821";
        const PQS: [u8; 32] = [0x5a; 32];
        let vstore = Arc::new(escrow::testing::FakeVstore::default());
        let keys = || {
            let mut keys: Vec<String> = vstore.objects.lock().expect("objects").keys().cloned().collect();
            keys.sort();
            keys
        };
        let (app_c, pool_c, _dir_c) = device_at(&vstore).await;
        let computer = app_c.handle().clone();
        let c_pq = Arc::new(escrow::testing::FakePq::default());
        veydan_shell::provide::<dyn PqAccount, _, _>(&computer, c_pq.clone() as Arc<dyn PqAccount>);
        // The words of 5.2: issued before the secret, and the box of that
        // build kept no mark of their shares.
        let words = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, computer.clone()).await.expect("shown");
        cloud_recovery_key_confirm(words.token.clone(), None, computer.clone()).await.expect("confirmed");
        let c_box = box_of(&computer);
        c_box.delete(escrow::KEY_SHARES).await.expect("as a build before left it");
        // The secret is made here: the look that follows (`look_later`).
        c_pq.hold(1, PQS);
        refresh_escrow_with(&computer, true).await.expect("the look after the secret was made");
        let withheld = Some((0, Some(escrow::WITHHELD_UNKNOWN.to_string())));
        assert_eq!(c_pq.kept_note(), withheld, "the words of before carry no secret");
        let old = words.token.clone();
        let old_body = vstore.objects.lock().expect("objects").get(&old).cloned().expect("the escrow of the words of before");

        // The phone, confirmed (it holds the secret), with the same words
        // in its box, issues new ones.
        let (app_p, pool_p, _dir_p) = device_at(&vstore).await;
        let phone = app_p.handle().clone();
        let p_pq = Arc::new(escrow::testing::FakePq::default());
        p_pq.hold(1, PQS);
        veydan_shell::provide::<dyn PqAccount, _, _>(&phone, p_pq.clone() as Arc<dyn PqAccount>);
        let p_box = box_of(&phone);
        let rk = escrow::load_rk(c_box.as_ref()).await.expect("box").expect("the words");
        let generation = escrow::load_generation(c_box.as_ref()).await.expect("generation");
        escrow::save_rk(p_box.as_ref(), &rk, generation).await.expect("the words on the phone");
        let state = escrow::load_state(c_box.as_ref()).await.expect("box").expect("the state");
        escrow::save_state(p_box.as_ref(), &state).await.expect("the state on the phone");
        let new = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, phone.clone()).await.expect("issued");
        cloud_recovery_key_confirm(new.token.clone(), None, phone.clone()).await.expect("confirmed");
        assert_eq!(p_pq.kept_note(), Some((1, None)), "the new words carry the secret");
        assert_eq!(keys(), vec![new.token.clone()], "the escrow of the words of before is gone");

        // An ordinary pass of the computer (a lock event, the binding)
        // looks at nothing: nothing is learnt yet.
        assert!(!refresh_escrow(&computer).await.expect("a pass"));
        assert_eq!(c_pq.kept_note(), withheld);
        // The card of the phone wakes the look.
        assert!(!look_when_gone(&computer).await.expect("the look"), "nothing is written");
        assert!(cloud_recovery_status(computer.clone()).await.expect("status").replaced_elsewhere);
        assert_eq!(c_pq.kept_note(), None, "nothing is known here of the words in force");
        // At every pass and look while it stands, never the note of before.
        let told = c_pq.told.lock().expect("told").len();
        assert!(!refresh_escrow(&computer).await.expect("a pass"));
        assert!(!check_escrow(&computer).await.expect("the daily look"));
        assert!(!look_when_gone(&computer).await.expect("known already"));
        let after = c_pq.told.lock().expect("told")[told..].to_vec();
        assert!(!after.is_empty() && after.iter().all(Option::is_none), "{after:?}");
        assert_eq!(keys(), vec![new.token.clone()], "nothing is written back");

        // The way back: the escrow of the words of the computer stands
        // again (a build before wrote it back); its daily look takes the
        // mark back and the note comes again.
        vstore.objects.lock().expect("objects").insert(old.clone(), old_body);
        check_escrow(&computer).await.expect("the daily look");
        assert!(!cloud_recovery_status(computer.clone()).await.expect("status").replaced_elsewhere);
        assert_eq!(c_pq.kept_note(), withheld);
        pool_c.close().await;
        pool_p.close().await;
    }

    /// The trusted people as the messenger gives them to the module: who of
    /// them has a key record this messenger holds, and nothing more.
    #[derive(Default)]
    struct Records(std::sync::Mutex<std::collections::HashSet<String>>);

    impl Records {
        fn record(&self, who: &str) {
            self.0.lock().expect("records").insert(who.to_string());
        }
    }

    impl PeerNotes for Records {
        fn send<'a>(&'a self, _: veydan_shell::seams::Note, _: &'a str) -> veydan_shell::seams::SeamFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn send_own(&self, _: veydan_shell::seams::Note) -> veydan_shell::seams::SeamFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
        fn send_to_key<'a>(&'a self, _: veydan_shell::seams::Note, _: &'a str) -> veydan_shell::seams::SeamFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn listen_as(
            &self,
            _: veydan_shell::seams::TempKey,
        ) -> veydan_shell::seams::SeamFuture<'_, tokio::sync::mpsc::Receiver<veydan_shell::seams::Note>> {
            Box::pin(async { Ok(tokio::sync::mpsc::channel(1).1) })
        }
        fn seal_form<'a>(&'a self, peer: &'a str, _wait: bool) -> veydan_shell::seams::SeamFuture<'a, bool> {
            Box::pin(async move { Ok(self.0.lock().expect("records").contains(peer)) })
        }
    }

    /// Rows 276, 277 of §11 of internal/pq-plan.md (the live check of
    /// 2026-12-12), through the commands of the app: an account of 5.2 with
    /// words and three trusted people dealt under them classically, updated.
    /// The secret is made here and its record has not come back yet: the
    /// look writes the escrow without it and with no word of why. The
    /// messenger is told at once, before any words are issued, that new
    /// words would carry no secret either — the people would get their
    /// shares classically again — and the status says so: the screen leads
    /// to the key backup, never to words that carry nothing. What is told
    /// is what a reissue then does (the escrow of the words it prepares).
    /// Once every person has a key record new words would carry the
    /// secret, and the note goes; and so it does once they are turned off
    /// (step 1 of the four steps), after which new words carry it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_account_of_5_2_with_trusted_people_is_told_before_any_words_that_new_ones_would_carry_no_secret() {
        const PIN: &str = "4821";
        const PQS: [u8; 32] = [0x5a; 32];
        let vstore = Arc::new(escrow::testing::FakeVstore::default());
        let (app, pool, _dir) = device_at(&vstore).await;
        let handle = app.handle().clone();
        let pq = Arc::new(escrow::testing::FakePq::default());
        veydan_shell::provide::<dyn PqAccount, _, _>(&handle, pq.clone() as Arc<dyn PqAccount>);
        // 5.2: the words, and three trusted people dealt under them, whose
        // shares left NIP-44; the box of that build kept no mark of them.
        let words = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, handle.clone()).await.expect("shown");
        cloud_recovery_key_confirm(words.token.clone(), None, handle.clone()).await.expect("confirmed");
        let fake = crate::fake::Fake::start(2).await;
        fake.add_account();
        let api = Arc::new(fake.client());
        crate::api::CloudApi::recovery_config_put(api.as_ref(), 2, 3, 1, None, None, None, None).await.expect("the set on vcloud");
        veydan_shell::provide::<dyn crate::api::CloudApi, _, _>(&handle, api as Arc<dyn crate::api::CloudApi>);
        let records = Arc::new(Records::default());
        veydan_shell::provide::<dyn PeerNotes, _, _>(&handle, records.clone() as Arc<dyn PeerNotes>);
        let [ann, ben, cid] = ["11", "22", "33"].map(|b| b.repeat(32));
        let people: Vec<serde_json::Value> = [&ann, &ben, &cid]
            .iter()
            .enumerate()
            .map(|(i, key)| {
                serde_json::json!({ "pubkey": key, "name": format!("p{i}"), "index": i + 1, "sent_at": 1, "acked_at": 1,
                    "pinged_at": null, "ponged_at": null, "resent_at": null, "hybrid": false })
            })
            .collect();
        let set = serde_json::json!({ "k": 2, "n": 3, "generation": 1, "people": people, "updated_at": 1 });
        let boxed = box_of(&handle);
        boxed.put(crate::social::KEY_TRUSTEES, set.to_string().as_bytes()).await.expect("the set of 5.2");
        boxed.delete(escrow::KEY_SHARES).await.expect("as a build before left it");

        // The update: the secret is made here, its record not back yet.
        pq.hold(1, PQS);
        *pq.unsettled.lock().expect("unsettled") = true;
        records.record(&ann);
        records.record(&ben);
        refresh_escrow_with(&handle, true).await.expect("the look after the secret was made");
        let shares = Some((0, Some(escrow::WITHHELD_SHARES.to_string())));
        assert_eq!(pq.kept_note(), shares, "new words would go to Cid classically: no secret in them either");
        let status = cloud_recovery_status(handle.clone()).await.expect("status");
        assert_eq!(status.new_words_withheld.as_deref(), Some(escrow::WITHHELD_SHARES));
        // What a reissue would do, it does.
        *pq.unsettled.lock().expect("unsettled") = false;
        let issued = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, handle.clone()).await.expect("issued");
        let pending = reissue::load_pending(boxed.as_ref()).await.expect("box").expect("prepared");
        assert_eq!((pending.pq_generation, pending.pq_withheld.as_deref()), (0, Some(escrow::WITHHELD_SHARES)));
        cloud_recovery_key_cancel(Some(issued.token), handle.clone()).await.expect("given up");

        // Cid updated: new words would leave hybrid to all three and carry
        // the secret; the note goes, and a reissue would carry it.
        records.record(&cid);
        refresh_escrow_with(&handle, true).await.expect("a look");
        assert_eq!(pq.kept_note(), Some((0, None)), "new words are offered: they would carry it");
        let status = cloud_recovery_status(handle.clone()).await.expect("status");
        assert_eq!(status.new_words_withheld, None);
        assert_eq!(status.escrow_pq_withheld.as_deref(), Some(escrow::WITHHELD_SHARES), "the words in force do not");
        let issued = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, handle.clone()).await.expect("issued");
        let pending = reissue::load_pending(boxed.as_ref()).await.expect("box").expect("prepared");
        assert_eq!((pending.pq_generation, pending.pq_withheld.as_deref()), (1, None));
        cloud_recovery_key_cancel(Some(issued.token), handle.clone()).await.expect("given up");

        // Cid's record is not held after all (another device of his, a
        // record gone): `shares` again. Step 1 of the four steps turns the
        // people off (the command of the screen): the note goes at the
        // next look, and the words issued then carry the secret.
        *records.0.lock().expect("records") = Default::default();
        refresh_escrow_with(&handle, true).await.expect("a look");
        assert_eq!(pq.kept_note(), shares);
        crate::social::cloud_trustees_disable(handle.clone()).await.expect("turned off");
        refresh_escrow_with(&handle, true).await.expect("a look");
        // Step 2: the word of the words in force (whether their shares
        // are out cannot be told, as the box of 5.2 left it), which asks
        // for new words, never `shares`.
        assert_eq!(pq.kept_note(), Some((0, Some(escrow::WITHHELD_UNKNOWN.to_string()))), "new words are offered");
        assert_eq!(cloud_recovery_status(handle.clone()).await.expect("status").new_words_withheld, None);
        let issued = cloud_recovery_key_reissue(Some(PIN.into()), None, None, None, handle.clone()).await.expect("issued");
        cloud_recovery_key_confirm(issued.token, None, handle.clone()).await.expect("confirmed");
        assert_eq!(pq.kept_note(), Some((1, None)), "the words of step 2 carry the secret");
        pool.close().await;
    }

    /// Round 5 of the review, B1, through the commands: the words a
    /// device issued anew are confirmed, their escrow took the place of
    /// the other device's, and the lock cannot follow yet (the wrap kept
    /// is of no use). The status says that the words are final — the
    /// screen offers no cancel —, the command that gives words up is
    /// refused and deletes nothing, and the confirmation ends with the
    /// secret of the lock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_that_replaced_the_others_are_final_in_the_status_and_not_cancelled() {
        const PIN: &str = "4821";
        let vstore = Arc::new(escrow::testing::FakeVstore::default());
        let keys = || {
            let mut keys: Vec<String> = vstore.objects.lock().expect("objects").keys().cloned().collect();
            keys.sort();
            keys
        };
        let (app_a, pool_a, _dir_a) = device_at(&vstore).await;
        let a = app_a.handle().clone();
        let first = cloud_recovery_key_show_once(Some(PIN.into()), None, None, None, a.clone()).await.expect("shown");
        cloud_recovery_key_confirm(first.token.clone(), None, a.clone()).await.expect("confirmed");

        let (app_n, pool_n, _dir_n) = device_at(&vstore).await;
        let n = app_n.handle().clone();
        let anew = cloud_recovery_key_show_once(Some(PIN.into()), Some(true), None, None, n.clone()).await.expect("anew");
        let status = cloud_recovery_status(n.clone()).await.expect("status");
        assert!(status.words_prepared && !status.words_confirmed && !status.words_final);
        let boxed = box_of(&n);
        let mut pending = reissue::load_pending(boxed.as_ref()).await.expect("pending").expect("waits");
        pending.wrap.as_mut().expect("a wrap").wrapped = "not a wrap".into();
        boxed.put(reissue::KEY_PENDING, &serde_json::to_vec(&pending).expect("json")).await.expect("put");

        let needed = cloud_recovery_key_confirm(anew.token.clone(), None, n.clone()).await.err().map(|e| e.code);
        assert_eq!(needed.as_deref(), Some(escrow::words::REISSUE_SECRET_NEEDED));
        assert_eq!(keys(), vec![anew.token.clone()], "the words of the first device are replaced");
        let status = cloud_recovery_status(n.clone()).await.expect("status");
        assert!(status.words_confirmed && status.words_final, "no cancel from here");
        assert_eq!(status.words_confirmed_stuck.as_deref(), Some(escrow::words::REISSUE_SECRET_NEEDED));
        for token in [Some(anew.token.clone()), None] {
            let refused = cloud_recovery_key_cancel(token, n.clone()).await.err().map(|e| e.code);
            assert_eq!(refused.as_deref(), Some(escrow::words::REISSUE_PENDING));
        }
        assert_eq!(keys(), vec![anew.token.clone()], "the account keeps its only words");
        assert!(cloud_recovery_status(n.clone()).await.expect("status").words_final);

        cloud_recovery_key_confirm(anew.token.clone(), Some(PIN.into()), n.clone()).await.expect("with the secret");
        let status = cloud_recovery_status(n.clone()).await.expect("status");
        assert!(status.issued && !status.words_confirmed && !status.words_final);
        assert_eq!(keys(), vec![anew.token.clone()]);
        pool_a.close().await;
        pool_n.close().await;
    }

    #[tokio::test]
    async fn without_the_seams_of_the_messenger_the_commands_say_so() {
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        let e = cloud_recovery_key_show_once(Some("4821".into()), None, None, None, handle.clone())
            .await
            .err()
            .map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::LOCKED), "no lock in the mock app");
        let e = cloud_recovery_key_reissue(None, None, None, None, handle.clone())
            .await
            .err()
            .map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::LOCKED));
        let e = cloud_recovery_status(handle.clone()).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::LOCKED), "the box needs the lock");
        let e = refresh_escrow(&handle).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::LOCKED));
        assert!(routine(&CloudError::new(code::LOCKED, "")));
        assert!(!routine(&CloudError::new(code::STORAGE, "")));
        let serialized = serde_json::to_value(RecoveryKeyIssued {
            words: "a b".into(),
            generation: 1,
            trustees_stale: None,
            token: "ab".into(),
        })
        .expect("json");
        assert_eq!(serialized["generation"], 1);
    }

    /// Row 278 of §11 of internal/pq-plan.md: a vault step 3 did not open
    /// is said in the log with its code and its reason — on Veydan Cloud
    /// as the way said it, of a storage of the user's own never with its
    /// credentials, neither those the escrow names nor a user name and a
    /// password written into its address.
    #[test]
    fn the_log_says_why_the_vault_was_not_opened_and_no_credential() {
        let refused = CloudError::new(
            escrow::words::VAULT_UNREACHABLE,
            "auth: get: 401 Unauthorized auth_replay: the event was used already (request 9c)",
        );
        assert_eq!(
            not_opened(&refused, &Storage::Cloud),
            "cloud: the sync vault was not opened for a restore or a link (storage cloud): vault_unreachable: \
             auth: get: 401 Unauthorized auth_replay: the event was used already (request 9c)"
        );
        let offline = CloudError::new(
            code::NO_HOST,
            "storage: get: no host of Veydan Cloud answered (https://eu-1.example/vault: error sending request)",
        );
        assert!(not_opened(&offline, &Storage::Cloud).ends_with("(https://eu-1.example/vault: error sending request)"));

        let s3 = Storage::S3 {
            endpoint: "https://s3.example".into(),
            region: "eu".into(),
            bucket: "b".into(),
            prefix: String::new(),
            access_key: "AKIAEXAMPLEKEY".into(),
            secret_key: "s3-secret".into(),
            path_style: true,
        };
        let refused = CloudError::new(
            escrow::words::VAULT_UNREACHABLE,
            "auth: s3 get: 403 <Error><Code>SignatureDoesNotMatch</Code><AWSAccessKeyId>AKIAEXAMPLEKEY</AWSAccessKeyId> \
             s3-secret</Error>",
        );
        let line = not_opened(&refused, &s3);
        assert!(!line.contains("AKIAEXAMPLEKEY") && !line.contains("s3-secret"), "{line}");
        assert!(line.contains("(storage s3): vault_unreachable: auth: s3 get: 403 <Error><Code>SignatureDoesNotMatch"), "{line}");

        let webdav = Storage::WebDav {
            url: "https://anna:opensesame@dav.example/veydan".into(),
            username: "anna".into(),
            password: "opensesame".into(),
        };
        let refused = CloudError::new(
            escrow::words::VAULT_UNREACHABLE,
            "storage: error sending request for url (https://anna:opensesame@dav.example/veydan/manifest.json): timed out",
        );
        let line = not_opened(&refused, &webdav);
        assert!(line.ends_with("error sending request for url (https://dav.example/veydan/manifest.json): timed out"), "{line}");
        // Written into an address alone, the field of the form empty.
        let in_the_address = Storage::WebDav { url: String::new(), username: String::new(), password: String::new() };
        let line = not_opened(&refused, &in_the_address);
        assert!(!line.contains("opensesame") && !line.contains("anna"), "{line}");
        assert_eq!(loggable("ftp://x@y/z and https://h/p?q=1 and plain", &Storage::Cloud), "ftp://y/z and https://h/p?q=1 and plain");
    }
}
