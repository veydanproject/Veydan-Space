// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The sync vault of Veydan Cloud under the passphrase v2
//! (internal/cloud-recovery.md section 14; task 5а of internal/pq-plan.md).
//!
//! The passphrase of before is derived from the nsec alone, so whoever
//! computes the nsec later opens the vault. The passphrase v2 also needs
//! the post-quantum secret of the account: the messenger gives the label
//! `vault/1` of the secret ([`PqAccount::vault_keys`]) and the 32 bytes the
//! passphrase of before is made of ([`Signer::derive_secret`]); neither the
//! nsec nor the secret comes here. The manifest is the frozen one: which
//! passphrase it is under is told by trying.
//!
//! **An account without the protection** (this device holds no secret and
//! knows no record of the account) goes the way of before, to the byte:
//!
//! - a join ([`unlock`]) takes its candidates from what the device holds
//!   and asks no relay: such a device tries the passphrase of before
//!   alone, one key derivation, as `Engine::open` did. The relays are
//!   asked only after every candidate failed, and only to choose the word
//!   of the refusal; their silence leaves the engine's «wrong passphrase»;
//! - a create ([`new_vault`]) asks the relays once, and their silence or
//!   their «no record» gives the manifest of before; only a record of the
//!   account known without its secret refuses;
//! - [`settle`] asks nothing of the storage or of the relays, spends no
//!   key derivation and writes nothing.
//!
//! **A holder** of the secret makes a vault under the passphrase v2 of its
//! generation (`born`), and keeps the manifest of a vault it is bound to
//! under that passphrase ([`settle`]: the rule of 14.2). It wraps again
//! only after the relays answered now that it is the holder, and only with
//! a key proven to be the vault's.
//!
//! **What a vault says of itself** — its kind, the vaults it was carried
//! over from, the ways round its passphrase (`origin.bin`) — is sealed by
//! the secret of the account ([`rk::vault_origin_seal`]): the key of the
//! vault alone does not make a vault `born` or a successor. Only a holder
//! seals; a device without the secret adds what it knows beside the seal
//! (`noted`), and a device that cannot check a seal says so
//! ([`exposed::ORIGIN_UNVERIFIED`]) and never calls the vault closed.
//!
//! **A vault made anew** lives in a catalogue the manifest of the root
//! points to (14.3). A join follows the pointer and never tries the
//! passphrase of before there; a bound device moves to the successor only
//! when this module vouches for it ([`successor`]).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Sqlite};
use tauri::{AppHandle, Manager, Runtime};
use veydan_core::{settings, AppError, CmdResult, Core};
use veydan_recovery::rk;
use veydan_shell::seams::{
    code, CloudError, PqAccount, PqCarried, PqHeld, Signer, VaultKey, VaultKeys, VaultNote,
    SYNC_VAULT_PASSPHRASE,
};
use veydan_shell::sync_config::{self as config, Ask, Successor, VaultMaker};
use veydan_sync::origin::{self, Origin, Seal};
use veydan_sync::rooted::catalogue_of;
use veydan_sync::{Engine, Manifest, Probe, Storage, SyncError, Vmk};
use zeroize::Zeroizing;

use crate::escrow::words::{VAULT_ABSENT, VAULT_UNREACHABLE};

/// The words of a vault that does not open (internal/cloud-recovery.md
/// 14.2, 14.4).
pub mod words {
    /// The account has a post-quantum secret and this device does not
    /// hold it: the vault opens once the device is confirmed.
    pub const NEEDS_CONFIRM: &str = "vault_needs_confirm";
    /// This device holds the secret of the account, and the manifest is
    /// wrapped under another one (a reset made by a device without the
    /// key of the vault): a device that has the key wraps it again.
    pub const OTHER_SECRET: &str = "vault_other_secret";
    /// The vault is of a form this build does not read: it lives in a
    /// catalogue behind a pointer, or its origin is of a later version.
    pub const NEWER: &str = "vault_newer";
    /// The account has a key record, and the vault in the storage opens
    /// only with the passphrase of the nsec alone: it may be one put there
    /// by whoever computed the nsec. Joined only on the person's word
    /// (`Ask::accept_v1`).
    pub const DOWNGRADED: &str = "vault_downgraded";
    /// The relays did not answer now which secret the account has, and the
    /// step needs that answer (third review, C1 and C3): a move to a vault
    /// made anew, the first acceptance of an origin, a join of a vault that
    /// opens with the passphrase of before. The next look asks again.
    pub const RELAYS_UNREACHABLE: &str = "vault_relays_unreachable";
    /// The root points to a vault that was started anew in place of the
    /// vault of this device (14.13): a holder of the secret found that no
    /// key opened it and said that no device and no twelve words did. The
    /// device stays where it is and writes one object into its vault, the
    /// mark that it is there (`anew::mark_old`); what it holds goes into
    /// the new vault once it leaves its own and joins that one, or the
    /// start is taken back on the device that made it.
    pub const STARTED_ANEW: &str = "vault_started_anew";
}

/// The words of [`VaultStatus::warning`]: the sync vault of a protected
/// account is not closed, and the sync settings say so and offer to make it
/// anew (the owner's word, 2026-12-06: the marks of the chats speak of the
/// messages alone).
pub mod warning {
    /// The manifest opens with the passphrase of the nsec alone.
    pub const VAULT_V1: &str = "vault_v1";
    /// Wrapped again, never made anew: its key once lay under that
    /// passphrase.
    pub const VAULT_REWRAPPED: &str = "vault_rewrapped";
    /// Another way leads to its key: the words of `exposed` say which.
    pub const VAULT_EXPOSED: &str = "vault_exposed";
}

/// The words of [`VaultStatus::remedy`]: what lifts the warning.
pub mod remedy {
    /// Make the vault anew (`cloud_vault_move_start`): lifts `vault_v1`,
    /// `vault_rewrapped`, and of `exposed` the words `passphrase_v1`,
    /// `rewrapped_only`, `pq_reset`, `origin_unverified` of a vault never
    /// made anew, `escrow_shares` once no share of the words in force is
    /// out. Given only where the start would not be refused for what the
    /// status knows: on Veydan Cloud, to a device that holds the secret,
    /// for a vault whose line this device can tell (eleventh review, 4).
    pub const RECREATE: &str = "recreate";
    /// Issue the twelve words anew without trusted people first: shares of
    /// the words in force that may rebuild them are, or may be, out
    /// (`escrow_shares`; a set all hybrid is none, №12 of the review of
    /// 2026-12-12), and a vault made anew before that is exposed again
    /// from its first minute (14.5). Once the words in force have no such
    /// share out, the remedy is [`RECREATE`] (eleventh review, 2). With
    /// trusted people set up on this device the words issued anew go to
    /// them again: the status leads through the four steps then
    /// ([`VaultStatus::trusted_step`]).
    pub const REISSUE_WORDS: &str = "reissue_words";
    /// [`REISSUE_WORDS`] told to a device that keeps no twelve words, or
    /// none it knows the shares of: it cannot tell whether shares are out,
    /// and new words issued here would void those the keeper may have just
    /// written down (twelfth review, 3). The person is told to issue them
    /// on the device that keeps the words; nothing is done here. The card
    /// said nothing at all before (row 230 of §11 of internal/pq-plan.md).
    /// Where that device is gone, words issued here make the vault anew
    /// here too, when nothing else stops the start
    /// ([`VaultStatus::reissue_here`], №13 of the review of 2026-12-12).
    pub const REISSUE_WORDS_ELSEWHERE: &str = "reissue_words_elsewhere";
    /// Confirm this device first: it holds no secret of the account and
    /// can make nothing anew (eleventh review, 3).
    pub const CONFIRM_DEVICE: &str = "confirm_device";
}

/// Why a vault is not closed against whoever computes the nsec later.
pub mod exposed {
    /// The manifest opens with the passphrase of the nsec alone.
    pub const PASSPHRASE_V1: &str = "passphrase_v1";
    /// It no longer does, but the key of the vault once lay under it.
    pub const REWRAPPED_ONLY: &str = "rewrapped_only";
    /// The key lies in an escrow under a Recovery Key whose shares are,
    /// or may be, with other people (14.5).
    pub const ESCROW_SHARES: &str = "escrow_shares";
    /// The secret of the account was made anew because it may be in other
    /// hands, and this vault lived under the one before: who has that one
    /// may have read it. Until the vault is made anew.
    pub const PQ_RESET: &str = "pq_reset";
    /// What the vault says of itself is not sealed by a secret of the
    /// account this device can check: it is taken for nothing.
    pub const ORIGIN_UNVERIFIED: &str = "origin_unverified";
}

/// The id and the generation of a vault this device made under the
/// passphrase v2, until its origin says `born`.
const MADE_KEY: &str = "cloud_vault_made";
/// Which passphrase opened the manifest, by its sha256 ([`Facts`]).
const FACTS_KEY: &str = "cloud_vault_facts";
/// What this device knows to go round the passphrase of its vault.
const EXPOSED_KEY: &str = "cloud_vault_exposed";
/// The answer of the last [`settle`].
const STATUS_KEY: &str = "cloud_vault_status";
/// What the answer of [`STATUS_KEY`] was made under ([`MadeUnder`]).
const STATUS_OF_KEY: &str = "cloud_vault_status_of";
/// The word of the last join the module refused, until a binding.
pub(crate) const REFUSED_KEY: &str = "cloud_vault_refused";
/// The sha256 of the manifest of the last join refused with
/// [`words::DOWNGRADED`], in hex: what the person's word names.
const REFUSED_MANIFEST_KEY: &str = "cloud_vault_refused_manifest";
/// What this device accepted of the origin of its vault ([`Accepted`]).
const ACCEPTED_KEY: &str = "cloud_vault_accepted";
/// The vault an escrow this device wrote names, and since when
/// ([`note_escrow`]).
const ESCROW_AT_KEY: &str = "cloud_vault_escrow_at";
/// The vault the escrow of the twelve words of this device names, and the
/// generation of the secret it carries, 0 for none ([`note_escrow_secret`]).
const ESCROW_PQ_KEY: &str = "cloud_vault_escrow_pq";
/// Whether shares of the twelve words at an address are, or may be, out,
/// as the device that keeps them last found ([`note_shares`]).
const SHARES_KEY: &str = "cloud_vault_shares_out";
/// The address of the twelve words in force on this device ([`note_words`]).
const WORDS_KEY: &str = "cloud_vault_words";
/// The address of the twelve words in the box of this device that it
/// learnt were replaced on another one ([`note_words_of`]): while it names
/// the words noted, [`shares_out`] knows nothing of them — whatever an
/// escrow pass or a course notes of them again (QA of rc.3, 2026-12-11).
const REPLACED_KEY: &str = "cloud_vault_words_replaced";
/// Whether the account has trusted people configured, as the account the
/// box keeps says (`recovery.configured`, [`note_trusted`]): "1" or "0".
const TRUSTED_KEY: &str = "cloud_vault_trusted";
/// Whether trusted people are set up on this device, as its box says
/// ([`note_trusted_here`]): "1" or "0". Their set gets the shares of words
/// issued anew here, so a reissue here does not lift
/// [`remedy::REISSUE_WORDS`] while it stands (№12 of the review of
/// 2026-12-12).
const TRUSTED_HERE_KEY: &str = "cloud_vault_trusted_here";
/// The four steps of [`VaultStatus::trusted_step`] were begun on this
/// device: "1" from the look that gave the first one until the trusted
/// people are set up here again beside a closed vault.
const STEPS_KEY: &str = "cloud_vault_trusted_steps";
/// A vault under the passphrase of before joined while the relays were
/// silent ([`Unverified`], fourth review, C3).
const UNVERIFIED_KEY: &str = config::PQ_UNVERIFIED_KEY;
/// The account (its public key, hex) whose facts this device keeps of the
/// vault ([`forget_other_account`]).
const ACCOUNT_KEY: &str = "cloud_vault_account";
/// The escrow of the twelve words was written over by a device that names
/// a vault before this one ([`Overwritten`]).
const OVERWRITTEN_KEY: &str = "cloud_vault_escrow_overwritten";
/// The signs that stood in the origin of the vault of this device at its
/// last look ([`Origin::escrow_over`], [`Over`]): what the status tells
/// on a device that read no such escrow itself, and what this device puts
/// into the origin again when a write of another took it away.
const OVER_KEY: &str = "cloud_vault_escrow_over";
/// The lifts this device owes the origin of its vault, by address
/// ([`Origin::escrow_over_lifted`]): the person's word that the device of
/// the older build is updated or gone ([`old_build_gone`]), and the words
/// this device issued anew ([`words_issued_anew`]); until a look wrote
/// them.
const OVER_GONE_KEY: &str = "cloud_vault_escrow_over_gone";

/// The escrow that stood at the address of the words of this device when
/// it last looked ([`EscrowStands`]).
const STANDING_KEY: &str = "cloud_vault_escrow_standing";

/// The escrow at `address` (the words in force on this device) was read
/// as written by another device with the same words, in the format of
/// before (version 1) and naming `vault_id`: a vault before the one of
/// this device. Such a device did not move after a re-creation — an app
/// of an older build — and writes its escrow again at its daily check,
/// which may be days apart: once the vault before is deleted, its escrow
/// leads the words nowhere (internal/pq-plan.md §11, row 133).
///
/// No time takes the flag away: an older build that is opened once a week
/// writes once a week. It goes with the words (a reissue: the older build
/// does not know the new ones), with the account, and by a lift in the
/// origin of the vault ([`Origin::escrow_over_lifted`]: the person's
/// word, [`old_build_gone`], or the words issued anew) — never because
/// the sign is missing from an origin: it is told again there
/// ([`settle_over`]). `told`: the origin it was last read to carry the
/// sign of, with the count of the sign; none after a sighting, which is
/// told anew.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Overwritten {
    pub(crate) address: String,
    pub(crate) vault_id: String,
    /// What does not read as a [`Told`] — the yes or no a build of the
    /// branch of 2026-12-07 kept for a day — is «not told»: told anew.
    #[serde(default, deserialize_with = "told_or_none")]
    pub(crate) told: Option<Told>,
}

fn told_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Told>, D::Error> {
    let read = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(read).unwrap_or_default())
}

/// Where and as which sign a flag was told ([`Overwritten`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Told {
    /// The vault whose origin carried the sign.
    pub(crate) vault: String,
    /// The count of the sign ([`Origin::escrow_over`]).
    pub(crate) count: u32,
}

/// The signs that stood in the origin of `vault` at the last look of
/// this device, by address with their counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Over {
    vault: String,
    #[serde(default)]
    signs: BTreeMap<String, u32>,
}

/// An escrow this device neither wrote nor read before, as a look read
/// it at the address of its words ([`note_escrow_read`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct EscrowRead<'a> {
    /// The vault it names.
    pub(crate) vault_id: &'a str,
    /// The version of its format.
    pub(crate) version: u8,
}

/// Whether `id` is a vault before the one this device is bound to: one it
/// knows to have a successor, or an ancestor the origin it accepted names.
async fn before_binding(db: &Pool<Sqlite>, id: &str) -> bool {
    let bound = config::load_binding(db).await.map(|b| b.vault_id);
    if bound.as_deref() == Some(id) {
        return false;
    }
    config::load_past(db).await.superseded.iter().any(|v| v == id)
        || accepted_ancestors(db).await.iter().any(|v| v == id)
}

/// What a look at the escrow of the words at `address` found
/// (`overwritten::refresh`, `overwritten::check`). `read`: an object this
/// device neither wrote nor read before. The flag is raised by one of the
/// format of before (version 1) that names a vault before this device's:
/// a build that knows of vaults made anew and holds the secret of the
/// account writes version 2, and such a device that has not moved yet
/// moves by itself — its escrow of a day is no older build (the second
/// review of the branch, m8). A flag of other words goes at once.
pub(crate) async fn note_escrow_read(db: &Pool<Sqlite>, address: &str, read: Option<EscrowRead<'_>>) {
    let kept: Option<Overwritten> = settings::get_json(db, OVERWRITTEN_KEY).await;
    if let Some(read) = read {
        if read.version == veydan_recovery::escrow::ESCROW_VERSION && before_binding(db, read.vault_id).await {
            // Seen again: told to the origin anew — the sign that stands
            // there is this sighting's too, and after a lift it is one
            // more than the lift.
            let flag =
                Overwritten { address: address.to_string(), vault_id: read.vault_id.to_string(), told: None };
            if kept.as_ref() != Some(&flag) && settings::set_json(db, OVERWRITTEN_KEY, &flag).await.is_ok() {
                changed().notify_one();
            }
            return;
        }
    }
    if kept.is_some_and(|kept| kept.address != address) && settings::delete(db, OVERWRITTEN_KEY).await.is_ok() {
        changed().notify_one();
    }
}

/// The flag of [`note_escrow_read`], when it is of the words at `address`
/// (`None`: whatever words it is of).
pub(crate) async fn escrow_overwritten(db: &Pool<Sqlite>, address: Option<&str>) -> Option<Overwritten> {
    settings::get_json::<Overwritten>(db, OVERWRITTEN_KEY)
        .await
        .filter(|kept| address.is_none_or(|address| address == kept.address))
}

/// The flag is of other words than those in force, or of another account.
async fn forget_overwritten(db: &Pool<Sqlite>, but: Option<&str>) {
    if escrow_overwritten(db, None).await.is_some_and(|kept| Some(kept.address.as_str()) != but) {
        let _ = settings::delete(db, OVERWRITTEN_KEY).await;
    }
}

/// What the status kept of the sign of an origin is of another account,
/// and so is the escrow this device saw standing.
async fn forget_over(db: &Pool<Sqlite>) {
    for key in [OVER_KEY, OVER_GONE_KEY, STANDING_KEY] {
        if settings::get(db, key).await.is_some() {
            let _ = settings::delete(db, key).await;
        }
    }
}

/// The lifts this device owes the origin of its vault ([`OVER_GONE_KEY`]).
pub(crate) async fn owed_lifts(db: &Pool<Sqlite>) -> BTreeMap<String, u32> {
    settings::get_json(db, OVER_GONE_KEY).await.unwrap_or_default()
}

/// What [`old_build_gone`] changed on this device.
pub(crate) struct Word {
    /// The flag it took away.
    flag: Option<Overwritten>,
    /// What was owed before it, and what it left owed.
    owed: BTreeMap<String, u32>,
    left: BTreeMap<String, u32>,
}

/// The person's word: the device of the older build is updated or gone.
/// The flag of this device goes now, and the next look lifts the sign in
/// the origin of the vault ([`Origin::lift_escrow_over`]), where the
/// other devices read it — the deletion of the vault before a re-creation
/// goes on then. The lift is of the signs this device knows now, by
/// their counts, and of nothing above them (the fourth review of the
/// branch, m2): the count its own flag was told as, and those of the
/// origin at its last look — the command looks first. A sighting this
/// device never told is withdrawn with its flag and lifts nothing; an
/// escrow of the format of before read after the word counts one more,
/// and raises both again.
///
/// The answer is what the word changed on this device, for the word that
/// is taken back ([`say_old_build_gone`]).
pub(crate) async fn old_build_gone(db: &Pool<Sqlite>) -> Result<Word, CloudError> {
    let mut lifts = owed_lifts(db).await;
    let before = lifts.clone();
    let mut lift = |address: String, count: u32| {
        let owed = lifts.entry(address).or_insert(count);
        *owed = (*owed).max(count);
    };
    let flag = escrow_overwritten(db, None).await;
    if let Some(flag) = &flag {
        if let Some(told) = &flag.told {
            lift(flag.address.clone(), told.count);
        }
        settings::delete(db, OVERWRITTEN_KEY).await.map_err(crypto)?;
    }
    if let Some(over) = settings::get_json::<Over>(db, OVER_KEY).await {
        for (address, count) in over.signs {
            lift(address, count);
        }
    }
    if lifts != before {
        settings::set_json(db, OVER_GONE_KEY, &lifts).await.map_err(crypto)?;
    }
    Ok(Word { flag, owed: before, left: lifts })
}

/// The person's word given now, whole or not at all (the fifth review of
/// the branch, n4). `look` is the look of the vault ([`settle`]): made
/// first, so that the word is of what the origin says now (one that
/// fails leaves it to what this device knew), and made again right after
/// the word, to write it. A word that look did not write — the storage
/// did not answer, the vault did not open — is not kept for a later one:
/// written days after, it would lift what was told since at the count it
/// names. The flag and what was owed are as before the word, and the
/// answer is the failure of the look ([`VAULT_UNREACHABLE`] when it
/// answered without reaching the origin): the person says it again.
///
/// Only the word is taken back, never what came since: the look after it
/// may last as long as the network lets it, and the daily check of the
/// escrow ([`note_escrow_read`]) and the words issued anew
/// ([`words_issued_anew`]) wait for no lane of this. The flag comes back
/// only while there is none — one raised meanwhile is a sighting after
/// the one the word took, and stays, to be told as such — and of what is
/// owed, only an address the word wrote that still holds its count (the
/// sixth review, 4).
pub(crate) async fn say_old_build_gone<Look>(
    db: &Pool<Sqlite>,
    look: impl Fn() -> Look,
) -> Result<VaultStatus, CloudError>
where
    Look: std::future::Future<Output = Result<VaultStatus, CloudError>>,
{
    let _ = look().await;
    let word = old_build_gone(db).await?;
    let looked = look().await;
    // A look that came to the origin leaves no word of the person owed
    // ([`over_settled`]): a lift the word wrote that is owed no more
    // says that the look was such a one. A word that wrote none — the
    // sighting of its flag was never told, or its address is lifted for
    // good already by words issued anew — has nothing owed to tell by,
    // and what is owed looks the same whether the look came there or
    // failed: then the look answers for itself, and one that failed
    // takes the word back, its flag too (the seventh round, 3).
    let mut owed = owed_lifts(db).await;
    let for_good = origin::ESCROW_OVER_FOR_GOOD;
    let written = word.left.iter().any(|(address, count)| {
        *count != for_good && word.owed.get(address) != Some(count) && !owed.contains_key(address)
    });
    if owed.values().all(|count| *count == for_good) && (written || looked.is_ok()) {
        return looked;
    }
    if let (Some(flag), None) = (&word.flag, escrow_overwritten(db, None).await) {
        settings::set_json(db, OVERWRITTEN_KEY, flag).await.map_err(crypto)?;
    }
    let now = owed.clone();
    for (address, count) in &word.left {
        let was = word.owed.get(address);
        if was == Some(count) || owed.get(address) != Some(count) {
            continue;
        }
        match was {
            Some(was) => owed.insert(address.clone(), *was),
            None => owed.remove(address),
        };
    }
    match owed.is_empty() {
        _ if owed == now => {}
        true => settings::delete(db, OVER_GONE_KEY).await.map_err(crypto)?,
        false => settings::set_json(db, OVER_GONE_KEY, &owed).await.map_err(crypto)?,
    }
    Err(looked.err().unwrap_or_else(|| {
        CloudError::new(VAULT_UNREACHABLE, "the vault was not looked at, and the word is not taken: say it again")
    }))
}

/// This device issued the twelve words anew, and the words before them
/// had their escrow at `before`: a build that wrote under those does not
/// know the new ones, so the signs of that address are lifted for good
/// at the next look ([`origin::ESCROW_OVER_FOR_GOOD`]). Only the device
/// that issues says so: that another device keeps words of a greater
/// generation proves nothing — the generation is dealt by each device,
/// and is no clock of the account (the third review of the branch, m4).
pub(crate) async fn words_issued_anew(db: &Pool<Sqlite>, before: &str) {
    let mut lifts = owed_lifts(db).await;
    lifts.insert(before.to_string(), origin::ESCROW_OVER_FOR_GOOD);
    let _ = settings::set_json(db, OVER_GONE_KEY, &lifts).await;
    if escrow_overwritten(db, Some(before)).await.is_some() {
        let _ = settings::delete(db, OVERWRITTEN_KEY).await;
    }
    changed().notify_one();
}

/// The sign of an escrow written over, between this device and the origin
/// `known` of its vault `id` ([`Origin::escrow_over`]); `true`: the
/// origin is to be written. A sign is never taken for lifted because it
/// is missing — the origin is read, changed and put back by every device
/// with no condition, a look of another may have put its own copy over
/// the sign, an origin sealed again from what was accepted starts without
/// it, and so does the origin of a vault made anew (the third review of
/// the branch, M1 and M2):
///
/// - the lifts this device owes ([`owed_lifts`]) are written where a sign
///   of their address is in the origin, by the count the word knew and
///   nothing above it; with no sign there nothing is written — a lift is
///   a line of the origin for good (the fourth review, m2 and m4);
/// - the signs the origin carried at the last look of this device
///   ([`Over`]), in this vault or in one before it, go in again unless a
///   lift reached them — one in the origin, or one this device owes;
/// - the flag of this device: told and reached by a lift, it goes; told
///   and missing — from this origin, or because the device moved to
///   another vault since — it is told again under its count; not told
///   yet, it joins the sign that stands or counts one above the lift;
/// - lifts above the number an origin keeps go
///   ([`Origin::prune_escrow_over_lifts`]).
///
/// [`over_settled`] keeps the outcome once the origin is written.
async fn settle_over(db: &Pool<Sqlite>, id: &str, known: &mut Origin) -> bool {
    let before = (known.escrow_over.clone(), known.escrow_over_lifted.clone());
    let owed = owed_lifts(db).await;
    for (address, count) in &owed {
        if known.escrow_over.contains_key(address) {
            known.lift_escrow_over(address, *count);
        }
    }
    let reached = |address: &str, count: u32| count <= owed.get(address).copied().unwrap_or(0);
    if let Some(over) = settings::get_json::<Over>(db, OVER_KEY).await {
        if over.vault == id || before_binding(db, &over.vault).await {
            for (address, count) in &over.signs {
                if !reached(address, *count) {
                    known.escrow_over_again(address, *count);
                }
            }
        }
    }
    if let Some(flag) = escrow_overwritten(db, None).await {
        let lifted = known.escrow_over_lifted_to(&flag.address);
        match &flag.told {
            Some(told) if told.count <= lifted || reached(&flag.address, told.count) => {
                let _ = settings::delete(db, OVERWRITTEN_KEY).await;
            }
            Some(told) => {
                known.escrow_over_again(&flag.address, told.count);
            }
            // Under words issued anew no sign stands again.
            None if reached(&flag.address, origin::ESCROW_OVER_FOR_GOOD)
                || known.escrow_over_seen(&flag.address).is_none() =>
            {
                let _ = settings::delete(db, OVERWRITTEN_KEY).await;
            }
            None => {}
        }
    }
    known.prune_escrow_over_lifts(|address| owed.contains_key(address));
    before != (known.escrow_over.clone(), known.escrow_over_lifted.clone())
}

/// After [`settle_over`] and the write of the origin, if one was due —
/// never after a write that failed, which ends the look: `known` is the
/// origin of the vault `id` as the storage holds it now, none in a vault
/// without one. The flag of this device is told only when that origin
/// carries its sign (a vault with no origin tells nobody, and the flag
/// waits untold). What is owed: a word of the person is spent at the
/// first look that came this far — written where a sign stood for it,
/// and of nothing told later, in a vault without an origin too (the
/// fifth review, n4: a word kept for an origin to come would lift what
/// is told in it after the word); words issued anew stay owed until an
/// origin carries their lift, which is written only over a sign of the
/// words before, and a vault without an origin leaves them owed (the
/// fourth review, m5). The signs that stand are kept for the status and
/// for the next look.
async fn over_settled(db: &Pool<Sqlite>, id: &str, known: Option<&Origin>) {
    if let Some(flag) = escrow_overwritten(db, None).await {
        let told = known
            .and_then(|o| o.escrow_over_at(&flag.address))
            .map(|count| Told { vault: id.to_string(), count });
        if told.is_some() && told != flag.told {
            let _ = settings::set_json(db, OVERWRITTEN_KEY, &Overwritten { told, ..flag }).await;
        }
    }
    let owed = owed_lifts(db).await;
    if !owed.is_empty() {
        let for_good = origin::ESCROW_OVER_FOR_GOOD;
        let carried = |address: &str| known.is_some_and(|o| o.escrow_over_lifted_to(address) >= for_good);
        let left: BTreeMap<String, u32> = owed
            .iter()
            .filter(|(address, count)| **count == for_good && !carried(address))
            .map(|(address, count)| (address.clone(), *count))
            .collect();
        if left != owed {
            let _ = match left.is_empty() {
                true => settings::delete(db, OVER_GONE_KEY).await,
                false => settings::set_json(db, OVER_GONE_KEY, &left).await,
            };
        }
    }
    let kept: Option<Over> = settings::get_json(db, OVER_KEY).await;
    let signs = known.map(|o| o.escrow_over_standing()).unwrap_or_default();
    let now = (!signs.is_empty()).then(|| Over { vault: id.to_string(), signs });
    if kept != now {
        let _ = match &now {
            Some(now) => settings::set_json(db, OVER_KEY, now).await,
            None => settings::delete(db, OVER_KEY).await,
        };
    }
}

/// The signs this device knows to have stood, by address with their
/// counts: those of the origin of its vault (or of a vault before it) at
/// its last look, and the one its own flag was told as. What a judgement
/// of the origins is made with beside them ([`Origin::escrow_over_again`]):
/// a sign a write of another device took out of the origin is still
/// known here until a lift reaches it.
pub(crate) async fn signs_known(db: &Pool<Sqlite>) -> BTreeMap<String, u32> {
    let mut signs = BTreeMap::new();
    if let Some(over) = settings::get_json::<Over>(db, OVER_KEY).await {
        let bound = config::load_binding(db).await.map(|b| b.vault_id);
        if Some(&over.vault) == bound.as_ref() || before_binding(db, &over.vault).await {
            signs = over.signs;
        }
    }
    if let Some(Overwritten { address, told: Some(told), .. }) = escrow_overwritten(db, None).await {
        let known = signs.entry(address).or_insert(told.count);
        *known = (*known).max(told.count);
    }
    // A lift this device owes reaches them before the origin says so.
    let owed = owed_lifts(db).await;
    signs.retain(|address, count| *count > owed.get(address).copied().unwrap_or(0));
    signs
}

/// Whether an escrow of the twelve words of this account was read as
/// written over by an older build: by this device, or by another one of
/// its vault, as the origin of that vault said at the last look.
async fn escrow_old_build(db: &Pool<Sqlite>) -> bool {
    if escrow_overwritten(db, None).await.is_some() {
        return true;
    }
    let kept: Option<Over> = settings::get_json(db, OVER_KEY).await;
    let bound = config::load_binding(db).await.map(|b| b.vault_id);
    kept.is_some_and(|over| Some(over.vault) == bound && !over.signs.is_empty())
}

/// The escrow that stood at the address of the words of this device at
/// its last look, and the vault it names: what this device wrote there,
/// or read there (`overwritten`). `seen`: by a look since it was last
/// asked about ([`ask_escrow_standing`]) — a look that did not reach the
/// server says nothing of what stands now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct EscrowStands {
    address: String,
    sha256: String,
    vault_id: String,
    #[serde(default)]
    seen: bool,
}

/// What a look saw standing at `address`: the object of this `sha256`.
/// `vault_id`: the vault it names, when the look opened or wrote it; none
/// when the look only saw that the object is still the one of that hash —
/// the vault noted of it before stands — or one this device knows
/// nothing of.
pub(crate) async fn note_escrow_standing(db: &Pool<Sqlite>, address: &str, sha256: &str, vault_id: Option<&str>) {
    let kept: Option<EscrowStands> = settings::get_json(db, STANDING_KEY).await;
    let same = kept.filter(|kept| kept.address == address && kept.sha256.eq_ignore_ascii_case(sha256));
    let now = match (vault_id, same) {
        (Some(vault_id), _) => Some(vault_id.to_string()),
        (None, Some(kept)) => Some(kept.vault_id),
        (None, None) => None,
    };
    let _ = match now {
        Some(vault_id) => {
            let standing = EscrowStands { address: address.to_string(), sha256: sha256.to_string(), vault_id, seen: true };
            settings::set_json(db, STANDING_KEY, &standing).await
        }
        None => settings::delete(db, STANDING_KEY).await,
    };
}

/// Before a look whose outcome is asked about ([`escrow_standing`]): what
/// an earlier look saw is not what stands now.
pub(crate) async fn ask_escrow_standing(db: &Pool<Sqlite>) {
    if let Some(kept) = settings::get_json::<EscrowStands>(db, STANDING_KEY).await.filter(|kept| kept.seen) {
        let _ = settings::set_json(db, STANDING_KEY, &EscrowStands { seen: false, ..kept }).await;
    }
}

/// The vault the escrow at `address` names, as a look since
/// [`ask_escrow_standing`] saw it standing; none when no look reached the
/// server since, or nothing this device opened stands there.
pub(crate) async fn escrow_standing(db: &Pool<Sqlite>, address: &str) -> Option<String> {
    settings::get_json::<EscrowStands>(db, STANDING_KEY)
        .await
        .filter(|kept| kept.seen && kept.address == address)
        .map(|kept| kept.vault_id)
}

/// A vault this device, holding no secret and knowing no record, joined
/// under the passphrase of before while the relays were silent: every
/// cycle asks them again ([`check_bound`]) until they answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Unverified {
    vault_id: String,
    /// The sha256 of its manifest, in hex: what the person's word names.
    manifest_sha256: String,
    /// The word of the refusal once the relays told of a record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refused: Option<String>,
}

/// What the functions of this file take from the app.
pub struct Sources<'a> {
    pub db: &'a Pool<Sqlite>,
    pub signer: &'a dyn Signer,
    /// The post-quantum secret of the account, the messenger's; `None` in
    /// a product whose messenger keeps none: every vault is of before.
    pub pq: Option<&'a dyn PqAccount>,
}

fn crypto(e: impl std::fmt::Display) -> CloudError {
    CloudError::new(code::CRYPTO, e.to_string())
}

fn app_error(e: CloudError) -> AppError {
    AppError::other(e)
}

pub(crate) fn word(code: &str, message: &str) -> CloudError {
    CloudError::new(code, message)
}

pub(crate) fn needs_confirm() -> CloudError {
    word(
        words::NEEDS_CONFIRM,
        "the account has a post-quantum secret this device does not hold: confirm the device first",
    )
}

/// A failure of the storage in the words of the module.
pub(crate) fn storage_error(e: SyncError) -> CloudError {
    match e {
        SyncError::Auth(m) => CloudError::new(code::BAD_REQUEST, m),
        // The key of the identity did not read under the signer of the
        // storage (`storage` of the seams, as `sync::sync_error` words
        // it): said with its word first, as `locked` and `no_identity`
        // come — the same code is a storage that did not answer.
        SyncError::Disk(m) if m.strip_prefix(code::STORAGE).is_some_and(|rest| rest.starts_with(": ")) => {
            key_unreadable(&m)
        }
        other => CloudError::new(code::STORAGE, other.to_string()),
    }
}

/// The word a failure of a look begins with when the key of the identity
/// of this device did not read (`recreate::paused::KEY_UNREADABLE`).
pub(crate) const KEY_UNREADABLE: &str = "key_unreadable";

fn key_unreadable(why: &str) -> CloudError {
    CloudError::new(code::STORAGE, format!("{KEY_UNREADABLE}: {why}"))
}

/// A refusal of the signer asked by the look itself: a key that does not
/// read is told as [`storage_error`] tells it.
fn signer_error(e: CloudError) -> CloudError {
    match e.is(code::STORAGE) {
        true => key_unreadable(&e.message),
        false => e,
    }
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// The two halves the passphrases are made of, as the messenger gives
/// them.
pub(crate) struct Phrases {
    /// `k_cl`: the 32 bytes whose base64 is the passphrase of before.
    classical: Zeroizing<[u8; 32]>,
    /// The key of the account, for the passphrase v2.
    pub(crate) npub: Option<[u8; 32]>,
}

impl Phrases {
    /// `keys` empty: the public key is not asked for.
    pub(crate) async fn of(signer: &dyn Signer, keys: &VaultKeys) -> Result<Phrases, CloudError> {
        let classical = signer.derive_secret(SYNC_VAULT_PASSPHRASE).await.map_err(signer_error)?;
        let npub = match keys.current.is_some() || !keys.earlier.is_empty() {
            true => Some(
                crate::social::unhex32(&signer.pubkey().await.map_err(signer_error)?)
                    .ok_or_else(|| crypto("the key of the account is not 32 bytes of hex"))?,
            ),
            false => None,
        };
        Ok(Phrases { classical, npub })
    }

    fn v1(&self) -> Zeroizing<String> {
        crate::sync::passphrase_of(&self.classical)
    }

    /// `None` for a vault whose id is not 16 bytes of hex: no passphrase
    /// v2 is defined for it.
    pub(crate) fn v2(&self, key: &VaultKey, vault_id: &str) -> Option<Zeroizing<String>> {
        let id = rk::vault_id_bytes(vault_id)?;
        let npub = self.npub.as_ref()?;
        Some(rk::sync_vault_passphrase_v2(&key.key, &self.classical, npub, key.generation, &id))
    }
}

/// Which passphrase opened a manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum By {
    /// v2 of the secret this device holds by right.
    V2,
    /// v2 of a secret of an earlier generation it keeps.
    Earlier,
    /// The passphrase of the nsec alone.
    V1,
    /// None of those the device has.
    None,
}

/// The candidates in the order they are tried, with what each one is.
/// `v1`: the passphrase of the nsec alone is among them, the last.
fn candidates(
    phrases: &Phrases,
    keys: &VaultKeys,
    vault_id: &str,
    v1: bool,
) -> (Vec<Zeroizing<String>>, Vec<By>) {
    let (mut tries, mut what) = (Vec::new(), Vec::new());
    let of = keys.current.iter().map(|k| (k, By::V2)).chain(keys.earlier.iter().map(|k| (k, By::Earlier)));
    // Never a key below the floor of a leak (third review, C1).
    let above_floor = |key: &&VaultKey| keys.leak_before.is_none_or(|floor| key.generation >= floor);
    for (key, by) in of.filter(|(key, _)| above_floor(key)) {
        if let Some(passphrase) = phrases.v2(key, vault_id) {
            tries.push(passphrase);
            what.push(by);
        }
    }
    if v1 {
        tries.push(phrases.v1());
        what.push(By::V1);
    }
    (tries, what)
}

/// [`Engine::unlock_any`], with no candidate at all being «none opens».
async fn open_any(manifest: &Manifest, tries: Vec<Zeroizing<String>>) -> Result<(usize, Vmk), SyncError> {
    match tries.is_empty() {
        true => Err(SyncError::WrongPassphrase),
        false => Engine::unlock_any(manifest, tries).await,
    }
}

/// Which key of this device opens a manifest ([`opened_by`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opened {
    /// None it keeps.
    No,
    /// A passphrase v2 of a secret it keeps, of now or of before.
    Secret,
    /// Only a passphrase v2 of a secret below the floor of a leak, which
    /// a join never tries.
    Leaked,
    /// The passphrase of the nsec alone.
    Before,
}

/// Whether anything this device keeps opens `manifest`, asked before a
/// vault is given up for lost (`anew`, 14.13): the passphrase v2 of every
/// secret it keeps — those below the floor of a leak too, which a join
/// never tries — and the passphrase of before, wherever the vault lives.
/// A failure is a failure, never «none opens».
pub(crate) async fn opened_by(phrases: &Phrases, keys: &VaultKeys, manifest: &Manifest) -> Result<Opened, SyncError> {
    // The keys a join tries first: one of them that opens is the answer.
    let below = |key: &&VaultKey| keys.leak_before.is_some_and(|floor| key.generation < floor);
    let (leaked, sound): (Vec<&VaultKey>, Vec<&VaultKey>) = keys.current.iter().chain(&keys.earlier).partition(below);
    let of = |held: &[&VaultKey]| -> Vec<Zeroizing<String>> {
        held.iter().filter_map(|key| phrases.v2(key, &manifest.vault_id)).collect()
    };
    let mut tries = of(&sound);
    let sound = tries.len();
    tries.extend(of(&leaked));
    let secrets = tries.len();
    tries.push(phrases.v1());
    match Engine::unlock_any(manifest, tries).await {
        Ok((at, _)) if at < sound => Ok(Opened::Secret),
        Ok((at, _)) if at < secrets => Ok(Opened::Leaked),
        Ok(_) => Ok(Opened::Before),
        Err(SyncError::WrongPassphrase) => Ok(Opened::No),
        Err(e) => Err(e),
    }
}

/// Whether the passphrase v2 of `key` opens `manifest`: a secret an
/// escrow of the twelve words carries, tried before the vault is given up
/// for lost (`anew`).
pub(crate) async fn opens_with(phrases: &Phrases, key: &VaultKey, manifest: &Manifest) -> Result<bool, SyncError> {
    let Some(passphrase) = phrases.v2(key, &manifest.vault_id) else {
        return Ok(false);
    };
    match Engine::unlock_any(manifest, vec![passphrase]).await {
        Ok(_) => Ok(true),
        Err(SyncError::WrongPassphrase) => Ok(false),
        Err(e) => Err(e),
    }
}

/// The keys of the passphrase v2 the device has, from what it holds: no
/// relay is asked.
pub(crate) async fn keys_of(sources: &Sources<'_>) -> Result<VaultKeys, CloudError> {
    match sources.pq {
        Some(pq) => pq.vault_keys().await,
        None => Ok(VaultKeys::default()),
    }
}

async fn held_of(sources: &Sources<'_>) -> Result<PqHeld, CloudError> {
    match sources.pq {
        Some(pq) => pq.held().await,
        None => Ok(PqHeld::None),
    }
}

/// Whether the root of `storage` holds the catalogue the manifest `id`
/// would point to: a vault made anew by a later build (14.3). A question
/// that failed is a failure, never «no pointer» (row 154 of §11 of
/// internal/pq-plan.md): on that answer a join of a pointer was refused
/// in the words of a closed vault and the refusal kept.
async fn is_pointer(storage: &dyn Storage, id: &str) -> Result<bool, SyncError> {
    let key = format!("{}/manifest.json", catalogue_of(id));
    storage.exists(&key).await
}

/// The master key of the vault whose `manifest` a join read from
/// `storage`: the passphrases of what this device holds are tried, v2 of
/// its secret first, the one of before last. Nothing is written. When
/// none opens, the answer is a word of [`words`], or the engine's «wrong
/// passphrase» as before for an account nothing says has a secret.
///
/// `ask.catalogue`: the manifest lies in a catalogue the root points to,
/// where only a vault under the passphrase v2 lives — the one of before is
/// not tried (finding C4). A manifest of the root that opens only with the
/// passphrase of before, on a device that knows a key record of the
/// account (its holder, or one to be confirmed), is refused with
/// [`words::DOWNGRADED`] unless the person said to join it
/// (`ask.accept_v1`). A device that knows no record asks the relays once
/// (third review, C3): a record there is the same refusal for a holder and
/// [`words::NEEDS_CONFIRM`] for a device to be confirmed, a real «no
/// record» joins as before, no answer is [`words::RELAYS_UNREACHABLE`] — a
/// vault planted under the passphrase of before is never joined because
/// the relays were silent. An account without the protection pays that
/// one question.
pub async fn unlock(
    sources: &Sources<'_>,
    storage: &dyn Storage,
    manifest: &Manifest,
    ask: Ask,
) -> CmdResult<Vmk> {
    // A seam that fails is a device without keys of the passphrase v2:
    // the join of before, which nothing new can stop.
    let keys = keys_of(sources).await.unwrap_or_default();
    let phrases = Phrases::of(sources.signer, &keys).await.map_err(app_error)?;
    let (tries, what) = candidates(&phrases, &keys, &manifest.vault_id, !ask.catalogue);
    match open_any(manifest, tries).await {
        Ok((at, vmk)) => {
            let shown = manifest_sha256(manifest);
            if what[at] == By::V1 && ask.accept_v1 != Some(shown) {
                let downgraded = || {
                    word(
                        words::DOWNGRADED,
                        "the account has a post-quantum secret and the vault in the storage opens without it: join it only if it is yours",
                    )
                };
                // `look` answers what is kept when the relays are silent;
                // `fresh` tells silence apart (fourth review, C3).
                let mut unverified = false;
                let refusal = match held_of(sources).await {
                    Ok(PqHeld::Secret(_) | PqHeld::Unconfirmed { .. }) => Some(downgraded()),
                    // What this device holds is not known: a holder would
                    // be marked, and its secret then lift the mark as
                    // gained. The join is refused, to be tried again (sixth
                    // review, 2).
                    Err(e) => return Err(app_error(e)),
                    Ok(PqHeld::None) => match sources.pq {
                        None => None,
                        Some(pq) => match pq.fresh().await {
                            Ok(Some(PqHeld::None)) => None,
                            Ok(Some(PqHeld::Secret(_))) => Some(downgraded()),
                            Ok(Some(PqHeld::Unconfirmed { .. })) => Some(needs_confirm()),
                            // Silence: the join of before, marked, and asked
                            // again every cycle (14.2).
                            Ok(None) | Err(_) => {
                                unverified = true;
                                None
                            }
                        },
                    },
                };
                let mark = Unverified {
                    vault_id: manifest.vault_id.clone(),
                    manifest_sha256: crate::nip98::hex(&shown),
                    refused: None,
                };
                match (unverified, &refusal) {
                    (true, _) => settings::set_json(sources.db, UNVERIFIED_KEY, &mark).await.map_err(crypto).map_err(app_error)?,
                    (false, None) => forget_unverified(sources.db).await,
                    (false, Some(_)) => {}
                }
                if let Some(refusal) = refusal {
                    let _ = settings::set(sources.db, REFUSED_KEY, &refusal.code).await;
                    let _ = settings::set(sources.db, REFUSED_MANIFEST_KEY, &crate::nip98::hex(&shown)).await;
                    return Err(app_error(refusal));
                }
            }
            if what[at] == By::V1 && ask.accept_v1 == Some(shown) {
                // The person's word: the join of before, no question left.
                forget_unverified(sources.db).await;
            }
            if what[at] != By::V1 {
                // Opened by a secret: whatever was marked is no question now
                // (fifth review, B).
                forget_unverified(sources.db).await;
            }
            forget_refusal(sources.db).await;
            Ok(vmk)
        }
        Err(SyncError::WrongPassphrase) => {
            // A pointer opens with nothing: the join goes on to the
            // catalogue it names, and this answer is dropped.
            // Whether it is one was not answered: the failure of the
            // storage, and nothing is kept of a refusal.
            if !ask.catalogue && is_pointer(storage, &manifest.vault_id).await.map_err(AppError::other)? {
                return Err(AppError::other(SyncError::WrongPassphrase));
            }
            Err(match why_closed(sources).await {
                Some(refusal) => {
                    let _ = settings::set(sources.db, REFUSED_KEY, &refusal.code).await;
                    app_error(refusal)
                }
                None => AppError::other(SyncError::WrongPassphrase),
            })
        }
        Err(e) => Err(AppError::other(e)),
    }
}

/// Why no passphrase of this device opened the manifest; `None` when
/// nothing says more than «wrong passphrase». The one place a join asks
/// the relays.
async fn why_closed(sources: &Sources<'_>) -> Option<CloudError> {
    match sources.pq?.look().await {
        Ok(PqHeld::Unconfirmed { .. }) => Some(needs_confirm()),
        Ok(PqHeld::Secret(_)) => Some(word(
            words::OTHER_SECRET,
            "the vault is wrapped under another post-quantum secret than this device holds",
        )),
        Ok(PqHeld::None) | Err(_) => None,
    }
}

fn rolled_back(why: &str) -> AppError {
    app_error(word(config::WORD_ROLLED_BACK, why))
}

/// The module vouches for the successor of the vault `from` (14.3): the
/// vault of `manifest`, in the catalogue `storage` shows, opens with a
/// passphrase v2 of this device (never the one of before), and its origin
/// — kind `moved`, sealed by a secret of the account this device has —
/// names `from` among the vaults it was carried over from. Nothing is
/// written. A vault that does not open answers as a join does
/// (`vault_needs_confirm`, `vault_other_secret`); one whose origin does
/// not say so under a seal is `vault_rolled_back`: the device stays where
/// it is.
pub async fn successor(
    sources: &Sources<'_>,
    storage: &dyn Storage,
    manifest: &Manifest,
    from: &str,
) -> CmdResult<Successor> {
    let keys = keys_of(sources).await.map_err(app_error)?;
    let phrases = Phrases::of(sources.signer, &keys).await.map_err(app_error)?;
    match open_successor(&keys, &phrases, storage, manifest, from).await {
        // Moved only on a fresh answer of the relays that the secret whose
        // key sealed the successor is the secret of the account now (C1): a
        // device that missed a reset for a leak holds the leaked key, and a
        // seal made with it checks.
        Ok((found, sealed_by)) => match fresh_for(sources, sealed_by).await {
            Ok(()) => Ok(found),
            Err(refusal) => Err(app_error(refusal)),
        },
        Err(NoSuccessor::Closed) => {
            // What the root points to cannot be read by this device (it is
            // to be confirmed first, or missed a change of the secret): a
            // vault started anew in place of its own would look just so.
            // It has the key of its vault and says there that it is here
            // (14.13, `anew::note_closed`).
            crate::anew::note_closed(sources.db, from, &manifest.vault_id).await;
            Err(match why_closed(sources).await {
                Some(refusal) => app_error(refusal),
                None => rolled_back("the vault the storage points to opens with no key of this device"),
            })
        }
        Err(NoSuccessor::Newer) => Err(app_error(newer_build())),
        Err(NoSuccessor::Unread(e)) => Err(AppError::other(e)),
        Err(NoSuccessor::Unsealed(why)) => Err(rolled_back(why)),
        Err(NoSuccessor::NotFrom) => {
            Err(rolled_back("the vault the storage points to was not made from the vault of this device"))
        }
        // Not a successor: nothing of the vault of this device is in it.
        // The device stays, and its status says what it met (14.13).
        Err(NoSuccessor::Anew(replaced)) => {
            crate::anew::note_elsewhere(sources.db, from, &manifest.vault_id, &replaced).await;
            Err(app_error(started_anew()))
        }
    }
}

fn started_anew() -> CloudError {
    word(
        words::STARTED_ANEW,
        "the vault of the account was started anew in place of the vault of this device: this device stays where it is",
    )
}

/// Whether the vault of `manifest` in `storage` was made from `from`: it
/// opens with a passphrase v2 of this device and its sealed origin names
/// `from` among the vaults before it. No fresh answer of the relays: it
/// only keeps a catalogue from being taken away (eighth review, 3). `Err`:
/// the storage or the keys did not answer, a doubt.
pub(crate) async fn made_from(
    sources: &Sources<'_>,
    storage: &dyn Storage,
    manifest: &Manifest,
    from: &str,
) -> Result<MadeFrom, Doubt> {
    let keys = keys_of(sources).await.map_err(Doubt::Keys)?;
    let phrases = Phrases::of(sources.signer, &keys).await.map_err(Doubt::Keys)?;
    match open_successor(&keys, &phrases, storage, manifest, from).await {
        Ok(_) => Ok(MadeFrom::Yes),
        Err(NoSuccessor::Unread(e)) => Err(Doubt::Storage(e)),
        Err(NoSuccessor::Newer) => Err(Doubt::Newer),
        Err(NoSuccessor::Closed) => Ok(MadeFrom::Closed),
        // Sealed, checked, and it names `from` as the vault it replaced,
        // never as one it was carried over from.
        Err(NoSuccessor::NotFrom | NoSuccessor::Anew(_)) => Ok(MadeFrom::No),
        Err(NoSuccessor::Unsealed(_)) => Ok(MadeFrom::Unsealed),
    }
}

/// Why [`made_from`] could not tell: what did not answer, kept as it was
/// said, so that the caller tells a closed lock or another account's key
/// from a network that is down (the second review of the branch, m6).
#[derive(Debug)]
pub(crate) enum Doubt {
    /// The keys of the account or the signer of the identity.
    Keys(CloudError),
    /// The storage, which signs its requests with the same signer.
    Storage(SyncError),
    /// The origin of the vault is of a later build.
    Newer,
}

/// The answer of [`made_from`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MadeFrom {
    /// It opens, and its sealed origin names `from`.
    Yes,
    /// It opens, and its origin, sealed and checked, does not name `from`.
    No,
    /// It opens, and its origin is not there, does not open or stands
    /// under no seal this device checks: it cannot be told (tenth review,
    /// 3).
    Unsealed,
    /// No key of this device opens it: it cannot be told (ninth review, C).
    Closed,
}

/// Why the vault the root points to is no successor of `from` for keys.
enum NoSuccessor {
    /// No passphrase v2 of the keys opens it.
    Closed,
    /// Its origin is of a later build.
    Newer,
    /// The storage did not answer.
    Unread(SyncError),
    /// Its origin is not there, does not open, or is not sealed by the keys.
    Unsealed(&'static str),
    /// Its origin, sealed by the keys, does not name `from` among the
    /// vaults before it.
    NotFrom,
    /// Its origin, `born` and sealed by the keys, names `from` as the vault
    /// it was started anew in place of (14.13), at this time: nothing of
    /// `from` is in it.
    Anew(origin::Replaced),
}

fn newer_build() -> CloudError {
    word(words::NEWER, "the vault was made anew by a later version of the app: update the app on this device")
}

/// [`successor`] with the keys given: the vault of `manifest` opens with a
/// passphrase v2 of `keys` (never the one of before), and its origin —
/// kind `moved`, sealed by one of `keys` — names `from` among the vaults
/// it was carried over from.
async fn open_successor(
    keys: &VaultKeys,
    phrases: &Phrases,
    storage: &dyn Storage,
    manifest: &Manifest,
    from: &str,
) -> Result<(Successor, u32), NoSuccessor> {
    let (tries, _) = candidates(phrases, keys, &manifest.vault_id, false);
    let vmk = match open_any(manifest, tries).await {
        Ok((_, vmk)) => vmk,
        Err(SyncError::WrongPassphrase) => return Err(NoSuccessor::Closed),
        Err(e) => return Err(NoSuccessor::Unread(e)),
    };
    let origin = match Engine::origin_in(storage, &vmk, &manifest.vault_id).await {
        Ok(Some(origin)) => origin,
        Ok(None) => return Err(NoSuccessor::Unsealed("the vault the storage points to has no origin")),
        // `Disk`: the signer of the request could not read its key
        // (`sync::sync_error`) — nothing was asked, nothing is known.
        Err(e @ (SyncError::Storage(_) | SyncError::Auth(_) | SyncError::Disk(_))) => {
            return Err(NoSuccessor::Unread(e))
        }
        Err(_) => return Err(NoSuccessor::Unsealed("the origin of the vault the storage points to does not open")),
    };
    if origin.is_newer() {
        return Err(NoSuccessor::Newer);
    }
    let sealed = verified(&origin, &manifest.vault_id, keys, phrases.npub.as_ref());
    // Started anew in place of `from`, itself or a vault it was made from
    // (the field goes on into the origin of a re-creation): `from` is no
    // ancestor of it, and the device stays where it is.
    if let (true, Some(replaced)) = (sealed, origin.replaced.as_ref()) {
        if replaced.vault_id == from && !origin.ancestors().iter().any(|id| id == from) {
            return Err(NoSuccessor::Anew(replaced.clone()));
        }
    }
    if origin.kind != origin::kind::MOVED || !sealed {
        return Err(NoSuccessor::Unsealed(
            "the origin of the vault the storage points to is not sealed by the secret of the account",
        ));
    }
    if !origin.ancestors().iter().any(|a| a == from) {
        return Err(NoSuccessor::NotFrom);
    }
    let sealed_by = origin.seal.as_ref().map_or(0, |s| s.generation);
    Ok((Successor { vmk, ancestors: origin.ancestors().to_vec(), moves: origin.moves }, sealed_by))
}

/// The relays answer now that this device holds the secret of
/// `generation` (third review, C1); another secret is
/// [`words::NEEDS_CONFIRM`], no answer [`words::RELAYS_UNREACHABLE`].
async fn fresh_for(sources: &Sources<'_>, generation: u32) -> Result<(), CloudError> {
    let Some(pq) = sources.pq else {
        return Err(word(words::NEEDS_CONFIRM, "the messenger keeps no secret of the account here"));
    };
    // The record of this device has not come back from the relays as its
    // key: the account has not settled on its secret, and nothing is
    // wrapped or sealed with it (round 2 of pq/enable, 4) — of two
    // devices that made a secret each, one yields.
    if !pq.settled().await.unwrap_or(false) {
        return Err(word(
            words::RELAYS_UNREACHABLE,
            "the record of the secret of this device has not come back from the relays yet",
        ));
    }
    // A fresh answer heard in this run of the app for the very key this
    // device holds is not asked again (fourth review, C1 cost); every
    // change of the secret or the standing forgets it (`watch`).
    let held = match pq.held().await {
        Ok(PqHeld::Secret(carried)) if carried.generation == generation => Some(fresh_mark(&carried)),
        _ => None,
    };
    if held.is_some() && settings::get_json::<FreshMark>(sources.db, FRESH_KEY).await == held {
        return Ok(());
    }
    match pq.fresh().await {
        Ok(Some(PqHeld::Secret(carried))) if carried.generation == generation => {
            let _ = settings::set_json(sources.db, FRESH_KEY, &fresh_mark(&carried)).await;
            // The relays answer again: the silence noted for the remedy
            // is over (thirteenth review, B).
            if settings::get(sources.db, SILENT_KEY).await.is_some() {
                let _ = settings::delete(sources.db, SILENT_KEY).await;
            }
            Ok(())
        }
        Ok(Some(_)) => Err(word(
            words::NEEDS_CONFIRM,
            "the relays name another secret of the account than the one that sealed the vault",
        )),
        Ok(None) | Err(_) => Err(word(
            words::RELAYS_UNREACHABLE,
            "the relays did not answer which secret the account has now",
        )),
    }
}

/// A fresh answer of the relays heard in this run of the app: the run, the
/// generation, the sha256 of the key of the secret they named.
const FRESH_KEY: &str = "cloud_pq_fresh";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FreshMark {
    run: String,
    generation: u32,
    key_sha256: String,
}

/// This run of the app: a new word at every start.
fn this_run() -> &'static str {
    static RUN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RUN.get_or_init(|| veydan_sync::random_hex(8))
}

fn fresh_mark(carried: &PqCarried) -> FreshMark {
    FreshMark {
        run: this_run().to_string(),
        generation: carried.generation,
        key_sha256: sha256_hex(&rk::vault_key(&carried.secret)[..]),
    }
}

/// Forgets the fresh answer of this run: the secret or the standing changed.
pub(crate) async fn forget_fresh(db: &Pool<Sqlite>) {
    for key in [FRESH_KEY, SILENT_KEY] {
        if settings::get(db, key).await.is_some() {
            let _ = settings::delete(db, key).await;
        }
    }
}

/// The relays did not answer the question of the remedy: this run, this
/// generation, when. Asked again an hour later, or once the standing
/// changes (thirteenth review, B).
const SILENT_KEY: &str = "cloud_pq_silent";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Silent {
    run: String,
    generation: u32,
    at: u64,
}

/// [`is_holder_now`] for the remedy of the status: relays that did not
/// answer within the hour are not asked again by every look, which waits
/// for them under the lane of the vault (thirteenth review, B).
async fn holder_unless_silent(sources: &Sources<'_>, generation: u32) -> bool {
    let now = now();
    let silent = settings::get_json::<Silent>(sources.db, SILENT_KEY).await;
    if silent.is_some_and(|s| s.run == this_run() && s.generation == generation && now < s.at.saturating_add(3600)) {
        return false;
    }
    match fresh_for(sources, generation).await {
        Ok(()) => {
            if settings::get(sources.db, SILENT_KEY).await.is_some() {
                let _ = settings::delete(sources.db, SILENT_KEY).await;
            }
            true
        }
        Err(e) => {
            if e.code == words::RELAYS_UNREACHABLE {
                let mark = Silent { run: this_run().to_string(), generation, at: now };
                let _ = settings::set_json(sources.db, SILENT_KEY, &mark).await;
            }
            false
        }
    }
}

// ── The seal of the origin ──────────────────────────────────────────────────

/// Whether the origin is sealed by a secret of the account this device
/// has the key of.
pub(crate) fn verified(origin: &Origin, vault_id: &str, keys: &VaultKeys, npub: Option<&[u8; 32]>) -> bool {
    sealed_by(origin, vault_id, keys, npub).is_some()
}

/// The key of this device the seal of the origin checks under. A
/// generation names no one key: two devices that made a secret each have
/// two under one, and the device that took the one that stands keeps its
/// own among the earlier — so every key of the generation of the seal is
/// tried, the one held now first (round 2 of pq/enable, 5).
fn sealed_by<'a>(origin: &Origin, vault_id: &str, keys: &'a VaultKeys, npub: Option<&[u8; 32]>) -> Option<&'a VaultKey> {
    let (Some(seal), Some(npub)) = (&origin.seal, npub) else {
        return None;
    };
    // A seal of a generation below the floor of a leak is no seal (C1).
    if keys.leak_before.is_some_and(|floor| seal.generation < floor) {
        return None;
    }
    let (Ok(claim), Some(mac)) = (origin.claim(vault_id), crate::social::unhex32(&seal.mac)) else {
        return None;
    };
    keys.current
        .iter()
        .chain(keys.earlier.iter())
        .filter(|k| k.generation == seal.generation)
        .find(|key| rk::vault_origin_sealed(&key.key, npub, seal.generation, &claim, &mac))
}

/// What names a key of the passphrase v2 in what this device keeps of a
/// look: never the key.
fn key_mark(key: &VaultKey) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"veydan vault key mark");
    hasher.update(&key.key[..]);
    crate::nip98::hex(&hasher.finalize()[..8])
}

/// Seals the origin as it stands with the key of the holder.
pub(crate) fn seal(origin: &mut Origin, vault_id: &str, key: &VaultKey, npub: &[u8; 32]) -> Result<(), CloudError> {
    let claim = origin.claim(vault_id).map_err(crypto)?;
    let mac = rk::vault_origin_seal(&key.key, npub, key.generation, &claim);
    origin.seal = Some(Seal { generation: key.generation, mac: crate::nip98::hex(&mac) });
    Ok(())
}

/// What this device accepted of the origin of the vault it is bound to,
/// under a seal it checked or made: the vault cannot be told otherwise to
/// this device later, and a way round its passphrase the device once read
/// is put back if it goes (an older origin, genuine and sealed, put in
/// place of the newer one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Accepted {
    vault_id: String,
    kind: String,
    ancestors: Vec<String>,
    moves: u32,
    exposed: Vec<origin::Exposed>,
    /// The lowest generation of the secret the device saw the vault under.
    lived: u32,
    /// The revision of the origin accepted (third review, C2).
    #[serde(default)]
    revision: u32,
    /// The vault this one — or a vault it was made from — was started
    /// anew in place of (`anew`, 14.13), as the origin said beside its
    /// seal: of the line of this device, and put back into an origin that
    /// lost it.
    #[serde(default)]
    replaced: Option<origin::Replaced>,
}

impl Accepted {
    /// The same kind, ancestors and counter.
    fn same_line(&self, origin: &Origin) -> bool {
        self.kind == origin.kind && self.ancestors == origin.ancestors() && self.moves == origin.moves
    }

    /// The origin says what the device accepted: the same kind, ancestors
    /// and counter, a revision not below the one accepted, and every word
    /// accepted (third review, C2) — a genuine origin of before, put back
    /// in place of a newer one, does not stand.
    fn says_as(&self, origin: &Origin) -> bool {
        self.same_line(origin)
            && origin.revision >= self.revision
            && self.exposed.iter().all(|w| origin.exposed.iter().any(|e| e.why == w.why))
    }
}

/// The vaults before the vault of this device, as the origin it accepted
/// under a seal names them (none without one).
pub(crate) async fn accepted_ancestors(db: &Pool<Sqlite>) -> Vec<String> {
    settings::get_json::<Accepted>(db, ACCEPTED_KEY).await.map(|a| a.ancestors).unwrap_or_default()
}

/// The vault the origin this device accepted names as started anew over
/// (`anew`, 14.13): the vault of the device, or one before it in its
/// line, stands in its place.
pub(crate) async fn accepted_replaced(db: &Pool<Sqlite>) -> Option<String> {
    settings::get_json::<Accepted>(db, ACCEPTED_KEY).await.and_then(|a| a.replaced).map(|r| r.vault_id)
}

/// Whether the origin this device accepted of the vault `vault_id` names
/// `ancestor` among the vaults before it; none when it accepted none of
/// that vault (not looked at yet since it came to it).
pub(crate) async fn accepted_names(db: &Pool<Sqlite>, vault_id: &str, ancestor: &str) -> Option<bool> {
    settings::get_json::<Accepted>(db, ACCEPTED_KEY)
        .await
        .filter(|a| a.vault_id == vault_id)
        .map(|a| a.ancestors.iter().any(|a| a == ancestor))
}

/// The vaults the vault `vault_id`, open in `engine`, was carried over
/// from and how many times it was made anew, as its origin says under a
/// seal this device checks or that says what the device accepted before:
/// what a vault made anew from it names after it (14.3). A vault without
/// an origin, or `born` or `rewrapped`, was never made anew. An origin
/// that says `moved` and stands for nothing is refused: a successor of it
/// would name ancestors nobody vouched for.
pub(crate) async fn lineage(
    db: &Pool<Sqlite>,
    engine: &Engine,
    keys: &VaultKeys,
    npub: Option<&[u8; 32]>,
) -> Result<(Vec<String>, u32), CloudError> {
    let vault_id = engine.vault_id();
    let accepted: Option<Accepted> = settings::get_json::<Accepted>(db, ACCEPTED_KEY)
        .await
        .filter(|a| a.vault_id == vault_id);
    // What this device accepted under a seal, or knows of its moves, stands
    // over what the object says now: an origin taken away or put back as
    // `born` does not make the next vault forget the ones before (third
    // review, minors).
    if let Some(accepted) = accepted.as_ref().filter(|a| a.kind == origin::kind::MOVED) {
        return Ok((accepted.ancestors.clone(), accepted.moves));
    }
    let origin = engine.read_origin().await.map_err(storage_error)?;
    let Some(origin) = origin.filter(|o| o.kind == origin::kind::MOVED) else {
        if config::load_past(db).await.moves.get(vault_id).is_some_and(|m| *m > 0) {
            return Err(word(
                exposed::ORIGIN_UNVERIFIED,
                "the vault was made anew and its origin no longer says from what",
            ));
        }
        return Ok((Vec::new(), 0));
    };
    let stands = match &accepted {
        Some(accepted) => accepted.says_as(&origin),
        None => verified(&origin, vault_id, keys, npub),
    };
    if !stands {
        return Err(word(
            exposed::ORIGIN_UNVERIFIED,
            "the vault says it was made anew, and no secret of the account this device has vouches for it",
        ));
    }
    Ok((origin.ancestors().to_vec(), origin.moves))
}

async fn forget_unverified(db: &Pool<Sqlite>) {
    if settings::get(db, UNVERIFIED_KEY).await.is_some() {
        let _ = settings::delete(db, UNVERIFIED_KEY).await;
    }
}

/// The mark of the vault `bound` this device is bound to, if it still
/// stands (fifth review, B). A mark of another vault, or with no binding,
/// is hidden and kept: a join writes it before its binding, and a look
/// meanwhile must not wipe it (sixth review, 1); a leave and a move wipe
/// it (`join::leave`, `join::move_to_successor`). A secret this device
/// holds now was gained after the join — the mark is only made on a
/// device that held none. Gaining it is no word about the vault (sixth
/// review, 2): the mark goes only when the manifest in `storage` already
/// opens by v2 of what the device holds (a holder wrapped it). Otherwise
/// the mark stands refused [`words::DOWNGRADED`] until the person's
/// `accept_v1` — a secret turned on here too: nothing tells it apart from
/// one confirmed with no question between (seventh review, F3).
async fn standing_mark(
    sources: &Sources<'_>,
    bound: Option<&str>,
    storage: Option<&dyn Storage>,
) -> Option<Unverified> {
    let mut mark = settings::get_json::<Unverified>(sources.db, UNVERIFIED_KEY).await?;
    if bound != Some(mark.vault_id.as_str()) {
        return None;
    }
    if let Ok(PqHeld::Secret(held)) = held_of(sources).await {
        let wrapped = match storage {
            Some(storage) => opens_by_v2(sources, storage, &mark.vault_id, held.generation).await,
            None => false,
        };
        if wrapped {
            forget_unverified(sources.db).await;
            return None;
        }
        if mark.refused.as_deref() != Some(words::DOWNGRADED) {
            mark.refused = Some(words::DOWNGRADED.to_string());
            let _ = settings::set_json(sources.db, UNVERIFIED_KEY, &mark).await;
        }
    }
    Some(mark)
}

/// The last answer of [`opens_by_v2`]: the manifest by its sha256 and the
/// generation of the secret held then (seventh review, F7).
const PROBE_KEY: &str = "cloud_vault_pq_probe";

/// The last ask of the relays by [`check_bound`] for a marked device:
/// `<vault id> <unix seconds>` (seventh review, F10).
pub(crate) const PQ_ASKED_KEY: &str = "cloud_vault_pq_asked";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Probed {
    manifest_sha256: String,
    generation: u32,
    opens: bool,
}

/// Whether the manifest at the top of `storage` is of the vault `vault_id`
/// and opens by v2 of a secret this device holds: a holder wrapped it.
/// The answer is remembered for the manifest and the generation of the
/// secret held: the probe is a derivation of a second, and a marked
/// device looks at every cycle (seventh review, F7).
async fn opens_by_v2(sources: &Sources<'_>, storage: &dyn Storage, vault_id: &str, generation: u32) -> bool {
    let Ok(Probe::Vault(manifest)) = Engine::probe(storage).await else {
        return false;
    };
    if manifest.vault_id != vault_id {
        return false;
    }
    let sha: String = manifest_sha256(&manifest).iter().map(|b| format!("{b:02x}")).collect();
    if let Some(probed) = settings::get_json::<Probed>(sources.db, PROBE_KEY).await {
        if probed.manifest_sha256 == sha && probed.generation == generation {
            return probed.opens;
        }
    }
    let Ok(keys) = keys_of(sources).await else { return false };
    let Ok(phrases) = Phrases::of(sources.signer, &keys).await else { return false };
    let (tries, _) = candidates(&phrases, &keys, vault_id, false);
    let opens = open_any(&manifest, tries).await.is_ok();
    let probed = Probed { manifest_sha256: sha, generation, opens };
    let _ = settings::set_json(sources.db, PROBE_KEY, &probed).await;
    opens
}

/// Before a cycle of the vault `vault_id` this device is bound to
/// (`CloudCredentials::check_bound`): a vault joined under the passphrase
/// of before while the relays were silent is asked about again (fourth
/// review, C3). «No record»: the mark goes, the cycle goes on. A record:
/// the cycle neither reads nor writes the vault from now on —
/// [`words::DOWNGRADED`] for a holder, [`words::NEEDS_CONFIRM`] otherwise —
/// until the person's word (`accept_v1` of this manifest). Silence: the
/// cycle goes on, still marked. Any other vault: nothing is asked. Only
/// with `ask` (the cycle) are the relays asked; every other reader goes by
/// what is kept (sixth review, 3). `storage`: where the vault lives.
pub async fn check_bound(
    sources: &Sources<'_>,
    vault_id: &str,
    storage: Option<&dyn Storage>,
    ask: bool,
) -> CmdResult<()> {
    let db = sources.db;
    let Some(mut mark) = standing_mark(sources, Some(vault_id), storage).await else {
        return Ok(());
    };
    let refusal = match (held_of(sources).await, &mark.refused) {
        (Ok(PqHeld::Unconfirmed { .. }), _) => Some(words::NEEDS_CONFIRM.to_string()),
        (_, Some(word)) => Some(word.clone()),
        (_, None) if !ask => None,
        // Silent relays are asked again once an hour, not at every cycle
        // (seventh review, F10).
        (_, None) if asked_within_hour(db, vault_id).await => None,
        (_, None) => match sources.pq {
            None => None,
            Some(pq) => {
                let heard = pq.fresh().await;
                // `Ok(None)` — no relay answered, a device offline included
                // — is silence and waits for the hour too (ninth review, G).
                if heard.is_ok() {
                    note_asked(db, vault_id).await;
                }
                match heard {
                    Ok(Some(PqHeld::None)) => {
                        forget_unverified(db).await;
                        return Ok(());
                    }
                    // The relays name a secret this device holds: gained
                    // here since the join (fifth review, B), judged as any
                    // secret gained (sixth review, 2).
                    Ok(Some(PqHeld::Secret(_))) => match standing_mark(sources, Some(vault_id), storage).await {
                        None => return Ok(()),
                        Some(judged) => {
                            mark = judged;
                            mark.refused.clone()
                        }
                    },
                    Ok(Some(PqHeld::Unconfirmed { .. })) => Some(words::NEEDS_CONFIRM.to_string()),
                    Ok(None) | Err(_) => None,
                }
            }
        },
    };
    let Some(refused) = refusal else { return Ok(()) };
    if mark.refused.as_deref() != Some(refused.as_str()) {
        mark.refused = Some(refused.clone());
        settings::set_json(db, UNVERIFIED_KEY, &mark).await.map_err(crypto).map_err(app_error)?;
    }
    Err(app_error(word(
        &refused,
        "the account has a key record and this device joined the vault under the passphrase of before while the relays were silent: join it again only if it is yours",
    )))
}

/// Whether [`check_bound`] asked the relays about the vault `vault_id`
/// within the last hour: an ask they answered, or one they were silent
/// to ([`note_asked`]).
async fn asked_within_hour(db: &Pool<Sqlite>, vault_id: &str) -> bool {
    const HOUR: u64 = 3600;
    let now = now();
    let last = settings::get(db, PQ_ASKED_KEY).await.and_then(|v| {
        let (id, at) = v.split_once(' ')?;
        (id == vault_id).then(|| at.parse::<u64>().ok()).flatten()
    });
    last.is_some_and(|at| now < at.saturating_add(HOUR))
}

/// The relays were asked about the vault `vault_id` now and answered, or
/// were silent to the end. A question that failed before any of them
/// heard it is no ask of the hour (eighth review, 10).
async fn note_asked(db: &Pool<Sqlite>, vault_id: &str) {
    let _ = settings::set(db, PQ_ASKED_KEY, &format!("{vault_id} {}", now())).await;
}

/// Whether this device keeps a mark of the vault `vault_id`: what the
/// module reads before it needs the messenger (sixth review, 4).
pub async fn is_marked(db: &Pool<Sqlite>, vault_id: &str) -> bool {
    settings::get_json::<Unverified>(db, UNVERIFIED_KEY).await.is_some_and(|m| m.vault_id == vault_id)
}

async fn forget_refusal(db: &Pool<Sqlite>) {
    for key in [REFUSED_KEY, REFUSED_MANIFEST_KEY] {
        if settings::get(db, key).await.is_some() {
            let _ = settings::delete(db, key).await;
        }
    }
}

/// The sha256 of a manifest as this device reads it: its vault id, the
/// parameters of its passphrase and the wrapped key. What the person's
/// word to join a vault under the passphrase of before names (third
/// review, minors).
pub fn manifest_sha256(manifest: &Manifest) -> [u8; 32] {
    let bytes = serde_json::to_vec(manifest).unwrap_or_default();
    Sha256::digest(&bytes).into()
}

/// A vault this device made under the passphrase v2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Made {
    vault_id: String,
    generation: u32,
    at: u64,
}

/// What makes the manifest of a new vault of the identity (14.4):
///
/// - the device holds the secret: a vault under the passphrase v2 of its
///   generation, whose origin will say `born` ([`settle`]);
/// - a record of the account is known and the secret is not here:
///   refused with [`words::NEEDS_CONFIRM`] — a vault under the passphrase
///   of before must not appear for an account that has the protection;
/// - neither, after the relays were asked once (their silence is «no
///   record» here, never a refusal): the manifest of before.
///
/// A holder asks the relays first (seventh review, S11): a record of
/// another generation, or one it does not hold, refuses with
/// [`words::NEEDS_CONFIRM`]; their silence with
/// [`words::RELAYS_UNREACHABLE`], and the making waits — a vault under a
/// generation the account no longer has would open for nobody.
pub async fn new_vault(sources: &Sources<'_>) -> CmdResult<VaultMaker> {
    let held = match held_of(sources).await.map_err(app_error)? {
        PqHeld::None => match sources.pq {
            Some(pq) => pq.look().await.unwrap_or(PqHeld::None),
            None => PqHeld::None,
        },
        known => known,
    };
    let generation = match held {
        PqHeld::Unconfirmed { .. } => return Err(app_error(needs_confirm())),
        PqHeld::Secret(carried) => Some(carried.generation),
        PqHeld::None => None,
    };
    let Some(generation) = generation else {
        let phrases = Phrases::of(sources.signer, &VaultKeys::default()).await.map_err(app_error)?;
        let passphrase = phrases.v1();
        return Ok(Box::new(move || Manifest::create(&passphrase)));
    };
    if let Some(pq) = sources.pq {
        match pq.fresh().await {
            Ok(Some(PqHeld::Secret(now))) if now.generation == generation => {}
            Ok(Some(_)) => return Err(app_error(needs_confirm())),
            Ok(None) | Err(_) => {
                return Err(app_error(word(
                    words::RELAYS_UNREACHABLE,
                    "the relays did not answer which secret the account has: the vault is made once they do",
                )))
            }
        }
    }
    let keys = keys_of(sources).await.map_err(app_error)?;
    let key = keys
        .current
        .as_ref()
        .filter(|k| k.generation == generation)
        .ok_or_else(|| app_error(needs_confirm()))?;
    let phrases = Phrases::of(sources.signer, &keys).await.map_err(app_error)?;
    let vault_id = Manifest::new_vault_id();
    let passphrase = phrases
        .v2(key, &vault_id)
        .ok_or_else(|| app_error(crypto("no passphrase for the id of a new vault")))?;
    // Remembered before the vault exists: the origin is written once the
    // device is bound to this very id, whatever came between.
    let made = Made { vault_id: vault_id.clone(), generation, at: now() };
    settings::set_json(sources.db, MADE_KEY, &made).await?;
    Ok(Box::new(move || Manifest::create_with_id(&vault_id, &passphrase)))
}

/// What trying the passphrases on a manifest found, kept by the sha256 of
/// the manifest: a try is a key derivation of a second, and the manifest
/// changes only when it is wrapped again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Facts {
    vault_id: String,
    manifest_sha256: String,
    /// The generation of the secret the device held when it tried, 0
    /// without one.
    generation: u32,
    by: By,
    /// A passphrase opened the manifest and the key under it is not the
    /// one this device is bound with.
    another_key: bool,
    /// The key the device held then ([`key_mark`]); empty for none. A
    /// generation names no one key: the secret of a device may be
    /// replaced by another of the same generation, and what the keys of
    /// before did not open is tried again.
    #[serde(default)]
    key: String,
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::nip98::hex(&Sha256::digest(bytes))
}

/// Tries the passphrases of this device on the manifest of its vault,
/// unless the same manifest was tried with the same secret before.
async fn tried(
    db: &Pool<Sqlite>,
    phrases: &Phrases,
    keys: &VaultKeys,
    manifest: &Manifest,
    bytes: &[u8],
    vmk: &Vmk,
    v1: bool,
) -> Result<Facts, CloudError> {
    let generation = keys.current.as_ref().map_or(0, |k| k.generation);
    let key = keys.current.as_ref().map(key_mark).unwrap_or_default();
    let sha256 = sha256_hex(bytes);
    let kept: Option<Facts> = settings::get_json(db, FACTS_KEY).await;
    if let Some(kept) = kept {
        if kept.vault_id == manifest.vault_id
            && kept.manifest_sha256 == sha256
            && kept.generation == generation
            && kept.key == key
        {
            return Ok(kept);
        }
    }
    let (tries, what) = candidates(phrases, keys, &manifest.vault_id, v1);
    let (by, another_key) = match open_any(manifest, tries).await {
        Ok((at, opened)) => (what[at], opened.0 != vmk.0),
        Err(SyncError::WrongPassphrase) => (By::None, false),
        Err(e) => return Err(crypto(e)),
    };
    let facts = Facts {
        vault_id: manifest.vault_id.clone(),
        manifest_sha256: sha256,
        generation,
        by,
        another_key,
        key,
    };
    settings::set_json(db, FACTS_KEY, &facts).await.map_err(crypto)?;
    Ok(facts)
}

/// What this device knows to go round the passphrase of a vault.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ExposedHere {
    vault_id: String,
    why: Vec<String>,
}

/// The ways round the passphrase of the vault `vault_id` this device
/// noted ([`note_exposed`]).
pub async fn exposed_of(db: &Pool<Sqlite>, vault_id: &str) -> Vec<String> {
    settings::get_json::<ExposedHere>(db, EXPOSED_KEY)
        .await
        .filter(|e| e.vault_id == vault_id)
        .map(|e| e.why)
        .unwrap_or_default()
}

/// Notes that the key of the vault `vault_id` is within reach by the way
/// `why`, round its passphrase (the escrow written under a Recovery Key
/// whose shares are out, 14.5). Kept on the device; [`settle`] writes it
/// into the origin of the vault, where every device reads it, and it is
/// never taken back while the vault is the same. Best effort.
pub async fn note_exposed(db: &Pool<Sqlite>, vault_id: &str, why: &str) {
    let mut known = exposed_of(db, vault_id).await;
    if known.iter().any(|w| w == why) {
        return;
    }
    known.push(why.to_string());
    let kept = ExposedHere { vault_id: vault_id.to_string(), why: known };
    if settings::set_json(db, EXPOSED_KEY, &kept).await.is_ok() {
        changed().notify_one();
    }
}

/// What [`note_shares`] keeps: of which words, and whether their shares
/// are, or may be, out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SharesOut {
    address: String,
    out: bool,
}

/// Notes whether shares of the twelve words at `address`, those in force
/// on this device, that may rebuild them are, or may be, out
/// ([`crate::escrow::shares_reach`]: some went, or may have gone, not
/// hybrid; a set all hybrid is not «out» here, №12 of the review of
/// 2026-12-12): the escrow after its look and its write, a reissue and a
/// restore tell it, and the status reads it for its remedy (eleventh
/// review, 2; twelfth review, 1, 2). Best effort.
pub async fn note_shares(db: &Pool<Sqlite>, address: &str, out: bool) {
    note_words(db, Some(address)).await;
    let kept = SharesOut { address: address.to_string(), out };
    if settings::get_json::<SharesOut>(db, SHARES_KEY).await.as_ref() != Some(&kept)
        && settings::set_json(db, SHARES_KEY, &kept).await.is_ok()
    {
        changed().notify_one();
    }
}

/// Notes the address of the twelve words in force on this device, none
/// without words: what [`note_shares`] kept of other words is not read
/// (a reissue elsewhere, a restore by other words, another identity;
/// twelfth review, 2). [`settle_app`] tells it from the box at each look.
pub async fn note_words(db: &Pool<Sqlite>, address: Option<&str>) {
    let changed_now = match address {
        Some(address) if settings::get(db, WORDS_KEY).await.as_deref() != Some(address) => {
            settings::set(db, WORDS_KEY, address).await.is_ok()
        }
        None if settings::get(db, WORDS_KEY).await.is_some() => settings::delete(db, WORDS_KEY).await.is_ok(),
        _ => false,
    };
    // What was read of the escrow of other words says nothing of these.
    forget_overwritten(db, address).await;
    // Another look reads the box again: one that read it just before a
    // reissue saved the new words wrote the old address (thirteenth
    // review, C).
    if changed_now {
        changed().notify_one();
    }
}

/// Whether the account has trusted people, as the account the box keeps
/// says (`recovery.configured` of `GET /account`, kept by every refresh of
/// it): the remedy offers no re-creation before the words are issued anew
/// while it does (fifteenth review, L1-1). `None`: not known, what was
/// noted stays.
pub(crate) async fn note_trusted(db: &Pool<Sqlite>, trusted: Option<bool>) {
    if let Some(trusted) = trusted {
        let word = if trusted { "1" } else { "0" };
        if settings::get(db, TRUSTED_KEY).await.as_deref() != Some(word) {
            let _ = settings::set(db, TRUSTED_KEY, word).await;
        }
    }
}

/// Notes whether trusted people are set up on this device
/// ([`TRUSTED_HERE_KEY`]), as its box keeps their set (a stale one too:
/// it holds the shares of the words back as well,
/// [`crate::escrow::shares_of`]). A box that does not read now leaves what
/// was noted.
pub(crate) async fn note_trusted_here(db: &Pool<Sqlite>, boxed: &dyn veydan_shell::seams::LockBox) {
    let Ok(set) = crate::social::load(boxed).await else {
        return;
    };
    let word = if set.is_some() { "1" } else { "0" };
    if settings::get(db, TRUSTED_HERE_KEY).await.as_deref() != Some(word) {
        let _ = settings::set(db, TRUSTED_HERE_KEY, word).await;
    }
}

/// What was noted of the trusted people is of another account (the box
/// keeps the account of the identity before until the server answers),
/// and so are the four steps begun for them.
async fn forget_trusted(db: &Pool<Sqlite>) {
    for key in [TRUSTED_KEY, TRUSTED_HERE_KEY, STEPS_KEY] {
        if settings::get(db, key).await.is_some() {
            let _ = settings::delete(db, key).await;
        }
    }
}

/// The identity of the device is another account than the one this device
/// kept its facts of (the key was deleted and another one entered on the
/// same data file; the binding of sync and these settings outlive it):
/// what was noted of the account before goes — whether it has trusted
/// people, the silence of its relays, the flag of a re-creation met on
/// another device (it was of the storage of that account). A device
/// without an identity keeps them: the same key may come back
/// (internal/pq-plan.md §11, row 116). Asked at every look of the vault
/// and before a start or a cancel of a re-creation.
pub(crate) async fn forget_other_account(db: &Pool<Sqlite>, signer: &dyn Signer) {
    let Ok(npub) = signer.pubkey().await else {
        return;
    };
    let kept = settings::get(db, ACCOUNT_KEY).await;
    if kept.as_deref() == Some(npub.as_str()) {
        return;
    }
    if kept.is_some() {
        forget_trusted(db).await;
        if settings::get(db, SILENT_KEY).await.is_some() {
            let _ = settings::delete(db, SILENT_KEY).await;
        }
        crate::recreate::forget_elsewhere(db).await;
        crate::anew::forget_account(db).await;
        forget_overwritten(db, None).await;
        forget_over(db).await;
    }
    let _ = settings::set(db, ACCOUNT_KEY, &npub).await;
    // What the screens hold was said of the account before (ST-1).
    if kept.is_some() {
        tell();
    }
}

/// Another account takes this device (`delete::forget_other_account`,
/// platform-spec 9.9, D5): what was noted here of the account before goes
/// at once, without waiting for a look — everything
/// [`forget_other_account`] forgets, what was noted of its twelve words
/// and of the escrow under them ([`forget_shares`], [`note_escrow`],
/// [`note_escrow_secret`]), and the account the facts were kept for, so
/// that the next look notes the account of now from nothing.
pub(crate) async fn forget_account_before(db: &Pool<Sqlite>) {
    forget_shares(db).await;
    for key in [ESCROW_AT_KEY, ESCROW_PQ_KEY, ACCOUNT_KEY] {
        if settings::get(db, key).await.is_some() {
            let _ = settings::delete(db, key).await;
        }
    }
    crate::recreate::forget_elsewhere(db).await;
    crate::anew::forget_account(db).await;
    forget_overwritten(db, None).await;
    forget_over(db).await;
    changed().notify_one();
}

/// How many times the module put an identity in place on this device
/// ([`signer_changed`]).
static SIGNER_CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn signer_woken() -> &'static tokio::sync::Notify {
    static WOKEN: tokio::sync::Notify = tokio::sync::Notify::const_new();
    &WOKEN
}

/// The identity of this device was put in place by the module itself — a
/// restore by the twelve words, a device link: the messenger's word of a
/// change (`PqAccount::changes`) is not said on these roads, so the module
/// wakes its own watchers: the vault is looked at and the course of a
/// re-creation asked whose it is, at once and not within the hour
/// (internal/pq-plan.md §11, row 116). A reset of the lock, which drops
/// the identity too, wakes them by the events of the lock.
pub(crate) fn signer_changed() {
    SIGNER_CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    signer_woken().notify_one();
}

/// How many times [`signer_changed`] was said in this run.
pub fn signer_changes() -> u64 {
    SIGNER_CHANGES.load(std::sync::atomic::Ordering::SeqCst)
}

/// The words in force on this device, as its box keeps them, noted for the
/// remedy ([`note_words`]); and, while nothing is noted of their shares,
/// what the box tells of them ([`crate::escrow::shares_reach`]; words of a
/// build before the count of the shares are taken as shared). Only an
/// escrow written or looked at, a reissue or a restore noted the shares:
/// a device updated since had words and no note, and the status of a vault
/// exposed to the shares offered nothing at all (row 230 of §11 of
/// internal/pq-plan.md). Words of the box that the escrow state says were
/// replaced on another device (`replaced_at` of the state of these very
/// words) are not in force: [`REPLACED_KEY`] names them, and neither the
/// remedy here nor the card of this device says anything of their shares
/// (QA of rc.3, 2026-12-11). A box that does not read now leaves what was
/// noted.
pub(crate) async fn note_words_of(db: &Pool<Sqlite>, boxed: &dyn veydan_shell::seams::LockBox) {
    match crate::escrow::load_rk(boxed).await {
        Ok(Some(rk)) => {
            let Ok(address) = crate::escrow::address_of_key(&rk) else {
                return;
            };
            let Ok(state) = crate::escrow::load_state(boxed).await else {
                return;
            };
            let replaced = state.is_some_and(|s| s.address == address && s.replaced_at.is_some());
            note_replaced(db, replaced.then_some(address.as_str())).await;
            note_words(db, Some(&address)).await;
            if shares_out(db).await.is_none() {
                if let Ok(out) = crate::escrow::shares_reach(boxed, &address).await {
                    note_shares(db, &address, out).await;
                }
            }
        }
        Ok(None) => {
            note_replaced(db, None).await;
            note_words(db, None).await
        }
        Err(_) => {}
    }
}

/// Notes the words of the box replaced on another device ([`REPLACED_KEY`]),
/// none when they are not.
async fn note_replaced(db: &Pool<Sqlite>, address: Option<&str>) {
    match address {
        Some(address) if settings::get(db, REPLACED_KEY).await.as_deref() != Some(address) => {
            let _ = settings::set(db, REPLACED_KEY, address).await;
        }
        None if settings::get(db, REPLACED_KEY).await.is_some() => {
            let _ = settings::delete(db, REPLACED_KEY).await;
        }
        _ => {}
    }
}

/// What [`note_shares`] kept of the words in force here: none on a device
/// that keeps no twelve words, or when it kept nothing of these.
pub(crate) async fn shares_out(db: &Pool<Sqlite>) -> Option<bool> {
    let words = settings::get(db, WORDS_KEY).await?;
    // Words replaced on another device: not in force, nothing known.
    if settings::get(db, REPLACED_KEY).await.as_deref() == Some(words.as_str()) {
        return None;
    }
    settings::get_json::<SharesOut>(db, SHARES_KEY).await.filter(|s| s.address == words).map(|s| s.out)
}

/// Forgets what [`note_shares`] and [`note_words`] kept: the account is
/// let go on this device (twelfth review, 2). The silence of the relays
/// heard for it goes too: an account made next here is asked at once
/// (fourteenth review, 4).
pub async fn forget_shares(db: &Pool<Sqlite>) {
    for key in [SHARES_KEY, WORDS_KEY, REPLACED_KEY, SILENT_KEY, TRUSTED_KEY, TRUSTED_HERE_KEY, STEPS_KEY] {
        if settings::get(db, key).await.is_some() {
            let _ = settings::delete(db, key).await;
        }
    }
    // Nor does the card of this device say anything of them any more.
    veydan_sync_host::devices::note_words_shared(db, None).await;
}

/// The escrow this device wrote names the vault `vault_id` (fourth review,
/// finding 5): the next look puts the time in the origin of that vault,
/// beside the seal, where the deletion of the vault before a re-creation
/// reads it. The first time for a vault is kept.
pub async fn note_escrow(db: &Pool<Sqlite>, vault_id: &str) {
    let kept: Option<(String, u64)> = settings::get_json(db, ESCROW_AT_KEY).await;
    if kept.as_ref().is_some_and(|(id, _)| id == vault_id) {
        return;
    }
    if settings::set_json(db, ESCROW_AT_KEY, &(vault_id.to_string(), now())).await.is_ok() {
        changed().notify_one();
    }
}

/// The escrow of the twelve words this device wrote, or found as it
/// would write it, names the vault `vault_id` and carries the secret of
/// `generation` (0: none) whose key is `mark` ([`PqAccount::key_mark`];
/// none where the messenger gives none): a copy of that secret outside
/// this device, which the wrap of the vault under it waits for
/// ([`copy_exists`]).
pub async fn note_escrow_secret(db: &Pool<Sqlite>, vault_id: &str, generation: u32, mark: Option<String>) {
    let now = (vault_id.to_string(), generation, mark);
    let kept: Option<(String, u32, Option<String>)> = settings::get_json(db, ESCROW_PQ_KEY).await;
    if kept.as_ref() == Some(&now) {
        return;
    }
    if settings::set_json(db, ESCROW_PQ_KEY, &now).await.is_ok() {
        changed().notify_one();
    }
}

/// What [`note_escrow_secret`] kept: the vault, the generation, the key.
#[cfg(test)]
pub(crate) async fn escrow_secret_noted(db: &Pool<Sqlite>) -> Option<(String, u32, Option<String>)> {
    settings::get_json(db, ESCROW_PQ_KEY).await
}

/// Whether a copy of the secret of `generation` lives outside this device
/// (round 2 of pq/enable, 3): the escrow of the twelve words that names
/// this vault carries it ([`note_escrow_secret`]); a key backup issued
/// here carried it ([`PqAccount::backup_generation`]); or another device
/// of this vault says in its card that it holds it (platform-spec 9.8;
/// the list the last cycle of sync read). That this device holds the
/// secret is no copy: until one exists, losing this device loses the
/// secret, and a vault wrapped under it with it.
///
/// A generation names no one secret (two devices may have made one each
/// at the same moment, and one of the two yields): the escrow and the
/// card of a device tell which key their secret gives
/// ([`PqAccount::key_mark`], `held_fp` of the card), and a copy under the
/// generation of this device counts when that key is the key of this
/// device. Where either side cannot tell — a card of a build before
/// `held_fp`, a messenger that gives no mark — the generation alone
/// decides, as before. The key backup is told by its generation alone:
/// the messenger drops that mark when the secret of the device is
/// replaced by another of the same generation.
///
/// The card of another device counts while that device is there to be
/// asked (round 4 of pq/enable, D2): never the card of a device that was
/// forgotten, and only a card written within [`CARD_COPY_SECS`] — by its
/// own date (`card_at`; a device that lives writes its card again every
/// 20 hours) or by the date the storage gives the last thing the device
/// wrote (`last_write_at`). The card of a phone that was lost a year ago
/// says for good that it holds the secret, and is no copy of it. Neither
/// date counts when it is ahead of the clock of this device by more than
/// [`CARD_AHEAD_SECS`] (round 5 of pq/enable, R5-4): a card dated a year
/// ahead — the clock of the phone was wrong, or the card was made up —
/// would be «written lately» until that year came.
async fn copy_exists(sources: &Sources<'_>, vault_id: &str, generation: u32) -> bool {
    let mine = match sources.pq {
        Some(pq) => match pq.held().await {
            Ok(PqHeld::Secret(carried)) if carried.generation == generation => pq.key_mark(&carried).await.ok().flatten(),
            _ => None,
        },
        None => None,
    };
    let of_this_secret = |carried: u64, mark: Option<&str>| {
        carried > u64::from(generation)
            || (carried == u64::from(generation)
                && match (mark, mine.as_deref()) {
                    (Some(theirs), Some(mine)) => theirs == mine,
                    _ => true,
                })
    };
    let escrow: Option<(String, u32, Option<String>)> = settings::get_json(sources.db, ESCROW_PQ_KEY).await;
    if escrow.is_some_and(|(vault, carried, mark)| vault == vault_id && of_this_secret(u64::from(carried), mark.as_deref())) {
        return true;
    }
    if let Some(pq) = sources.pq {
        if pq.backup_generation().await.ok().flatten().is_some_and(|carried| carried >= generation) {
            return true;
        }
    }
    // `sync_devices`: what `veydan_sync_host::devices::refresh` keeps.
    let devices: Vec<serde_json::Value> = settings::get_json(sources.db, "sync_devices").await.unwrap_or_default();
    let now = now();
    let since = now.saturating_sub(CARD_COPY_SECS);
    let ahead = now.saturating_add(CARD_AHEAD_SECS);
    devices.iter().any(|d| {
        let flag = |name: &str| d[name].as_bool().unwrap_or(false);
        // A date ahead of the clock says nothing of when: left out, and
        // the other date, if there is one, decides.
        let written = ["card_at", "last_write_at"]
            .iter()
            .filter_map(|name| d[*name].as_u64())
            .filter(|at| *at <= ahead)
            .max();
        !flag("own")
            && !flag("former_own")
            && !flag("carried")
            && !flag("forgotten")
            && written.is_some_and(|at| at >= since)
            && d["generation"].as_u64().is_some_and(|held| of_this_secret(held, d["held_fp"].as_str()))
    })
}

/// How long the card of another device counts as a copy of the secret it
/// says it holds ([`copy_exists`]): 30 days since it, or anything of that
/// device, was written.
const CARD_COPY_SECS: u64 = 30 * 24 * 3600;

/// How far ahead of the clock of this device the date of a card, or of
/// what its device last wrote, may stand and still be a date
/// ([`copy_exists`]): the clocks of two devices differ by minutes, not
/// more.
const CARD_AHEAD_SECS: u64 = 10 * 60;

/// [`note_exposed`] by the look itself: nothing is woken.
async fn remember_exposed(db: &Pool<Sqlite>, vault_id: &str, why: &str) {
    let mut known = exposed_of(db, vault_id).await;
    if !known.iter().any(|w| w == why) {
        known.push(why.to_string());
        let kept = ExposedHere { vault_id: vault_id.to_string(), why: known };
        let _ = settings::set_json(db, EXPOSED_KEY, &kept).await;
    }
}

/// Wakes [`watch`] after [`note_exposed`].
fn changed() -> &'static tokio::sync::Notify {
    static CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();
    &CHANGED
}

/// The screens hear the status of the vault here whenever a look ends and
/// while a re-creation goes on ([`known_status`]): the card follows the
/// looks the module makes by itself — a cycle that moved the device, the
/// pass of the course, the hour — and the count of the carry, without a
/// look of its own each time (QA 2026-12-10, R4-2, R4-4).
pub const EVENT_VAULT: &str = "cloud://vault";

/// How long [`watch`] gathers the news before it tells them: the carry
/// wakes it with every object it writes.
const TELL_PAUSE: Duration = Duration::from_secs(1);

/// Wakes [`watch`] to tell the screens what is known now ([`EVENT_VAULT`]).
fn told() -> &'static tokio::sync::Notify {
    static TOLD: tokio::sync::Notify = tokio::sync::Notify::const_new();
    &TOLD
}

/// A look ended, or the course went on: the screens are told.
pub(crate) fn tell() {
    told().notify_one();
}

/// The answer of `cloud_vault_status` (14.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultStatus {
    /// Where sync is bound: `none`, `cloud` (Veydan Cloud), `own`.
    pub storage: String,
    /// `none`; `own`; of Veydan Cloud: `v1` (the manifest opens with the
    /// passphrase of the nsec alone), `rewrapped` (no longer, but the key
    /// of the vault once lay under it), `v2`, `unknown` (the device could
    /// not open it).
    pub vault: String,
    /// The device has the key of the vault that lives in the storage.
    pub opens: bool,
    /// Why not: `needs_confirm`, `other_secret`, `newer`, `unreachable`,
    /// `downgraded` (a join refused: the vault opens only with the
    /// passphrase of before although the account has a key record),
    /// `moved` (the vault was made anew: the device goes to it at its next
    /// sync), `rolled_back` (the storage points to a vault behind this
    /// device, and the device stays where it is), `started_anew` (the
    /// storage points to a vault started anew in place of the vault of
    /// this device, 14.13: the device stays, and `anew` says when).
    pub why_not: Option<String>,
    /// The one answer: the vault is closed against whoever computes the
    /// nsec later. Never for a storage of the user's own, which a
    /// passphrase typed by a person protects.
    pub closed: bool,
    /// Why it is not: words of [`exposed`].
    pub exposed: Vec<String>,
    /// The generation of the secret the manifest is wrapped under; 0 for
    /// a vault that never was under one, or when the device cannot tell.
    pub generation: u32,
    /// When the vault was made or wrapped again, unix seconds; 0 unknown.
    pub since: u64,
    /// The re-creation this device runs, or the word that another device
    /// runs one (`elsewhere`); none without either (14.6).
    #[serde(rename = "move", default)]
    pub course: Option<crate::recreate::MoveStatus>,
    /// The vault before a re-creation is still on the server (step 8).
    #[serde(default)]
    pub old_left: bool,
    /// The server counts a vault in a catalogue (`layout` ≥ 2 in the last
    /// answer of `cloud_usage`): a re-creation may start.
    #[serde(default)]
    pub server_ready: bool,
    /// With `downgraded`: the sha256 of the manifest refused, in hex — the
    /// word `accept_v1` of `sync_join_vault` once the person said it is
    /// theirs (third review, minors).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_manifest: Option<String>,
    /// Joined under the passphrase of before while the relays were silent:
    /// whether the account has a key record is not known yet (fourth
    /// review, C3, 14.2).
    #[serde(default)]
    pub pq_unverified: bool,
    /// The warning of the sync settings, a word of [`warning`]: the
    /// account is protected (this device holds its secret or is to be
    /// confirmed) and the vault this device is bound to is not closed; a
    /// device to be confirmed warns of `vault_v1` alone. None for a device
    /// bound to nothing, beside `why_not`, and for a storage of the user's
    /// own with no other way to its key.
    #[serde(default)]
    pub warning: Option<String>,
    /// What lifts the warning, a word of [`remedy`]; none when nothing
    /// this device can do does (a storage of the user's own is never made
    /// anew).
    #[serde(default)]
    pub remedy: Option<String>,
    /// An escrow of the twelve words of the account was read as written
    /// over by a device with the same words that writes the format of
    /// before and names a vault before this one: an app of an older build
    /// that did not move after a re-creation. This device read it, or
    /// another one of the vault did and said so in its origin. Words
    /// restored from such an escrow lead to the vault before, which a
    /// re-creation deletes: the app on that device is to be updated, or
    /// the words issued anew. It stands until the words are issued anew
    /// or the person says the device is updated or gone
    /// (`cloud_vault_old_build_gone`); while it stands the old vault of a
    /// re-creation is not deleted (`move.paused = escrow_behind`).
    #[serde(default)]
    pub escrow_old_build: bool,
    /// Of a closed vault whose origin, vouched for, says `moved`: when it
    /// was carried over (`Origin::at`); 0 otherwise. Told to the messenger
    /// alone ([`VaultNote::moved_at`]), not a word of the screens.
    #[serde(skip)]
    pub moved_at: u64,
    /// This device holds the secret of the account and the manifest still
    /// opens with the passphrase of before (`vault: "v1"`): it is wrapped
    /// under the secret only once a copy of that secret lives outside
    /// this device — the twelve words whose escrow carries it, a key
    /// backup, or another device of the vault that holds it (14.2).
    #[serde(default)]
    pub rewrap_waits_copy: bool,
    /// A vault started anew in place of one nothing opens (14.13): the
    /// start this device made and where it stands, the start another
    /// device made (`stage = elsewhere`), or — on a device bound to
    /// nothing that a join refused with `vault_other_secret` — whether a
    /// start is offered and why not. None when there is nothing to tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anew: Option<crate::anew::AnewStatus>,
    /// Kinds of record this device knows the vault of Veydan Cloud it is
    /// bound to keeps and no part of this app owns, sorted: noted by the
    /// cycles of sync and by a start that read every log
    /// (`veydan_sync_host::state::KINDS_UNKNOWN_KEY`). A re-encryption
    /// started here is refused at once (`vault_types_unknown`), so it is
    /// not offered (`remedy`): it is made in Space on a computer (14.3,
    /// «Кто начинает»). Empty when none is known, which is no word that
    /// there is none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types_unknown: Vec<String>,
    /// The first of four steps not done yet, for trusted people set up on
    /// this device whose set stands in the way of the vault (№12 of the
    /// review of 2026-12-12; the steps are the owner's word of that day):
    /// 1 — turn them off (their set gets the shares of words issued anew
    /// here, and [`remedy::REISSUE_WORDS`] would stand again); 2 — issue
    /// the twelve words anew; 3 — make the vault anew; 4 — set the trusted
    /// people up again. 0: no steps — none begun on this device, done, or
    /// not a vault of Veydan Cloud ([`trusted_step`]).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub trusted_step: u8,
    /// With [`remedy::REISSUE_WORDS_ELSEWHERE`]: nothing but the words
    /// stops a re-creation started here — a vault of Veydan Cloud whose
    /// line the start can tell, no course here or on another device, no
    /// kind of record this app does not own, this device the holder — so
    /// twelve words issued here, where the device that keeps them is gone,
    /// make the vault anew here next (№13 of the review of 2026-12-12).
    /// False otherwise: the screen says which device makes it anew.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reissue_here: bool,
}

fn is_zero(n: &u8) -> bool {
    *n == 0
}

impl VaultStatus {
    fn of(storage: &str, vault: &str) -> VaultStatus {
        VaultStatus {
            storage: storage.into(),
            vault: vault.into(),
            opens: false,
            why_not: None,
            closed: false,
            exposed: Vec::new(),
            generation: 0,
            since: 0,
            course: None,
            old_left: false,
            server_ready: false,
            refused_manifest: None,
            pq_unverified: false,
            warning: None,
            remedy: None,
            escrow_old_build: false,
            moved_at: 0,
            rewrap_waits_copy: false,
            anew: None,
            types_unknown: Vec::new(),
            trusted_step: 0,
            reissue_here: false,
        }
    }

    /// The word of [`Self::warning`] for a device `bound` to this vault,
    /// as it stands. None beside a refusal or a vault the device cannot
    /// tell (`why_not` says it, tenth review, 8). A device to be confirmed
    /// has no key of the passphrase v2 and cannot tell a vault closed: it
    /// warns only of a manifest the passphrase of before opens, which it
    /// proves itself (tenth review, 1).
    fn warning_of(&self, bound: bool, standing: Standing) -> Option<&'static str> {
        if !bound || standing == Standing::Plain || self.closed || self.why_not.is_some() {
            return None;
        }
        if standing == Standing::Unconfirmed {
            return (self.vault == "v1").then_some(warning::VAULT_V1);
        }
        match self.vault.as_str() {
            "v1" => Some(warning::VAULT_V1),
            "rewrapped" => Some(warning::VAULT_REWRAPPED),
            // Nothing exposed: a storage of the user's own is under a
            // passphrase a person typed; a v2 vault not closed is one that
            // a holder the relays do not name yet opens by a key of before,
            // wrapped again by the holder they name at its next look, and
            // nothing the person does lifts it sooner (eleventh review, 4).
            _ if self.exposed.is_empty() => None,
            _ => Some(warning::VAULT_EXPOSED),
        }
    }

    /// The word of [`Self::remedy`] for a status that warns, by what the
    /// start of a re-creation asks (eleventh review, 4): a device to be
    /// confirmed is confirmed first; the twelve words are issued anew
    /// while shares of those in force are, or may be, out — a vault made
    /// anew before that is exposed again at once (14.5; `shares` none: this
    /// device keeps no words and cannot tell: it is told to issue them on
    /// the device that keeps them, and offered nothing here); else
    /// the vault is made anew, on Veydan Cloud, when its line is one the
    /// start can tell (`startable`).
    ///
    /// The shares matter too when the account has trusted people, or this
    /// device knows shares of its words are out, though `exposed` does not
    /// say so yet: the escrow names the vault made anew at once, and the
    /// shares would expose it again — made anew twice (fifteenth review,
    /// L1-1).
    fn remedy_of(&self, standing: Standing, shares: Option<bool>, trusted: bool, startable: bool) -> Option<&'static str> {
        if standing == Standing::Unconfirmed {
            return Some(remedy::CONFIRM_DEVICE);
        }
        if self.exposed.iter().any(|w| w == exposed::ESCROW_SHARES) || trusted || shares == Some(true) {
            match shares {
                Some(true) => return Some(remedy::REISSUE_WORDS),
                // A device without the words cannot tell: new words here
                // would void those the keeper may have just written down,
                // and a vault made anew may be exposed again at once
                // (twelfth review, 3). It says where they are issued, not
                // nothing (row 230 of §11).
                None => return Some(remedy::REISSUE_WORDS_ELSEWHERE),
                Some(false) => {}
            }
        }
        (self.storage == "cloud" && startable).then_some(remedy::RECREATE)
    }

    fn not_open(why: &str) -> VaultStatus {
        VaultStatus { why_not: Some(why.into()), ..VaultStatus::of("cloud", "unknown") }
    }

    /// What the messenger keeps of it for its status (`PqStatus::vault`);
    /// the marks of the chats do not read it (the owner's word,
    /// 2026-12-06), and the sync settings warn by [`Self::warning`]. A
    /// device bound to nothing is told `unknown`: another device of the
    /// account may sync into a vault this one does not see (seventh
    /// review, S4).
    fn note(&self, bound: bool) -> VaultNote {
        let vault = match bound {
            true => self.vault.as_str(),
            false => "unknown",
        };
        VaultNote {
            vault: vault.to_string(),
            closed: bound && self.closed,
            exposed: match bound {
                true => self.exposed.clone(),
                false => Vec::new(),
            },
            bound,
            moved_at: match bound && self.closed {
                true => self.moved_at,
                false => 0,
            },
        }
    }
}

/// The account as this device stands in it, for [`VaultStatus::warning`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// No secret and no record known: the vault of before is the vault of
    /// the account.
    Plain,
    /// The device holds the secret of the account.
    Holds,
    /// The account has a record and this device is to be confirmed.
    Unconfirmed,
}

/// Keeps the answer and tells the messenger.
/// `startable`: the line of the vault is one a re-creation can start from
/// ([`lineage`] would not refuse it); `heard`: whether the relays named
/// this device the holder in this look, when they were asked.
async fn finish(
    sources: &Sources<'_>,
    mut status: VaultStatus,
    bound: bool,
    startable: bool,
    heard: Option<bool>,
) -> Result<VaultStatus, CloudError> {
    crate::recreate::fill(sources.db, &mut status).await;
    crate::anew::fill(sources.db, &mut status, bound).await;
    if bound && status.storage == "cloud" {
        let id = config::load_binding(sources.db).await.map(|b| b.vault_id);
        let mark = settings::get_json::<Unverified>(sources.db, UNVERIFIED_KEY).await;
        status.pq_unverified = mark.is_some_and(|m| Some(&m.vault_id) == id.as_ref() && m.refused.is_none());
        if let Some(id) = id.as_deref() {
            status.types_unknown = veydan_sync_host::state::kinds_unknown(sources.db, id).await;
        }
    }
    let standing = match held_of(sources).await {
        Ok(PqHeld::Secret(_)) => Standing::Holds,
        Ok(PqHeld::Unconfirmed { .. }) => Standing::Unconfirmed,
        _ => Standing::Plain,
    };
    status.warning = status.warning_of(bound, standing).map(str::to_string);
    let shares = shares_out(sources.db).await;
    // What this device knows of the shares of the words in force on it
    // goes into its card, for the devices of the vault that keep none.
    veydan_sync_host::devices::note_words_shared(sources.db, shares).await;
    let trusted = settings::get(sources.db, TRUSTED_KEY).await.as_deref() == Some("1");
    // A device that keeps no words hears of their shares from the card of
    // the device that keeps them (`words_shared`): none out there is what
    // that device would make the vault anew on, trusted people or not
    // ([`VaultStatus::remedy_of`]; it knows its shares best). QA of rc.3,
    // 2026-12-11: the words kept on a phone, a vault with the kinds of the
    // browser that only Space on a computer makes anew, and each sent the
    // person to the other. A card that says «out», or none that says
    // anything: this device cannot tell, as before (twelfth review, 3).
    let shares = match shares {
        None if veydan_sync_host::devices::words_shared_elsewhere(sources.db, now()).await == Some(false) => Some(false),
        shares => shares,
    };
    let mut remedy = status.warning.as_ref().and_then(|_| status.remedy_of(standing, shares, trusted, startable));
    // Words issued on this device, where the device that keeps them is
    // gone, lead to the re-creation here only where nothing else stops its
    // start: the same questions, and the line and the storage that
    // `remedy_of` asks of `recreate` (№13 of the review of 2026-12-12).
    let elsewhere = remedy == Some(remedy::REISSUE_WORDS_ELSEWHERE);
    if remedy == Some(remedy::RECREATE) || elsewhere {
        // The start refuses while a course runs, here or on another device,
        // and on a device the relays do not name the holder now (twelfth
        // review, 4): it is not offered then.
        // A course met elsewhere (`none` with the flag) counts while its
        // catalogue is there: the look clears the flag once none is left
        // (`recreate::recheck_elsewhere`, thirteenth review, A).
        let busy = status.course.as_ref().is_some_and(|m| m.stage != "ended" && m.stage != crate::recreate::DELETED);
        // Nor where the vault keeps kinds no part of this app owns: the start
        // refuses them at once (`types_unknown`, 14.3 «Кто начинает»).
        let foreign = !status.types_unknown.is_empty();
        let line = !elsewhere || (status.storage == "cloud" && startable);
        let offered = line
            && !busy
            && !foreign
            && match (heard, keys_of(sources).await.ok().and_then(|k| k.current.map(|key| key.generation))) {
                (Some(heard), _) => heard,
                (None, Some(generation)) => holder_unless_silent(sources, generation).await,
                (None, None) => false,
            };
        if elsewhere {
            status.reissue_here = offered;
        } else if !offered {
            remedy = None;
        }
    }
    status.remedy = remedy.map(str::to_string);
    status.trusted_step = trusted_step(sources.db, &status).await;
    status.escrow_old_build = status.storage == "cloud" && escrow_old_build(sources.db).await;
    // `moved_at` is not kept (the messenger's alone): not a change.
    let kept = settings::get_json::<VaultStatus>(sources.db, STATUS_KEY).await;
    if kept.is_none_or(|kept| VaultStatus { moved_at: status.moved_at, ..kept } != status) {
        let _ = settings::set_json(sources.db, STATUS_KEY, &status).await;
    }
    let under = MadeUnder::now(sources.db).await;
    if settings::get_json::<MadeUnder>(sources.db, STATUS_OF_KEY).await.as_ref() != Some(&under) {
        let _ = settings::set_json(sources.db, STATUS_OF_KEY, &under).await;
    }
    tell();
    if let Some(pq) = sources.pq {
        if let Err(e) = pq.vault_noted(&status.note(bound)).await {
            eprintln!("cloud: the messenger was not told of the sync vault: {e}");
        }
    }
    Ok(status)
}

/// The first of the four steps of [`VaultStatus::trusted_step`] not done
/// yet, by the status of this look and what this device noted. They begin
/// where the remedy is to issue the words anew and trusted people are set
/// up on this device: their set would get the shares of the new words, and
/// the same remedy would stand again — the circle of №12 of the review of
/// 2026-12-12. They end once trusted people are set up here again beside a
/// closed vault (whose shares, if they leave classically, expose it again
/// and begin the steps anew: that is the truth). Only for a vault of
/// Veydan Cloud: a storage of the user's own is never made anew. Step 3
/// stands while the start waits for what the status names (kinds of
/// record this app does not own, the holder) and while the course runs,
/// until this device is in the vault made anew.
async fn trusted_step(db: &Pool<Sqlite>, status: &VaultStatus) -> u8 {
    if status.storage != "cloud" {
        return 0;
    }
    let here = settings::get(db, TRUSTED_HERE_KEY).await.as_deref() == Some("1");
    let remedy = status.remedy.as_deref();
    let begun = settings::get(db, STEPS_KEY).await.is_some();
    if remedy == Some(remedy::REISSUE_WORDS) && here {
        if !begun {
            let _ = settings::set(db, STEPS_KEY, "1").await;
        }
        return 1;
    }
    if !begun {
        return 0;
    }
    if status.closed {
        if here {
            let _ = settings::delete(db, STEPS_KEY).await;
            return 0;
        }
        return 4;
    }
    let runs = status.course.as_ref().is_some_and(|m| m.stage != "ended" && m.stage != crate::recreate::DELETED);
    match remedy {
        Some(remedy::REISSUE_WORDS) => 2,
        Some(remedy::RECREATE) => 3,
        None if status.warning.is_some() || runs => 3,
        _ => 0,
    }
}

/// The answer of the last [`settle`], when there was one.
pub async fn kept_status(db: &Pool<Sqlite>) -> Option<VaultStatus> {
    settings::get_json(db, STATUS_KEY).await
}

/// The binding of sync and the account an answer was made under: one made
/// under another says nothing of now (QA 2026-12-10 iOS, ST-1, ST-2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct MadeUnder {
    /// The vault this device was bound to; none: bound to nothing.
    binding: Option<String>,
    /// The account noted by the last look ([`forget_other_account`]).
    account: Option<String>,
}

impl MadeUnder {
    async fn now(db: &Pool<Sqlite>) -> MadeUnder {
        MadeUnder { binding: config::load_binding(db).await.map(|b| b.vault_id), account: settings::get(db, ACCOUNT_KEY).await }
    }
}

/// What is said of a vault while its first look under a new binding or a
/// new account runs: where it is, and that what closes it is not known
/// yet — not the refusal of a join the person has just said is theirs
/// (ST-2), nor what a vault of another account said (ST-1).
async fn looking(db: &Pool<Sqlite>) -> VaultStatus {
    match (config::load_binding(db).await.is_some(), config::on_cloud(db).await) {
        (false, _) => VaultStatus::of("none", "none"),
        (true, true) => VaultStatus { opens: true, ..VaultStatus::of("cloud", "unknown") },
        (true, false) => VaultStatus { opens: true, ..VaultStatus::of("own", "own") },
    }
}

/// What is known without a look: the answer of the last one, with the
/// course of a re-creation read now from the data file (`move`, `old_left`,
/// `server_ready`). A course that runs here or elsewhere offers no start,
/// as [`finish`] says. An answer made under another binding or another
/// account is not given: [`looking`] until the look of now ends (ST-1,
/// ST-2). None before the first look.
pub async fn known_status(db: &Pool<Sqlite>) -> Option<VaultStatus> {
    let mut status = kept_status(db).await?;
    if let Some(made) = settings::get_json::<MadeUnder>(db, STATUS_OF_KEY).await {
        if made != MadeUnder::now(db).await {
            status = looking(db).await;
        }
    }
    crate::recreate::fill(db, &mut status).await;
    let busy = status.course.as_ref().is_some_and(|m| m.stage != "ended" && m.stage != crate::recreate::DELETED);
    if busy && status.remedy.as_deref() == Some(remedy::RECREATE) {
        status.remedy = None;
    }
    if busy {
        status.reissue_here = false;
    }
    Some(status)
}

/// Whether the key of the vault this device is bound to may travel in a
/// blob sealed by NIP-44 alone (a device link to an app that shows no
/// one-time key, 14.5): a vault of the user's own storage, as before; a
/// vault of Veydan Cloud only while its manifest opens with the passphrase
/// of the nsec alone, as far as the last [`settle`] found.
pub async fn opens_by_nsec(db: &Pool<Sqlite>) -> bool {
    if !config::on_cloud(db).await {
        return true;
    }
    let bound = config::load_binding(db).await.map(|b| b.vault_id);
    let facts: Option<Facts> = settings::get_json(db, FACTS_KEY).await;
    match (bound, facts) {
        (Some(bound), Some(facts)) => facts.vault_id == bound && facts.by == By::V1,
        _ => false,
    }
}

/// Looks at the vault this device is bound to and brings it to the rule
/// (14.2, 14.6); the answer is kept and told to the messenger. `open`
/// gives the storage of the config, from its root, and is called only when
/// the storage is needed.
///
/// A device that holds no secret and knows no record of the account reads
/// the manifest and tries the passphrase of before on it once per
/// manifest: a vault that opens with it is the vault of before, and
/// nothing more is asked or written; one that does not is looked at as on
/// a device to be confirmed. A device to be confirmed reads and never
/// wraps or seals. A holder:
///
/// - writes the origin `born` of a vault it made;
/// - wraps the manifest again under the passphrase v2 of its generation
///   when the manifest does not open with it — a vault of before (its
///   origin says `rewrapped` from then on), a secret made anew by a reset,
///   a device confirmed after the wrap changed — after the relays
///   answered now that it is the holder ([`PqAccount::fresh`]), and with a
///   key proven to be the vault's: the manifest unwraps to it, or the
///   origin opens with it. A second secret under the same generation is
///   not the holder's once the relays answer, and leaves the manifest;
/// - seals the origin with the key of its secret, and seals it again when
///   the generation changed (under the same rule as a wrap) or a way round
///   the passphrase is to be added — only an origin it vouches for: one
///   whose seal it checked, or that says what this device accepted before
///   ([`Accepted`]). A seal of a later generation than its own is left.
///
/// Every device with the key adds what it knows to go round the
/// passphrase to an origin that exists ([`note_exposed`]): a holder under
/// the seal, the others beside it.
pub async fn settle(
    sources: &Sources<'_>,
    open: impl Fn() -> CmdResult<Box<dyn Storage>>,
) -> Result<VaultStatus, CloudError> {
    let db = sources.db;
    // What was noted under another account says nothing of this one.
    forget_other_account(db, sources.signer).await;
    let on_cloud = config::on_cloud(db).await;
    let Some(binding) = config::load_binding(db).await else {
        // A device that left the vault it met a start in place of has no
        // key of it any more: what it said there goes.
        if on_cloud && crate::anew::moved_away(db, None).await {
            crate::anew::forget_elsewhere(db, open().ok().as_deref()).await;
        }
        let status = match settings::get(db, REFUSED_KEY).await.filter(|_| on_cloud) {
            Some(refused) => VaultStatus {
                refused_manifest: settings::get(db, REFUSED_MANIFEST_KEY).await,
                ..VaultStatus::not_open(refused.strip_prefix("vault_").unwrap_or(&refused))
            },
            None => VaultStatus::of("none", "none"),
        };
        return finish(sources, status, false, true, None).await;
    };
    let id = binding.vault_id.as_str();
    if !on_cloud {
        let noted = exposed_of(db, id).await;
        let status = VaultStatus { opens: true, exposed: noted, ..VaultStatus::of("own", "own") };
        return finish(sources, status, true, true, None).await;
    }
    forget_refusal(db).await;
    // A device that offers the re-encryption looks whether another one
    // runs it now, now and then (`recreate::look_elsewhere`).
    let offered = kept_status(db).await.is_some_and(|kept| kept.remedy.as_deref() == Some(remedy::RECREATE));
    crate::recreate::look_elsewhere(db, offered, || open().ok()).await;
    if crate::recreate::elsewhere_flagged(db).await {
        if let Ok(raw) = open() {
            crate::recreate::recheck_elsewhere(db, raw.as_ref()).await;
        }
    }
    let root = config::load_root(db).await;
    // The last cycle met a vault started anew in place of this one (14.13):
    // said while the root points away from the vault of the binding, and
    // the look writes nothing into that vault, which may lie untouched in
    // its catalogue. Only a root that names the vault of the binding again
    // (the start was taken back) ends it, and the mark of this device goes
    // from its vault then. A root that points to yet another vault (the
    // vault started anew was made anew in its turn) changes nothing here:
    // this device is still bound to the vault that was replaced and still
    // has its key, so its mark stays — a look that took it away let the
    // old vault go on its day; the next cycle reads what the root names.
    // A root that does not answer leaves what was found. The same for a
    // device that met a vault it could not open (`note_closed`), but its
    // status says nothing of a start: it says what a vault the root points
    // away from says. Where its vault lies in a catalogue the look would
    // find it whole there and write its origin or its manifest — a write
    // into a vault that waits for its day keeps it for good — so the look
    // ends here; at the root the manifest is no longer that vault's, and
    // the look ends by that below.
    if let Some(anew) = crate::anew::noted(db, id).await {
        use veydan_sync_host::join::{locate, Place};
        let raw = open().ok();
        let place = match raw.as_deref() {
            Some(raw) => locate(raw, id, &root).await.ok(),
            None => None,
        };
        match place {
            Some(Place::Root | Place::Catalogue(_)) => crate::anew::forget_elsewhere(db, raw.as_deref()).await,
            _ if anew => return finish(sources, VaultStatus::not_open("started_anew"), true, true, None).await,
            _ if !root.is_empty() => {
                let why = match raw.as_deref() {
                    Some(raw) => moved_or_gone(db, raw).await.map_err(storage_error)?,
                    None => "unreachable",
                };
                return finish(sources, VaultStatus::not_open(why), true, true, None).await;
            }
            _ => {}
        }
    }
    // Bound to another vault than the one it met a start in place of (the
    // person moved the device): what it said in the old vault goes.
    if crate::anew::moved_away(db, Some(id)).await {
        crate::anew::forget_elsewhere(db, open().ok().as_deref()).await;
    }
    // A vault in a catalogue the root does not name: the look finds it
    // whole there, whatever the root points to now, and would write its
    // origin or its manifest. Where the root points to a vault made from
    // this one (a re-creation, 14.3) the look goes on as it always did: a
    // device that has not moved yet tells in the old vault what the device
    // that makes it anew reads before that vault goes. Anything else — a
    // vault started anew in the place of this one, a vault this device
    // cannot open, one nobody vouches for, a root that does not tell — is
    // for the cycle to read (it stays and leaves its mark, or moves);
    // until it has, the look writes nothing — a write into a vault that
    // was replaced keeps it for good — and says what a vault at the root
    // says of a root that points on.
    if !root.is_empty() {
        if let Ok(raw) = open() {
            use veydan_sync_host::join::{locate, Place};
            let ours = match locate(raw.as_ref(), id, &root).await {
                Ok(Place::Root | Place::Catalogue(_)) => true,
                Ok(Place::Moved { catalogue, manifest }) => match open().and_then(|there| config::rooted(there, &catalogue)) {
                    Ok(there) => matches!(made_from(sources, there.as_ref(), &manifest, id).await, Ok(MadeFrom::Yes)),
                    Err(_) => false,
                },
                Err(_) => false,
            };
            if !ours {
                let why = moved_or_gone(db, raw.as_ref()).await.map_err(storage_error)?;
                return finish(sources, VaultStatus::not_open(why), true, true, None).await;
            }
        }
    }
    let storage = open().and_then(|storage| config::rooted(storage, &root));
    // A vault joined while the relays were silent and refused since: the
    // look writes nothing into it (fourth review, C3).
    let unverified = standing_mark(sources, Some(id), storage.as_ref().ok().map(|s| s.as_ref())).await;
    if let Some(refused) = unverified.as_ref().and_then(|m| m.refused.clone()) {
        // The manifest read now: the person's word must fit what lies there
        // (seventh review, F6).
        let read_now = match storage.as_ref().ok() {
            Some(storage) => match Engine::probe(storage.as_ref()).await {
                Ok(Probe::Vault(manifest)) => Some(crate::nip98::hex(&manifest_sha256(&manifest))),
                _ => None,
            },
            None => None,
        };
        let status = VaultStatus {
            vault: "v1".into(),
            refused_manifest: read_now.or(unverified.map(|m| m.manifest_sha256)),
            ..VaultStatus::not_open(refused.strip_prefix("vault_").unwrap_or(&refused))
        };
        return finish(sources, status, true, true, None).await;
    }
    let held = held_of(sources).await?;
    let (holds, no_record) = (matches!(held, PqHeld::Secret(_)), matches!(held, PqHeld::None));
    drop(held);
    let keys = match no_record {
        true => VaultKeys::default(),
        false => keys_of(sources).await?,
    };
    let phrases = Phrases::of(sources.signer, &keys).await?;
    let vmk = Vmk::from_base64(&binding.vmk_b64)
        .map_err(|_| crypto("the key of the sync vault kept on this device is not 32 bytes"))?;
    let device = config::device_id(db).await.map_err(crypto)?;
    let storage = storage.map_err(|e| CloudError::new(VAULT_UNREACHABLE, e.to_string()))?;
    let engine = Engine::with_key(storage, &vmk, id, &device);

    // The manifest where the vault of the binding lives is of this vault,
    // or the device stands before something it does not write into.
    let (manifest, bytes) = match engine.manifest().await {
        Ok(found) => found,
        Err(SyncError::VaultMismatch) | Err(SyncError::NoVault) => {
            // Taken by its id (the twelve words, a link) in a catalogue the
            // device did not know of: it remembers the catalogue and looks
            // again, as its cycle would.
            if root.is_empty() {
                if let Ok(raw) = open() {
                    let place = veydan_sync_host::join::locate(raw.as_ref(), id, "").await;
                    if let Ok(veydan_sync_host::join::Place::Catalogue(catalogue)) = place {
                        config::save_root(db, &catalogue).await.map_err(|e| CloudError::new(code::STORAGE, e.to_string()))?;
                        return Box::pin(settle(sources, open)).await;
                    }
                }
            }
            let why = match open() {
                // Whether the root points on was not answered: nothing is
                // told of the vault by this look.
                Ok(raw) => moved_or_gone(db, raw.as_ref()).await.map_err(storage_error)?,
                Err(_) => "unreachable",
            };
            return finish(sources, VaultStatus::not_open(why), true, true, None).await;
        }
        Err(e) => return Err(storage_error(e)),
    };
    // A vault in a catalogue never lay under the passphrase of before.
    let mut facts = tried(db, &phrases, &keys, &manifest, &bytes, &vmk, root.is_empty()).await?;
    if facts.another_key {
        return finish(sources, VaultStatus::not_open("unreachable"), true, true, None).await;
    }
    if no_record && facts.by == By::V1 {
        // No secret, no record, and the manifest opens as before: the
        // vault of before, and nothing more is asked.
        let status = VaultStatus {
            opens: true,
            exposed: vec![exposed::PASSPHRASE_V1.to_string()],
            ..VaultStatus::of("cloud", "v1")
        };
        return finish(sources, status, true, true, None).await;
    }
    let mut origin = match engine.read_origin().await {
        Ok(origin) => origin,
        // `Disk`: the signer of the request could not read its key
        // (`sync::sync_error`) — nothing was asked, nothing is known.
        Err(e @ (SyncError::Storage(_) | SyncError::Auth(_) | SyncError::Disk(_))) => return Err(storage_error(e)),
        // An origin the key of this device does not open: not its vault.
        Err(_) => return finish(sources, VaultStatus::not_open("unreachable"), true, true, None).await,
    };
    if origin.as_ref().is_some_and(Origin::is_newer) {
        return finish(sources, VaultStatus::not_open("newer"), true, true, None).await;
    }

    let npub = phrases.npub;
    let accepted: Option<Accepted> =
        settings::get_json::<Accepted>(db, ACCEPTED_KEY).await.filter(|a| a.vault_id == id);
    // What the origin says stands for this device: it says what the
    // device accepted before, or, the first time, its seal checks.
    let vouched = |origin: &Origin| match &accepted {
        Some(accepted) => accepted.says_as(origin),
        None => verified(origin, id, &keys, npub.as_ref()),
    };
    let mut stands = origin.as_ref().is_some_and(vouched);
    // The lowest generation the vault is known to have lived under: what
    // the device accepted, what the origin says under its seal (C1).
    let read_generation = origin.as_ref().map(|o| o.generation);
    let read_lived = origin.as_ref().filter(|_| stands).map(|o| o.lived);
    let lived = [accepted.as_ref().map(|a| a.lived), read_generation, read_lived]
        .into_iter()
        .flatten()
        .filter(|g| *g > 0)
        .min();
    if let (Some(leak), Some(lived)) = (keys.leak_before, lived) {
        if lived < leak {
            remember_exposed(db, id, exposed::PQ_RESET).await;
        }
    }
    let noted = exposed_of(db, id).await;
    let at = now();
    // Every way round the passphrase this device knows of: what the origin
    // says under and beside its seal, what the device accepted, what it
    // noted itself.
    let mut words: Vec<origin::Exposed> = Vec::new();
    let of_origin = origin.iter().flat_map(|o| o.exposed.iter().chain(o.noted.iter()).cloned());
    let of_device = noted.iter().map(|why| origin::Exposed { why: why.clone(), at });
    for word in of_origin.chain(accepted.iter().flat_map(|a| a.exposed.iter().cloned())).chain(of_device) {
        if !words.iter().any(|w| w.why == word.why) {
            words.push(word);
        }
    }

    // What the relays answered of the holder in this look, for the remedy
    // (thirteenth review, B).
    let mut heard: Option<bool> = None;
    // The wrap under the secret waits for a copy of it ([`copy_exists`]).
    let mut waits_copy = false;
    if let (true, Some(key), Some(npub)) = (holds, keys.current.as_ref(), npub.as_ref()) {
        let made: Option<Made> = settings::get_json(db, MADE_KEY).await;
        let made = made.filter(|m| m.vault_id == id);
        // The key of this device is the vault's: a passphrase unwrapped
        // the manifest to it, or it opened the origin.
        let proven = facts.by != By::None || origin.is_some();
        // The relays are asked at most once, and only for a wrap or a
        // seal of another generation.
        let mut fresh: Option<bool> = None;
        // What the origin is to say when it is not to stay as it is.
        let mut next: Option<Origin> = None;
        let mut passphrase = None;
        if facts.by == By::V2 {
            // The vault this device made: its key never lay under the
            // passphrase of before.
            if let Some(made) = made.as_ref().filter(|_| !(stands && origin.as_ref().is_some_and(|o| o.kind == origin::kind::BORN))) {
                next = Some(Origin::new(origin::kind::BORN, made.at, key.generation));
            }
        } else if proven {
            fresh = Some(is_holder_now(sources, key.generation).await);
            // The manifest leaves the passphrase of the nsec alone only
            // once a copy of the secret lives outside this device (round 2
            // of pq/enable, 3): an account that has no twelve words yet
            // and one device would lose its whole vault with that device,
            // seconds after the protection turned on by itself.
            waits_copy = fresh == Some(true) && facts.by == By::V1 && !copy_exists(sources, id, key.generation).await;
            if fresh == Some(true) && !waits_copy {
                passphrase = phrases.v2(key, id);
                if passphrase.is_some() && facts.by == By::V1 {
                    // A manifest the passphrase of before no longer opens
                    // always has an origin that says so.
                    next = Some(Origin::new(origin::kind::REWRAPPED, at, key.generation));
                }
            }
        }
        // A genuine origin of before, sealed and of the line accepted, put in
        // place of a newer one (C2): it does not stand, and a holder seals
        // it again with every word and a revision above both.
        let behind = accepted.as_ref().zip(origin.as_ref()).is_some_and(|(a, o)| {
            !stands && a.same_line(o) && verified(o, id, &keys, Some(npub))
        });
        if next.is_none() && (stands || behind) {
            if let Some(known) = origin.as_ref() {
                // Sealed by the very key held now: a seal of another key
                // of this generation (the secret this device made before
                // it took the one that stands) is made again.
                let sealed_here = known.seal.as_ref().is_some_and(|s| s.generation == key.generation)
                    && sealed_by(known, id, &keys, Some(npub)).is_some_and(|by| by.key[..] == key.key[..]);
                let ahead = known.seal.as_ref().is_some_and(|s| s.generation > key.generation);
                let wrapped_here = facts.by == By::V2 || passphrase.is_some();
                let lacks = words.iter().any(|w| !known.exposed.iter().any(|e| e.why == w.why));
                let stale = !sealed_here || (wrapped_here && known.generation != key.generation);
                if !ahead && (stale || lacks || behind || !known.noted.is_empty()) {
                    // Words are added under a seal of this generation at
                    // once; a seal of another one is made by who the
                    // relays say is the holder now.
                    if !sealed_here && fresh.is_none() {
                        fresh = Some(is_holder_now(sources, key.generation).await);
                    }
                    // Under another generation, only a line this device
                    // accepted itself on a fresh answer is carried (C1 b).
                    if sealed_here || (fresh == Some(true) && accepted.is_some()) {
                        next = Some(known.clone());
                    }
                }
            }
        }
        // The origin is gone while this device accepted one of this vault:
        // the holder the relays name now writes it again from what it
        // accepted, under its seal, with every word (third review, minors):
        // what the origin said is not lost with the object. One that is
        // there and nobody vouches for is left, and said (`origin_unverified`).
        let wrapped_here = facts.by == By::V2 || passphrase.is_some();
        if let (None, None, true, Some(known)) = (&next, &origin, wrapped_here, accepted.as_ref()) {
            if fresh.is_none() {
                fresh = Some(is_holder_now(sources, key.generation).await);
            }
            if fresh == Some(true) {
                let mut again = Origin::new(&known.kind, at, key.generation);
                if let Some(nearest) = known.ancestors.first() {
                    again.from = Some(origin::From {
                        vault_id: nearest.clone(),
                        ancestors: known.ancestors.clone(),
                        ..origin::From::default()
                    });
                }
                again.moves = known.moves;
                again.replaced = known.replaced.clone();
                if known.lived > 0 {
                    again.lived = known.lived.min(again.lived);
                }
                next = Some(again);
            }
        }
        if let Some(mut sealed) = next {
            if facts.by == By::V2 || passphrase.is_some() {
                sealed.generation = key.generation;
            }
            // Each new seal is one more than any this device saw, and the
            // lowest generation lived under is never raised (C1, C2).
            let seen = [origin.as_ref().map(|o| o.revision), accepted.as_ref().map(|a| a.revision)];
            if let Some(last) = seen.into_iter().flatten().max() {
                sealed.revision = sealed.revision.max(last + 1);
            }
            sealed.lived = [Some(sealed.lived), lived, Some(sealed.generation)]
                .into_iter()
                .flatten()
                .filter(|g| *g > 0)
                .min()
                .unwrap_or(0);
            for word in &words {
                sealed.expose(&word.why, word.at);
            }
            sealed.noted.clear();
            seal(&mut sealed, id, key, npub)?;
            // The origin first: the manifest never opens with a passphrase
            // its origin does not know of.
            engine.write_origin(&sealed).await.map_err(storage_error)?;
            origin = Some(sealed);
            stands = true;
            if made.is_some() {
                let _ = settings::delete(db, MADE_KEY).await;
            }
        }
        if let Some(passphrase) = passphrase {
            engine.rewrap_manifest(&vmk, &passphrase).await.map_err(storage_error)?;
            let (manifest, bytes) = engine.manifest().await.map_err(storage_error)?;
            facts = Facts {
                vault_id: manifest.vault_id,
                manifest_sha256: sha256_hex(&bytes),
                generation: key.generation,
                by: By::V2,
                another_key: false,
                key: key_mark(key),
            };
            settings::set_json(db, FACTS_KEY, &facts).await.map_err(crypto)?;
        }
        heard = fresh;
    }

    // What this device knows and the origin does not say yet goes beside
    // the seal, where a holder reads it and takes it under the seal; the
    // time of an escrow that names this vault too (fourth review, 5).
    if let Some(known) = origin.as_mut() {
        let escrow: Option<(String, u64)> = settings::get_json(db, ESCROW_AT_KEY).await;
        let mut added = match escrow.filter(|(vault, _)| vault == id) {
            Some((_, at)) if known.escrow.is_none_or(|was| was < at) => {
                known.escrow = Some(at);
                true
            }
            _ => false,
        };
        for why in &noted {
            if !known.exposed.iter().any(|e| e.why == *why) {
                added |= known.note(why, at);
            }
        }
        // The vault it was started anew in place of, which this device
        // read there before: an origin written again without it (by a
        // build that does not know the field) gets it back, with the
        // manifest of the root of before.
        if let (true, None, Some(replaced)) = (stands, &known.replaced, accepted.as_ref().and_then(|a| a.replaced.as_ref())) {
            known.replaced = Some(replaced.clone());
            added = true;
        }
        // An escrow read as written over by an older build is told there
        // too: the creator of a re-creation reads it before the vault
        // before goes (row 133 of §11).
        added |= settle_over(db, id, known).await;
        if added {
            engine.write_origin(known).await.map_err(storage_error)?;
        }
    }
    over_settled(db, id, origin.as_ref()).await;
    // The first acceptance of an origin stands on a fresh answer of the
    // relays that the secret of its seal is the secret of the account now
    // (C1 a): what a device that missed a reset reads under the leaked key
    // is never kept, and it looks again once it is confirmed.
    let first_fresh = match (stands, accepted.is_none(), origin.as_ref().and_then(|o| o.seal.as_ref())) {
        (true, true, Some(seal)) => is_holder_now(sources, seal.generation).await,
        (true, true, None) => false,
        _ => true,
    };
    if let (true, true, Some(known)) = (stands, first_fresh, origin.as_ref()) {
        let mut kept = accepted.as_ref().map(|a| a.exposed.clone()).unwrap_or_default();
        for word in &known.exposed {
            if !kept.iter().any(|w| w.why == word.why) {
                kept.push(word.clone());
            }
        }
        let lived = lived.into_iter().chain((known.generation > 0).then_some(known.generation)).min().unwrap_or(0);
        let now_accepted = Accepted {
            vault_id: id.to_string(),
            kind: known.kind.clone(),
            ancestors: known.ancestors().to_vec(),
            moves: known.moves,
            exposed: kept,
            lived,
            revision: known.revision.max(accepted.as_ref().map_or(0, |a| a.revision)),
            replaced: known.replaced.clone().or_else(|| accepted.as_ref().and_then(|a| a.replaced.clone())),
        };
        if accepted.as_ref() != Some(&now_accepted) {
            // The vaults it names before this one have a successor for this
            // device from now on (third review, minors).
            config::note_superseded(db, &now_accepted.ancestors).await.map_err(crypto)?;
            settings::set_json(db, ACCEPTED_KEY, &now_accepted).await.map_err(crypto)?;
        }
    }

    // An origin that does not stand tells nothing: the kind is the one
    // this device accepted, when it accepted one.
    let kind = match (stands, accepted.as_ref()) {
        (false, Some(accepted)) => Some(accepted.kind.as_str()),
        _ => origin.as_ref().map(|o| o.kind.as_str()),
    };
    let (vault, first) = match (facts.by, kind) {
        (By::V1, _) => ("v1", Some(exposed::PASSPHRASE_V1)),
        (_, Some(origin::kind::BORN | origin::kind::MOVED)) => ("v2", None),
        _ => ("rewrapped", Some(exposed::REWRAPPED_ONLY)),
    };
    let mut exposed: Vec<String> = first.into_iter().map(str::to_string).collect();
    for word in &words {
        if !exposed.contains(&word.why) {
            exposed.push(word.why.clone());
        }
    }
    // A vault that opens with the passphrase of before is told by that
    // alone; of any other, what its origin says counts only under a seal.
    if facts.by != By::V1 && !stands {
        exposed.push(exposed::ORIGIN_UNVERIFIED.to_string());
    }
    let status = VaultStatus {
        opens: true,
        // Closed only under the passphrase v2 of the secret held now: a
        // manifest a key of an earlier generation unwraps is open to whoever
        // has that one (third review, minors).
        closed: vault == "v2" && facts.by == By::V2 && exposed.is_empty(),
        exposed,
        generation: origin.as_ref().map_or(0, |o| o.generation),
        since: origin.as_ref().map_or(0, |o| o.at),
        moved_at: match (stands, origin.as_ref()) {
            (true, Some(o)) if o.kind == origin::kind::MOVED => o.at,
            _ => 0,
        },
        rewrap_waits_copy: waits_copy,
        ..VaultStatus::of("cloud", vault)
    };
    // The start of a re-creation reads the line of the vault by `lineage`:
    // a vault made anew whose origin no secret of this device vouches for
    // is refused there, and so is never offered to be made anew here
    // (eleventh review, 4).
    let startable = status.closed
        || !matches!(lineage(db, &engine, &keys, npub.as_ref()).await, Err(e) if e.code == exposed::ORIGIN_UNVERIFIED);
    // Nor while the vault this one was started anew in place of still lies
    // in the storage: the start refuses then (`vault_move_anew_pending`,
    // 14.13) — a re-creation would close the way back to that vault. A
    // vault made from the one started anew closed it already.
    let waits = match origin.as_ref().filter(|o| o.kind != origin::kind::MOVED).and_then(|o| o.replaced.as_ref()) {
        Some(replaced) => match open() {
            Ok(raw) => crate::anew::old_waits(db, &Arc::from(raw), replaced).await,
            Err(_) => true,
        },
        None => false,
    };
    finish(sources, status, true, startable && !waits, heard).await
}

/// The vault of the binding is not where the device knows it: the root
/// points to a vault made anew (`moved`: the device goes there at its next
/// sync; `rolled_back`: it refused to, 14.3), or nothing tells.
async fn moved_or_gone(db: &Pool<Sqlite>, raw: &dyn Storage) -> Result<&'static str, SyncError> {
    Ok(match Engine::probe(raw).await {
        Ok(Probe::Vault(root)) if is_pointer(raw, &root.vault_id).await? => {
            let refused = settings::get(db, "sync_last_error").await;
            match refused.is_some_and(|e| e.contains(config::WORD_ROLLED_BACK)) {
                true => "rolled_back",
                false => "moved",
            }
        }
        _ => "unreachable",
    })
}

/// Whether the relays answer now that this device holds the secret of
/// the account under `generation`: what a wrap of the manifest stands on.
/// A device that missed a reset believes it is the holder until then.
/// The fresh answer of this run is kept and taken, as for a successor
/// ([`fresh_for`], fifth review, K).
pub(crate) async fn is_holder_now(sources: &Sources<'_>, generation: u32) -> bool {
    fresh_for(sources, generation).await.is_ok()
}

/// The vault [`take`] took: the one given, or its successor.
pub struct Took {
    pub engine: Engine,
    pub vault_id: String,
    pub vmk: Vmk,
    /// The vaults before it and how many times it was made anew, when it is
    /// a successor of the one given; empty and 0 for the one given.
    pub ancestors: Vec<String>,
    pub moves: u32,
}

/// The vault a device takes by its id and key (a restore by the twelve
/// words, a device link, 14.4), where it lives: in the root, or in the
/// catalogue the pointer of the root names when that catalogue holds this
/// very vault (it was made anew, and the escrow or the blob already names
/// the new one). A catalogue that holds another vault is the successor of
/// the vault given when it opens with the passphrase v2 of `carried` — the
/// key of the secret the escrow or the link brought, with the signer of its
/// nsec — and its origin, sealed by that very key, names the vault given
/// among its ancestors: it is taken, and the key of the vault given is not
/// needed for it (third review, D1). Without such a key, or under a seal of
/// another one, the device is to be confirmed ([`words::NEEDS_CONFIRM`]);
/// [`words::NEWER`] only when the successor was made by a later build.
/// A storage that answers and holds another vault in its root, not one made
/// anew from the vault given, or none, is `vault_absent`
/// ([`VAULT_ABSENT`]): the vault given is not the account's any more, and
/// the device joins what the storage holds as a fresh sign-in does.
/// No host of Veydan Cloud reached on the way (the network is down, a host
/// does not answer) is [`code::NO_HOST`]: it passes, and the person tries
/// again — not «the storage is out of reach», which offers to go on
/// without it (QA 2026-12-10, F5). Anything else is `vault_unreachable`,
/// as a storage that does not answer.
/// Nothing is written; the device remembers the catalogue at its first
/// look ([`settle`]) or cycle.
pub async fn take(
    storage: Box<dyn Storage>,
    vmk: &Vmk,
    vault_id: &str,
    device: &str,
    carried: Option<(&dyn Signer, &VaultKey)>,
) -> Result<Took, CloudError> {
    let unreachable = unreachable_or_offline;
    // What `join::locate` answers for a root that holds neither the vault
    // nor a pointer to it: the words of the engine, through `AppError`.
    let absent = |e: &AppError| {
        [SyncError::VaultMismatch, SyncError::NoVault].iter().any(|word| e.to_string() == AppError::other(word).to_string())
    };
    let catalogue = match veydan_sync_host::join::locate(storage.as_ref(), vault_id, "").await {
        Ok(veydan_sync_host::join::Place::Root) => String::new(),
        Ok(veydan_sync_host::join::Place::Catalogue(catalogue)) => catalogue,
        Ok(veydan_sync_host::join::Place::Moved { catalogue, manifest }) => {
            let needs_confirm = || {
                word(
                    words::NEEDS_CONFIRM,
                    "the vault was made anew after the one this device was given, and no secret it brought vouches for the new one",
                )
            };
            let Some((signer, key)) = carried else {
                return Err(needs_confirm());
            };
            let keys = VaultKeys {
                current: Some(VaultKey { generation: key.generation, key: key.key.clone() }),
                ..VaultKeys::default()
            };
            let phrases = Phrases::of(signer, &keys).await?;
            let there = config::rooted(storage, &catalogue).map_err(|e| unreachable(e.to_string()))?;
            let found = match open_successor(&keys, &phrases, there.as_ref(), &manifest, vault_id).await {
                Ok((found, _)) => found,
                Err(NoSuccessor::Newer) => return Err(newer_build()),
                Err(NoSuccessor::Unread(e)) => return Err(unreachable(e.to_string())),
                // The vault that was given is not the vault of the account
                // any more, and nothing of it is in the one that is.
                Err(NoSuccessor::Anew(_)) => return Err(started_anew()),
                Err(NoSuccessor::Closed | NoSuccessor::Unsealed(_) | NoSuccessor::NotFrom) => return Err(needs_confirm()),
            };
            let engine = Engine::with_key(there, &found.vmk, &manifest.vault_id, device);
            engine.verify_manifest().await.map_err(|e| unreachable(e.to_string()))?;
            return Ok(Took {
                engine,
                vault_id: manifest.vault_id,
                vmk: found.vmk,
                ancestors: found.ancestors,
                moves: found.moves,
            });
        }
        Err(e) if absent(&e) => return Err(CloudError::new(VAULT_ABSENT, e.to_string())),
        Err(e) => return Err(unreachable(e.to_string())),
    };
    let storage = config::rooted(storage, &catalogue).map_err(|e| unreachable(e.to_string()))?;
    let engine = Engine::with_key(storage, vmk, vault_id, device);
    engine.verify_manifest().await.map_err(|e| unreachable(e.to_string()))?;
    Ok(Took { engine, vault_id: vault_id.to_string(), vmk: vmk.clone(), ancestors: Vec::new(), moves: 0 })
}

/// The failure `e` of the storage of Veydan Cloud while a vault is taken:
/// [`code::NO_HOST`] when no host answered on the way
/// ([`veydan_sync::storage_cloud::NO_HOST_ANSWERED`]), else
/// [`VAULT_UNREACHABLE`]. The message of the first is the person's to
/// read as «Veydan Cloud cannot be reached now», never the addresses.
pub(crate) fn unreachable_or_offline(e: String) -> CloudError {
    if e.contains(veydan_sync::storage_cloud::NO_HOST_ANSWERED) {
        return CloudError::new(code::NO_HOST, e);
    }
    CloudError::new(VAULT_UNREACHABLE, e)
}

// ── In the app ──────────────────────────────────────────────────────────────

/// One [`settle`] at a time.
pub(crate) static LANE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A look the person asked for waits behind the one that runs
/// ([`cloud_vault_status`]): one is enough, however often the screen asks.
pub(crate) static ASKED_LATER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The look the person asks for (`cloud_vault_status`): relays that were
/// silent within the hour are asked again — the silence is kept only for
/// the looks that come by themselves (fifteenth review, L4-1).
pub(crate) async fn settle_asked(
    sources: &Sources<'_>,
    open: impl Fn() -> CmdResult<Box<dyn Storage>>,
) -> Result<VaultStatus, CloudError> {
    if settings::get(sources.db, SILENT_KEY).await.is_some() {
        let _ = settings::delete(sources.db, SILENT_KEY).await;
    }
    settle(sources, open).await
}

/// [`settle`] over the seams of the app.
pub async fn settle_app<R: Runtime>(app: &AppHandle<R>) -> Result<VaultStatus, CloudError> {
    settle_app_with(app, false).await
}

/// [`settle_app`]; `asked`: the person asked for it ([`settle_asked`]).
async fn settle_app_with<R: Runtime>(app: &AppHandle<R>, asked: bool) -> Result<VaultStatus, CloudError> {
    let core = app
        .try_state::<Core>()
        .ok_or_else(|| CloudError::new(code::STORAGE, "the data file is not open"))?;
    let signer = veydan_shell::seam::<dyn Signer, _, _>(app)
        .ok_or_else(|| CloudError::new(code::MESSENGER_STOPPED, "the messenger has not started yet"))?;
    let pq = veydan_shell::seam::<dyn PqAccount, _, _>(app);
    let sources = Sources { db: &core.db, signer: signer.as_ref(), pq: pq.as_deref() };
    let cfg = config::load_config(&core.db).await;
    // The words in force on this device and their shares, for the remedy
    // (twelfth review, 2; row 230 of §11): a box that does not read now
    // leaves what was noted.
    note_words_of(&core.db, crate::account::boxed(app).as_ref()).await;
    // What was noted under another account goes before anything of this
    // one is noted.
    forget_other_account(&core.db, signer.as_ref()).await;
    // The card of this device says what is noted of the words now, also
    // when the look fails before its end ([`finish`] says it again).
    veydan_sync_host::devices::note_words_shared(&core.db, shares_out(&core.db).await).await;
    // Whether the account has trusted people, as the account kept says
    // (fifteenth review, L1-1) — when it is the account of the identity in
    // use (`account::load_mine`): after another key is entered the box
    // keeps the account before until the server answers, and what it says
    // of trusted people is not of this account (row 116 of §11).
    if let Ok(Some(kept)) = crate::account::read(crate::account::boxed(app).as_ref()).await {
        match signer.pubkey().await {
            Ok(me) if me == kept.npub => note_trusted(&core.db, kept.trusted).await,
            Ok(_) => forget_trusted(&core.db).await,
            Err(_) => {}
        }
    }
    // Whether trusted people are set up on this device, for the four steps
    // (№12 of the review of 2026-12-12): read from the box at each look,
    // so the step after turning them off follows at once.
    note_trusted_here(&core.db, crate::account::boxed(app).as_ref()).await;
    let _lane = LANE.lock().await;
    match asked {
        true => settle_asked(&sources, || config::build_storage(&cfg)).await,
        false => settle(&sources, || config::build_storage(&cfg)).await,
    }
}

/// `cloud_vault_status`: what the sync vault of this device is and whether
/// it is closed against whoever computes the nsec later (14.6). The vault
/// is looked at now; while it cannot be reached, the answer of the last
/// look is given when there is one.
#[tauri::command]
pub async fn cloud_vault_status<R: Runtime>(app: AppHandle<R>) -> Result<VaultStatus, CloudError> {
    Box::pin(async move {
        // A device a join refused looks whether a start anew may be
        // offered (14.13); the look below tells what it found.
        crate::anew::look_app(&app).await;
        // A look runs now (after a pass of the course, a cycle that moved
        // the device, the hour): the answer is what is known, at once, and
        // the person's look follows that one in the background and is told
        // when it ends (`EVENT_VAULT`). Behind the lane a status waited up
        // to a minute after the switch, the card empty meanwhile (QA
        // 2026-12-10, R4-5).
        let busy = LANE.try_lock().is_err();
        if let (true, Some(core)) = (busy, app.try_state::<Core>()) {
            if let Some(status) = known_status(&core.db).await {
                if !ASKED_LATER.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let later = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) = settle_app_with(&later, true).await {
                            eprintln!("cloud: the sync vault was not looked at: {e}");
                        }
                        ASKED_LATER.store(false, std::sync::atomic::Ordering::SeqCst);
                    });
                }
                return Ok(status);
            }
        }
        match settle_app_with(&app, true).await {
            Ok(status) => Ok(status),
            // What is known, with the course read now: the answer of the
            // last look alone showed «the old copy is deleted on …» of a
            // course long ended, until the person asked again (ST-1).
            Err(e) => match app.try_state::<Core>() {
                Some(core) => known_status(&core.db).await.ok_or(e),
                None => Err(e),
            },
        }
    })
    .await
}

/// Tries of the first look while the messenger starts.
const START_TRIES: u32 = 3;
const START_PAUSE: Duration = Duration::from_secs(20);

fn settle_later(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        if let Err(e) = settle_app(&app).await {
            if !e.is(code::MESSENGER_STOPPED) && !e.is(code::LOCKED) {
                eprintln!("cloud: the sync vault was not looked at: {e}");
            }
        }
    });
}

/// Why [`lock_and_hour`] woke the look of the vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Woken {
    /// The lock may have opened: `Unlocked`, `Changed`, `Reset`, or events
    /// lost on the way.
    Lock,
    /// An hour went by: another device may have changed the vault (seventh
    /// review, S9).
    Hour,
}

/// Wakes the look of the vault on the events of the lock that may have
/// opened it and once every `hour` (seventh review, S2, S9). Runs until
/// the task is dropped; without a lock, the hours alone.
async fn lock_and_hour(
    events: Option<tokio::sync::broadcast::Receiver<veydan_lock::Event>>,
    hour: Duration,
    wake: impl Fn(Woken) + Send,
) {
    use tokio::sync::broadcast::error::RecvError;
    let mut events = events;
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + hour, hour);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let event = async {
            match events.as_mut() {
                Some(events) => events.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tick.tick() => wake(Woken::Hour),
            got = event => match got {
                Ok(veydan_lock::Event::Locked) => {}
                Ok(_) | Err(RecvError::Lagged(_)) => wake(Woken::Lock),
                Err(RecvError::Closed) => events = None,
            },
        }
    }
}

/// [`settle_later`] tried again while it waits for the messenger or the
/// lock: at the start, and after the lock may have opened (the messenger
/// starts after it).
fn settle_trying(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        for attempt in 0..START_TRIES {
            if settle_app(&app).await.is_ok() {
                return;
            }
            if attempt + 1 < START_TRIES {
                tokio::time::sleep(START_PAUSE).await;
            }
        }
    });
}

/// How often the vault is looked at with nothing to wake it: another
/// device may have changed it (seventh review, S9).
const HOUR: Duration = Duration::from_secs(3600);

/// The vault is looked at again when the binding of sync changes, when
/// the secret of the account or its standing does ([`PqAccount::changes`]:
/// turned on, taken, made anew, confirmed; a messenger that starts tells
/// its first state so), when the escrow told of a way round its
/// passphrase, when the lock may have opened, every hour, and at the
/// start. Called in the setup of the module.
pub fn watch(app: AppHandle) {
    // A session that started behind a closed lock is looked at when it
    // opens, and the vault every hour (seventh review, S2, S9).
    let events = app.try_state::<veydan_lock::Lock>().map(|lock| lock.subscribe());
    let on_lock = app.clone();
    tauri::async_runtime::spawn(lock_and_hour(events, HOUR, move |why| match why {
        Woken::Lock => settle_trying(on_lock.clone()),
        Woken::Hour => settle_later(on_lock.clone()),
    }));
    // The screens hear at once that the answer before says nothing of the
    // new binding ([`known_status`]), not when the look ends (ST-2).
    let on_binding = app.clone();
    config::on_binding_changed(Arc::new(move || {
        tell();
        settle_later(on_binding.clone())
    }));
    let on_note = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            changed().notified().await;
            settle_later(on_note.clone());
        }
    });
    // The cards of the other devices said anew whether shares of the words
    // they keep are out: the remedy of a device without words follows
    // within a cycle (QA of rc.3, 2026-12-11).
    let on_words = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            veydan_sync_host::devices::words_told().notified().await;
            settle_later(on_words.clone());
        }
    });
    // What is known goes to the screens when a look ends and while the
    // course goes on, at most once in [`TELL_PAUSE`].
    let on_told = app.clone();
    tauri::async_runtime::spawn(async move {
        use tauri::Emitter;
        loop {
            told().notified().await;
            tokio::time::sleep(TELL_PAUSE).await;
            let Some(core) = on_told.try_state::<Core>() else {
                continue;
            };
            if let Some(status) = known_status(&core.db).await {
                let _ = on_told.emit(EVENT_VAULT, &status);
            }
        }
    });
    // An identity the module itself put in place (a restore, a link): as
    // after the messenger's word of a change below.
    let on_signer = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            signer_woken().notified().await;
            if let Some(core) = on_signer.try_state::<Core>() {
                forget_fresh(&core.db).await;
            }
            settle_later(on_signer.clone());
            crate::recreate::drive_now(on_signer.clone());
        }
    });
    tauri::async_runtime::spawn(async move {
        // Subscribed first: a change told while the first looks are tried
        // is not lost (fifth review, L).
        let mut changes = match veydan_shell::seam::<dyn PqAccount, _, _>(&app) {
            Some(pq) => pq.changes().await.ok(),
            None => None,
        };
        for attempt in 0..START_TRIES {
            if settle_app(&app).await.is_ok() {
                break;
            }
            if attempt + 1 < START_TRIES {
                tokio::time::sleep(START_PAUSE).await;
            }
        }
        let Some(changes) = changes.as_mut() else {
            return;
        };
        while changes.recv().await.is_some() {
            // The secret or the standing changed: the fresh answer of this
            // run is forgotten, and a cycle and the course of a re-creation
            // go at once — a device may move now, a creator confirmed later
            // wraps the vault made anew (fourth review, C1 cost, D5).
            if let Some(core) = app.try_state::<Core>() {
                forget_fresh(&core.db).await;
            }
            settle_later(app.clone());
            crate::recreate::drive_now(app.clone());
        }
    });
}

#[cfg(test)]
#[path = "vault_tests.rs"]
pub(crate) mod tests;
