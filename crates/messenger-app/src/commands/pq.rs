// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The post-quantum protection of the account, for its page (task 2д-2 of
//! internal/pq-plan.md; internal/messenger-wire.md §2a, «Секрет: включить,
//! принять, сбросить»): its state and what this device knows of the copies
//! of the secret, turning it on, making the secret anew, and the account
//! from a key backup of either kind, and the secret alone from a key
//! backup on a device that has the account. The device link and the escrow
//! of the twelve words are the module `cloud`'s (`cloud_link_*`,
//! `cloud_recovery_*`).
//!
//! A refusal reaches the page as a word and nothing else
//! (`messenger_runtime::pqaccount::code`): `pq_needs_confirm`,
//! `pq_relays_unreachable`, `pq_off`, `pq_reset_unconfirmed`,
//! `pq_unreadable`, `pq_backup_other_account`, `pq_backup_no_secret`,
//! `pq_backup_stale`, and of the check of the safety code of a pair (internal/pq-plan.md
//! §7а: `messenger_pq_peer`, `_verify`, `_unverify`) `pq_code_mismatch`,
//! `pq_no_code`, `pq_device_not_ready`; a
//! reset the store of secrets refused while a replaced key of the vault
//! waits for the earlier PIN, `pq_reset_store_pin` ([`reset_refusal`]);
//! a key backup under a wrong password or a string that is no backup,
//! `backup_wrong_password`, `backup_not_backup` (`map_err`,
//! `messenger_identity::error_code`).

use messenger_core::MessengerError;
use messenger_runtime::pqaccount::{self, PqAdopted, PqEnabled, PqMark, PqStatus};
use messenger_runtime::{PqKeyChange, PqPeer, PqPeerKey, PqState, PqWay};
use messenger_runtime::Identity;
use serde::Serialize;
use veydan_core::{AppError, CmdResult, Core};

use super::{map_err, MessengerState};

/// A refusal of the flows as its word alone; anything else as every
/// command of the messenger tells it.
pub(super) fn refusal(e: MessengerError) -> AppError {
    match pqaccount::code_of(&e) {
        Some(word) => AppError::Other(word.to_string()),
        None => map_err(e),
    }
}

/// A refusal of the reset of the secret as [`refusal`] tells it, and one
/// more: the store of secrets could not read what this device holds
/// because a replaced key of the vault waits for the PIN this device had
/// (`Storage` with the text of the box, `lock_box`) — the word
/// `pq_reset_store_pin` (`seams::pq_code::reset_store`), not `db`: nothing
/// was written, and that PIN named, the reset goes through. Any other
/// failure of the store stays `db`.
pub(super) fn reset_refusal(e: MessengerError) -> AppError {
    if let MessengerError::Storage(m) = &e {
        if let Some(word) = veydan_shell::seams::pq_code::reset_store(m) {
            return AppError::Other(word.to_string());
        }
    }
    refusal(e)
}

/// [`PqStatus`] with the number of wraps that wait for the secret.
#[derive(Serialize)]
pub struct PqStatusView {
    #[serde(flatten)]
    pub status: PqStatus,
    /// `MessengerRuntime::pq_pending`: hybrid wraps to me this device
    /// could not open yet.
    pub pending: u64,
    /// What the other devices of the account say, in their cards in the
    /// sync vault, of the copies of the secret they made: the greatest
    /// generation the key backups they issued carried, and the one the
    /// escrow of the twelve words they wrote carries
    /// (`veydan_sync_host::devices::account_copies`; 0 is «without the
    /// secret», null «none told»). A device the account was brought to
    /// knows of the copies made before it came by these alone (F2 of the
    /// QA of 2026-12-10).
    pub backup_elsewhere: Option<u32>,
    pub escrow_elsewhere: Option<u32>,
}

/// The state of this device (`off`, `ready`, `unpublished`,
/// `needs_confirm` with `record_gen`), whether it holds the secret and of
/// which generation (`unreadable`: what it stores does not read), how the
/// secret came here (`origin`: `created` — made on this device, which then
/// owes the account a copy of it; `link`, `words`, `backup` — brought by a
/// confirmation, so a copy exists elsewhere; `unknown` — held from before
/// the mark was kept; null without a secret), what the turning on by
/// itself waits for while the device is `off` (`enabling`: null, `waiting`,
/// `relays_unreachable`, or `relay_silent` with the relays in
/// `enabling_relays`; told by `pq.state` when it changes), the
/// generation of the record of the account, what the last key backup
/// kept from here (made and said to be kept, `messenger_pq_backup_kept`, or
/// the one the secret was taken from) and the last escrow of the twelve
/// words written here carried (`backup_generation`, `escrow_generation`: 0
/// is «without the secret», null «none known»), whether each lacks the
/// secret the account has now (`backup_predates`, `escrow_predates`; also
/// on a device to be confirmed that keeps a secret of its own), whether
/// the copies noted here were forgotten when another secret took the place
/// of this device's under its generation (`copies_forgotten`), why the escrow is
/// written without it on purpose (`escrow_withheld`: `shares`,
/// `shares_unknown`), what the other devices of the account say of the
/// copies they made (`backup_elsewhere`, `escrow_elsewhere`), and how many
/// wraps wait. `pq.copies`
/// (`{backup_generation, escrow_generation, copies_forgotten}`) says that
/// one of the two copies changed: read again. The screen reads it before
/// a logout and before a reset of the lock: both take the secret off this
/// device with the key, and what opens the protected messages again
/// afterwards is another confirmed device, the twelve words or the key
/// backup, each only if it carries the secret of now.
#[tauri::command]
pub async fn messenger_pq_status(
    messenger: tauri::State<'_, MessengerState>,
    core: tauri::State<'_, Core>,
) -> CmdResult<PqStatusView> {
    let rt = messenger.runtime()?;
    let status = rt.pq_status().await.map_err(map_err)?;
    let pending = rt.pq_pending().await.map_err(map_err)?;
    let elsewhere = veydan_sync_host::devices::account_copies(&core.db).await;
    Ok(PqStatusView {
        status,
        pending,
        backup_elsewhere: elsewhere.backup,
        escrow_elsewhere: elsewhere.escrow,
    })
}

/// The mark «protected» of the chat with `peer` (64 hex): `{protected,
/// shown}`. `protected` is the way of the messages
/// (`MessengerRuntime::pq_chat_protected`); `shown` is what the page
/// draws: the mark speaks of the messages alone, whatever the sync vault
/// is (the owner's word, 2026-12-06). A vault under the passphrase of
/// before is warned of in the sync settings (`warning` of
/// `cloud_vault_status`, internal/cloud-recovery.md 14.6).
#[tauri::command]
pub async fn messenger_pq_chat_mark(peer: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<PqMark> {
    let peer = super::parse_pubkey(&peer)?;
    messenger.runtime()?.pq_chat_mark(&peer).await.map_err(map_err)
}

/// The mark of a group, the same two fields: the way is the group's
/// (`GroupPqView::protected`, the same answer on the device of every
/// member).
#[tauri::command]
pub async fn messenger_pq_group_mark(group_id: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<PqMark> {
    messenger.runtime()?.pq_group_mark(&group_id).await.map_err(map_err)
}

/// One replacement of the key of an account, as `pq.key_changed` tells
/// it: `from_gen` to `to_gen` (the same generation when the key that
/// stands under it took the place of the one kept, not quietly), `at` in
/// seconds.
#[derive(Serialize)]
pub struct PqKeyChangeView {
    pub from_gen: u32,
    pub to_gen: u32,
    pub at: i64,
}

impl From<PqKeyChange> for PqKeyChangeView {
    fn from(c: PqKeyChange) -> Self {
        Self { from_gen: c.from_generation, to_gen: c.to_generation, at: c.changed_at }
    }
}

/// The changes of the key of `peer` (64 hex) this device saw, oldest
/// first (`MessengerRuntime::pq_key_changes`): the lines «ключ защиты
/// сменился» of the chat, read when it opens; a change after that comes
/// as `pq.key_changed`. Empty when the key never changed.
#[tauri::command]
pub async fn messenger_pq_key_changes(peer: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<PqKeyChangeView>> {
    let peer = super::parse_pubkey(&peer)?;
    let changes = messenger.runtime()?.pq_key_changes(&peer).await.map_err(map_err)?;
    Ok(changes.into_iter().map(PqKeyChangeView::from).collect())
}

/// The protection of the conversation with a person, for the block
/// «Шифрование» of their panel and card (internal/pq-plan.md §7а;
/// internal/messenger-wire.md §3, «Код безопасности»).
#[derive(Serialize)]
pub struct PqPeerView {
    /// `hybrid`, `classical_no_key`, `unknown` (no key here and no word of
    /// the relays yet), `classical_last`, `classical_device`,
    /// `unconfirmed` (their key here, this device to be confirmed).
    pub way: PqWay,
    /// `{generation, mark, first_seen_at, confirmed_at}`, `mark` the hex
    /// SHA-256 of their ML-KEM key; null without a key of the person.
    pub key: Option<PqPeerKey>,
    /// As `messenger_pq_key_changes` gives them, oldest first.
    pub changes: Vec<PqKeyChangeView>,
    /// Twelve groups of five digits; null without both keys, and on a
    /// device whose protection is not ready.
    pub code: Option<Vec<String>>,
    /// The mark of that code (hex SHA-256 of its `d`): sent back as
    /// `shown` with «the codes match», so the word is on the code read.
    pub code_mark: Option<String>,
    /// The QR of the code, an SVG; null when there is no code.
    pub qr: Option<String>,
    /// When the codes were said to match, while the code is the one
    /// checked; null otherwise.
    pub verified_at: Option<i64>,
    /// A check stands whose code is no longer the code of the keys kept
    /// here; on a device that is not ready too, where no code is shown.
    pub verified_lost: bool,
    /// With `verified_lost`: when that check was made (the changes of
    /// their key after it are what the warning of the chat tells).
    pub lost_check_at: Option<i64>,
}

impl From<PqPeer> for PqPeerView {
    fn from(p: PqPeer) -> Self {
        Self {
            way: p.way,
            key: p.key,
            changes: p.changes.into_iter().map(PqKeyChangeView::from).collect(),
            code: p.code,
            code_mark: p.code_mark,
            qr: p.qr,
            verified_at: p.verified_at,
            verified_lost: p.verified_lost,
            lost_check_at: p.lost_check_at,
        }
    }
}

/// The protection of the conversation with `peer` (64 hex): the way of the
/// messages, their key as taken here and its changes, the safety code of
/// the pair and my check of it (`MessengerRuntime::pq_peer`). A change of
/// the check comes as `pq.verified {peer}`; of their key as
/// `pq.key_changed`; their first key, or the first word that they have
/// none, as `pq.peer_key {peer, key}`.
#[tauri::command]
pub async fn messenger_pq_peer(peer: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<PqPeerView> {
    let peer = super::parse_pubkey(&peer)?;
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move { messenger.runtime()?.pq_peer(&peer).await.map(PqPeerView::from).map_err(map_err) }).await
}

/// The codes of the pair match: by the scanned QR of the person's screen
/// (`qr`, the text it carries), or, without it, on the word of the person
/// who compared the digits shown — `shown`, the `code_mark` of the view
/// they read. Kept, sent to my other devices with the snapshot of my
/// relations, told as `pq.verified {peer}`. Refused as a word, nothing
/// written: `pq_device_not_ready` (this device is not ready),
/// `pq_no_code` (a key of the pair is missing), `pq_code_mismatch` (the
/// QR is not the code of now or no safety code at all; the word is on a
/// mark that is not the code of now, or on none).
#[tauri::command]
pub async fn messenger_pq_verify(
    peer: String,
    qr: Option<String>,
    shown: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    let peer = super::parse_pubkey(&peer)?;
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move { messenger.runtime()?.pq_verify(&peer, qr.as_deref(), shown.as_deref()).await.map_err(refusal) }).await
}

/// The check of the code with `peer` taken back, on every device of mine;
/// `pq.verified {peer}`.
#[tauri::command]
pub async fn messenger_pq_unverify(peer: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    let peer = super::parse_pubkey(&peer)?;
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move { messenger.runtime()?.pq_unverify(&peer).await.map_err(refusal) }).await
}

/// Turns the protection on for the account, on the word of the person:
/// the app does it by itself in the loop of a session (decision D27 of
/// internal/pq-plan.md; `config_at`), and this is the same thing done now,
/// for a screen that does not want to wait for the next turn of that loop.
/// `{state, created}`. `pq_needs_confirm`: the account has a key record
/// already, this device is to be confirmed (nothing was created);
/// `pq_relays_unreachable`: the relays could not be asked, try again;
/// `pq_unreadable`: what this device stores as the secret does not read
/// (confirm the device, or make the secret anew). There is no turning off.
#[tauri::command]
pub async fn messenger_pq_enable(app: tauri::AppHandle, messenger: tauri::State<'_, MessengerState>) -> CmdResult<PqEnabled> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let rt = messenger.runtime()?;
        let enabled = rt.pq_enable().await.map_err(refusal)?;
        super::push::lock_changed();
        crate::pq_account::poke(&app);
        Ok(enabled)
    })
    .await
}

/// Makes the secret of the account anew, one generation up: `{state,
/// created}`. `confirm` is the word `reset`, passed only after the person
/// confirmed in so many words (`pq_reset_unconfirmed` otherwise);
/// `pq_relays_unreachable`, `pq_off` as the runtime says;
/// `pq_reset_store_pin` when the store of secrets waits for the PIN this
/// device had and nothing was written ([`reset_refusal`]). What was sealed
/// to the old key and not yet opened here stays closed; the other devices
/// are to be confirmed again; the twelve words and the key backups made
/// before carry the old secret. `reason`: `lost` when no other hands hold
/// the old secret (every device that had it is gone); `leak`, any other
/// word and none when they may — the sync vault of Veydan Cloud then says
/// `pq_reset` until it is made anew (internal/cloud-recovery.md 14.2).
#[tauri::command]
pub async fn messenger_pq_reset(
    confirm: String,
    reason: Option<String>,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<PqEnabled> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let rt = messenger.runtime()?;
        let reason = pqaccount::PqResetReason::of(reason.as_deref());
        let reset = rt
            .pq_reset_account_for(&confirm, reason)
            .await
            .map_err(reset_refusal)?;
        super::push::lock_changed();
        crate::pq_account::poke(&app);
        Ok(reset)
    })
    .await
}

/// The person says the key backup made here is kept (the tick «I have
/// saved it» under the line of `messenger_identity_export`, and of the
/// backup of a new account of `messenger_identity_create`): `generation`
/// and `mark` as that answer named them. Only now does it count as a copy
/// (`backup_generation` of `messenger_pq_status`, the card of this device,
/// the wrap of the sync vault), and `pq.copies` tells the page.
/// `pq_backup_stale`: the backup no longer carries what this device holds
/// (the secret was made anew or replaced since, or the device is to be
/// confirmed now) — nothing was noted, a new backup is made.
#[tauri::command]
pub async fn messenger_pq_backup_kept(
    generation: u32,
    mark: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move { messenger.runtime()?.pq_backup_kept(generation, mark.as_deref()).await.map_err(refusal) }).await
}

/// An account that came from a key backup.
#[derive(Serialize)]
pub struct ImportedBackupView {
    pub identity: Identity,
    /// `null`: the backup carried no secret (an `ncryptsec`);
    /// `"installed"`; or why the secret it carried was not taken
    /// (`pq_generation_stale`, `pq_generation_conflict`: the account is
    /// in place and the device is to be confirmed;
    /// `pq_backup_secret_failed`: this device failed to take it, and the
    /// same string is given to `messenger_pq_take_backup`).
    pub pq: Option<String>,
    /// The state of the device after it (`ready`, `unpublished`, `off`,
    /// or `needs_confirm` with `record_gen`): the record of the account
    /// was asked of the relays when they could be reached, so an import
    /// that leaves the device to be confirmed says so here.
    #[serde(flatten)]
    pub state: PqState,
}

pub(super) fn pq_word(adopted: Option<PqAdopted>) -> Option<String> {
    adopted.map(|a| match a {
        PqAdopted::Installed { .. } => "installed".to_string(),
        PqAdopted::Refused(word) => veydan_shell::seams::pq_code::for_page(word).to_string(),
    })
}

/// The account from its key backup, `vbackup1…` or `ncryptsec1…`, with
/// what became of the secret a `vbackup` carries. An error means that no
/// account was imported (a wrong password, `backup_wrong_password`; a
/// string that is no backup, `backup_not_backup`; an identity already
/// here). Once the key is in, the command answers: what
/// went wrong after it is in `pq` and `state`, and the session is started
/// whatever it was — a second try of the same import would only find «an
/// identity already exists».
#[tauri::command]
pub async fn messenger_identity_import_backup(
    secret: String,
    password: String,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<ImportedBackupView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let rt = messenger.runtime()?;
        let imported = rt.identity_import_backup(&secret, &password).await.map_err(map_err)?;
        // The account is in: a session that does not start now starts at
        // the next look at the status (`refresh_signer` is asked again
        // there), and the answer of the import is not lost for it.
        if let Err(e) = rt.refresh_signer().await {
            eprintln!("messenger: refresh_signer after an import: {e}");
        }
        crate::pq_account::poke(&app);
        Ok(ImportedBackupView { identity: imported.identity, pq: pq_word(imported.pq), state: imported.state })
    })
    .await
}

/// What became of the secret of a key backup on a device that has the
/// account.
#[derive(Serialize)]
pub struct TakenBackupView {
    /// `"installed"`, or why the record of the account refused the secret
    /// (`pq_generation_stale`, `pq_generation_conflict`).
    pub pq: String,
    /// The state of the device after it (`ready`, `unpublished`, or
    /// `needs_confirm` with `record_gen`).
    #[serde(flatten)]
    pub state: PqState,
}

/// The secret of the account from its key backup (`vbackup1…`) and the
/// password of the backup, on a device that has the account: no logout,
/// and nothing of the identity changes. `pq_backup_other_account`: the
/// backup is of another account; `pq_backup_no_secret`: the string
/// carries none (an `ncryptsec1…`); a wrong password and a string that is
/// no backup as an import tells them (`backup_wrong_password`,
/// `backup_not_backup`). Else `{pq, state}`: `installed`, or the word the record of the
/// account refused the secret with, and the state the device is left in.
#[tauri::command]
pub async fn messenger_pq_take_backup(
    secret: String,
    password: String,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<TakenBackupView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let rt = messenger.runtime()?;
        let taken = rt.pq_take_backup(&secret, &password).await.map_err(refusal)?;
        if matches!(taken.pq, PqAdopted::Installed { .. }) {
            super::push::lock_changed();
        }
        crate::pq_account::poke(&app);
        let pq = pq_word(Some(taken.pq)).unwrap_or_default();
        Ok(TakenBackupView { pq, state: taken.state })
    })
    .await
}
