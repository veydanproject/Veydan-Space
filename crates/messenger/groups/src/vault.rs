// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The sync vault the archive of the account puts the keys of the groups
//! into, as the module `cloud` tells the messenger of it after every look
//! (`PqAccount::vault_noted`), and what that means for the keys
//! (internal/messenger-wire.md §4, «Ключ, лежавший в хранилище под одним
//! nsec»; row 139 of §11 of internal/pq-plan.md).
//!
//! Pure rules, fed with the words of the note as the module says them
//! (`VaultStatus::note` of `crates/cloud`): [`vault_way`] reads one note,
//! [`vault_step`] moves the state the runtime keeps (`pq.vault_open`) and
//! says when the keys are to be marked. The marks themselves are
//! `GroupService::pq_vault_closed` (the pass) and the time
//! [`VAULT_CLOSED_AT`] read at every look at a group
//! (`GroupService::pq_state`, `upgrade_due`).

/// `msg_settings`: unix seconds, the latest moment the archive of this
/// account stopped going into a vault the nsec alone opens, as this device
/// knows it. Never taken back: a key of a group announced before it sat in
/// such a vault (`GroupService::vault_exposed`). Of the account: wiped
/// with it.
pub const VAULT_CLOSED_AT: &str = "pq.vault_closed_at";

/// The word of the vault of the note that makes it nothing to go by
/// alone: an origin no secret of the account vouches for says nothing of
/// the passphrase (a device to be confirmed sees it on a vault that is
/// closed).
pub const ORIGIN_UNVERIFIED: &str = "origin_unverified";

/// What one note of the vault says of the archive of this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultWay {
    /// It goes into a vault whoever computes the nsec opens: `v1`,
    /// `rewrapped`, or one with another way to its key (`exposed`, the
    /// word [`ORIGIN_UNVERIFIED`] aside).
    Open,
    /// It goes there no more: the vault is closed (made anew under the
    /// passphrase v2), the device is bound to no vault (sync turned off,
    /// the account of Veydan Cloud deleted), or the storage is the user's
    /// own with no other way to its key.
    Left,
    /// Nothing to go by: `unknown` while bound (the vault not read now), a
    /// vault v2 a key of an earlier generation still unwraps, an origin
    /// not vouched for.
    Neutral,
}

/// The way of the archive by one note: `vault`, `closed`, `exposed` as the
/// module words them; `bound`: this device is bound to a vault (the note
/// of a device bound to nothing says `unknown`, and that is the end of its
/// archive going anywhere).
pub fn vault_way(vault: &str, closed: bool, exposed: &[String], bound: bool) -> VaultWay {
    if !bound {
        return VaultWay::Left;
    }
    let ways_round = exposed.iter().any(|w| w != ORIGIN_UNVERIFIED);
    match vault {
        "v1" | "rewrapped" => VaultWay::Open,
        "unknown" => VaultWay::Neutral,
        "none" => VaultWay::Left,
        _ if ways_round => VaultWay::Open,
        _ if closed => VaultWay::Left,
        "own" if exposed.is_empty() => VaultWay::Left,
        _ => VaultWay::Neutral,
    }
}

/// The value of `pq.vault_open` while the vault is open.
pub const STATE_OPEN: &str = "open";
const CLOSING: &str = "closing:";

/// What a note changes ([`vault_step`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultStep {
    /// The state kept from now on (`None`: no such setting).
    pub keep: Option<String>,
    /// The pass to make now over every group, of this moment: the current
    /// key of each, announced at or before it, is marked
    /// (`GroupService::pq_vault_closed`). Once made, the state `closing:T`
    /// is taken away ([`vault_passed`]).
    pub pass: Option<i64>,
    /// A moment for [`VAULT_CLOSED_AT`] (kept as the greatest one told).
    pub closed_at: Option<i64>,
}

/// One note, by its way and the state kept (`pq.vault_open`: `open`, or
/// `closing:<T>` while a pass of `T` is not done):
///
/// - `Open`: the state is `open`; a pass not done is made all the same
///   (what lay there up to `T` is exposed whatever comes after).
/// - `Left` after `open`: the moment is `now`; the state is `closing:now`
///   until the pass is done, and `now` is a moment of [`VAULT_CLOSED_AT`].
/// - `Left` or `Neutral` with a pass not done (cut short, the app closed):
///   the pass again, of the same moment.
/// - Anything else changes nothing.
///
/// `lineage`: with a closed vault, the moment it was made anew from
/// another one (its origin `moved`, `at`), which this device may never
/// have seen open — a device linked or restored after the re-creation:
/// the keys announced before it lay in the vault before, carried over.
/// Taken no later than `now` (a clock ahead on the device that made it
/// would make the new keys of this one look older than it).
pub fn vault_step(kept: Option<&str>, way: VaultWay, lineage: Option<i64>, now: i64) -> VaultStep {
    let pending = kept.and_then(|k| k.strip_prefix(CLOSING)).and_then(|t| t.parse::<i64>().ok());
    let mut step = VaultStep { keep: kept.map(str::to_string), pass: pending, closed_at: None };
    match way {
        VaultWay::Open => step.keep = Some(STATE_OPEN.to_string()),
        VaultWay::Left if kept == Some(STATE_OPEN) => {
            step.keep = Some(format!("{CLOSING}{now}"));
            step.pass = Some(now);
            step.closed_at = Some(now);
        }
        VaultWay::Left | VaultWay::Neutral => {}
    }
    if way == VaultWay::Left {
        if let Some(at) = lineage.filter(|at| *at > 0).map(|at| at.min(now)) {
            step.closed_at = Some(step.closed_at.map_or(at, |t| t.max(at)));
        }
    }
    step
}

/// The state after the pass of `at` is done, from the state kept now: a
/// vault told open meanwhile stays `open`.
pub fn vault_passed(kept: Option<&str>, at: i64) -> Option<String> {
    match kept {
        Some(k) if k == format!("{CLOSING}{at}") => None,
        other => other.map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|w| w.to_string()).collect()
    }

    /// The notes as `VaultStatus::note` of `crates/cloud` gives them
    /// (vault.rs, `note`, and the statuses of `settle`): each way.
    #[test]
    fn the_way_of_each_note_the_cloud_gives() {
        use VaultWay::*;
        let table: &[(&str, bool, &[&str], bool, VaultWay)] = &[
            // Bound, of Veydan Cloud.
            ("v1", false, &["passphrase_v1"], true, Open),
            ("rewrapped", false, &["rewrapped_only"], true, Open),
            ("v2", false, &["escrow_shares"], true, Open),
            ("v2", false, &["pq_reset"], true, Open),
            ("v2", false, &["pq_reset", "origin_unverified"], true, Open),
            ("v2", true, &[], true, Left),
            // An origin no secret vouches for, alone: nothing to go by.
            ("v2", false, &["origin_unverified"], true, Neutral),
            ("rewrapped", false, &["rewrapped_only", "origin_unverified"], true, Open),
            // A v2 vault a key of an earlier generation still unwraps.
            ("v2", false, &[], true, Neutral),
            // Not read now (unreachable, moved, needs_confirm...).
            ("unknown", false, &[], true, Neutral),
            // The user's own storage.
            ("own", false, &[], true, Left),
            ("own", false, &["escrow_shares"], true, Open),
            // A device bound to nothing: sync turned off, the account
            // deleted, never bound — told `unknown` by the cloud.
            ("unknown", false, &[], false, Left),
        ];
        for (vault, closed, exposed, bound, want) in table {
            assert_eq!(vault_way(vault, *closed, &words(exposed), *bound), *want, "{vault} {closed} {exposed:?} {bound}");
        }
    }

    #[test]
    fn the_pass_comes_once_after_an_open_vault_and_again_only_when_cut_short() {
        use VaultWay::*;
        // Never open: nothing.
        assert_eq!(vault_step(None, Left, None, 100), VaultStep { keep: None, pass: None, closed_at: None });
        assert_eq!(vault_step(None, Neutral, None, 100), VaultStep { keep: None, pass: None, closed_at: None });
        // Open, then neutral looks, then left.
        let s = vault_step(None, Open, None, 100);
        assert_eq!((s.keep.as_deref(), s.pass, s.closed_at), (Some("open"), None, None));
        let s = vault_step(Some("open"), Neutral, None, 150);
        assert_eq!((s.keep.as_deref(), s.pass, s.closed_at), (Some("open"), None, None));
        let s = vault_step(Some("open"), Left, None, 200);
        assert_eq!((s.keep.as_deref(), s.pass, s.closed_at), (Some("closing:200"), Some(200), Some(200)));
        // Several looks at the end of a re-creation: the state the first
        // left. While it is `closing`, a later note makes the same pass
        // (of the same moment) only when the first did not end.
        let s = vault_step(Some("closing:200"), Left, None, 260);
        assert_eq!((s.keep.as_deref(), s.pass, s.closed_at), (Some("closing:200"), Some(200), None));
        assert_eq!(vault_passed(Some("closing:200"), 200), None);
        let s = vault_step(None, Left, None, 300);
        assert_eq!((s.keep, s.pass, s.closed_at), (None, None, None));
        // Open again while a pass was not done: the pass, and open.
        let s = vault_step(Some("closing:200"), Open, None, 400);
        assert_eq!((s.keep.as_deref(), s.pass), (Some("open"), Some(200)));
        assert_eq!(vault_passed(Some("open"), 200).as_deref(), Some("open"));
    }

    #[test]
    fn the_lineage_of_a_vault_made_anew_counts_on_a_device_that_never_saw_it_open() {
        use VaultWay::*;
        let s = vault_step(None, Left, Some(150), 1000);
        assert_eq!((s.keep, s.pass, s.closed_at), (None, None, Some(150)));
        // A clock ahead on the device that made it: no later than now.
        assert_eq!(vault_step(None, Left, Some(5000), 1000).closed_at, Some(1000));
        // With an own closing: the later of the two.
        assert_eq!(vault_step(Some("open"), Left, Some(150), 1000).closed_at, Some(1000));
        // Not while the vault is open or not known.
        assert_eq!(vault_step(None, Neutral, Some(150), 1000).closed_at, None);
        assert_eq!(vault_step(None, Open, Some(150), 1000).closed_at, None);
    }
}
