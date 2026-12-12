// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The escrow of this device (internal/cloud-recovery.md §4): the copy
//! of the secrets a restore needs — the nsec, the key of the sync vault
//! and the key of the lock, and from version 2 the post-quantum secret of
//! the account — sealed under the Recovery Key and kept in vstore at
//! `escrow/<sha256(auth_pub)>`, outside `vault/<npub>/`.
//!
//! Which version is written ([`Plain`], [`plain_of`]; internal/pq-plan.md,
//! task 2д-2):
//!
//! - an account without a post-quantum secret, as far as this device
//!   knows: version 1, byte for byte what it always was, which every
//!   version of the app restores from;
//! - a device that holds the secret: version 2 with it — unless shares of
//!   the Recovery Key are, or may be, with trusted people ([`Shares`]):
//!   those shares and their answers travel in NIP-44 wraps, so whoever
//!   recorded them and later computes the trustees' keys rebuilds the
//!   Recovery Key, and an escrow under it must then hold nothing the
//!   classical keys do not already give. The escrow is written as version
//!   2 with `pq: null` — the sign «kept out on purpose», which a reader
//!   takes as «shares of this key are out» for good, and which does not
//!   wash off when the trusted people are turned off and their numbers go
//!   back to 0 of 0 — and says why ([`EscrowState::pq_withheld`]); the
//!   secret travels by another device or by the key backup until the
//!   shares are hybrid (task 5б of the plan lifts this). An app from
//!   before version 2 does not restore from it. And the other way round
//!   (decision D25): shares are never issued under a key whose escrow
//!   carried the secret — writing `pq: null` over that object takes
//!   nothing back from a storage that kept it. The key is issued anew for
//!   the trusted people first ([`words::REISSUE_FIRST`],
//!   [`ShareMark::carried`]), and the escrow of the new key keeps the
//!   secret out from its first byte;
//! - a device that is to be confirmed (the account has a secret this
//!   device does not hold), once it has looked at what stands at the
//!   address and found no secret there that it could lose (below):
//!   version 1 under a key no share of which ever went out, else version
//!   2 with `pq: null` as above; so does a device that knows of no secret
//!   but read that form at the address ([`ShareMark::sealed_off`]).
//!
//! Nothing is written without a look at what stands there ([`look`],
//! [`write`]; §4, «Чтение перед записью»): another device with the same
//! words may have written since. `HEAD` first, and a `GET` only when the
//! object is not the one this device wrote or read last (each `GET` tells
//! the owner's devices that the escrow was read). From what is read:
//! trusted people it names (`recovery.n > 0`), or the form that keeps the
//! secret out on purpose (version 2, `pq: null`), mean the shares of this
//! key are out, here as well ([`mark_read`]), and the numbers are kept by
//! a device that has no trusted people of its own; a secret it carries that this device does not hold is
//! taken ([`PqAccount::adopt`], against the record of the account) — a
//! device with the words confirms itself; a secret the record calls stale
//! is dead and is written over; one this device can neither take nor call
//! dead stays where it is, and the write is refused (`pq_needs_confirm`).
//! What could not be read for the network is not written over: the write
//! waits, as after a failed `PUT`; a body that is not the object its
//! `ETag` names is such a failure. An object that is what the store holds
//! and still does not open with the key is written over only by a device
//! that holds the secret of the account, or whose account has none
//! ([`may_heal`], `escrow_unreadable`).
//!
//! The plaintext is gathered here from the lock (`veydan-lock`), the
//! binding of sync (`veydan-sync-host`) and the messenger's `Signer`
//! (`export_for_escrow`, the one place the nsec leaves the lock); the
//! vault comes with where it lives — Veydan Cloud, or the user's own S3,
//! WebDAV or folder with its access ([`sync_keys`]) — so that a restore
//! sets up the storage the account had; the sealing is `crates/recovery`'s. The object goes to `PUT /vault/v1/escrow/
//! <id>` signed by the identity by the way of the `/vault/` traffic, the
//! seam `VaultHosts` (`send`: the bridges as the media go), and is written
//! again whenever a field changed ([`refresh`]): the fingerprint of the
//! last write and the sha256 of the object are kept in the box `cloud` of
//! the lock, and once a day the object is compared by `HEAD` ([`check`]).
//! Reading it back (`GET`) is signed by the key `auth` derived from the
//! Recovery Key alone (§7).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Sqlite};
use veydan_lock::Lock;
use veydan_recovery::escrow as sealed;
use veydan_recovery::{
    AuthKey, Escrow, EscrowV2, LockKey, PqSecret, RecoveryKey, RecoveryParams, Storage, SyncKeys,
};
use veydan_shell::seams::{
    code, pq_code, CloudError, HttpRequest, HttpResponse, LockBox, PeerNotes, PqAccount, PqHeld, SeamFuture, Signer,
    StorageHost, TempKey, VaultHosts,
};
use zeroize::Zeroizing;

use crate::api::{now, refusal_of};
use crate::nip98;

/// The box of the lock the module keeps its state in (platform-spec 8.1).
pub const BOX: &str = "cloud";
/// The key of the box: the 16 bytes of the Recovery Key of this account,
/// so that the escrow can be written again when a field changes (§4).
pub const KEY_RK: &str = "recovery.rk";
/// The key of the box: the generation of the Recovery Key, decimal.
pub const KEY_GENERATION: &str = "recovery.generation";
/// The key of the box: the highest generation this device dealt shares
/// under or tried a reissue with — a generation is never used twice
/// (cloud-recovery.md §1, round 7 of the review of task 5б).
pub const KEY_TOP: &str = "recovery.generation.top";
/// The key of the box: the [`EscrowState`] of the last write, JSON.
pub const KEY_ESCROW_STATE: &str = "escrow.state";
/// The key of the box: what this device knows of the shares of its
/// Recovery Keys, JSON of a list of [`ShareMark`].
pub const KEY_SHARES: &str = "recovery.shares";

/// [`EscrowState::pq_withheld`]: shares of the Recovery Key were issued to
/// trusted people and not every one of them left in a hybrid wrap (one
/// went NIP-44, or how one went is not known: a share of a build from
/// before task 5б, a key issued for the trusted people whose set has not
/// gone yet).
pub const WITHHELD_SHARES: &str = "shares";
/// [`EscrowState::pq_withheld`]: a share of the Recovery Key came back in a
/// NIP-44 wrap when the account was recovered through the trusted people
/// (cloud-recovery.md 8.7).
pub const WITHHELD_ANSWERS: &str = "answers";
/// [`EscrowState::pq_withheld`]: this device cannot tell that no share of
/// the Recovery Key was ever issued (a key from before this was kept, or
/// one that came with the words from an escrow that does not say).
pub const WITHHELD_UNKNOWN: &str = "shares_unknown";
/// [`ShareMark::classical`] alone, never a word of the state: shares of
/// the key are taken for issued classically on the word of the account
/// and nothing under the words ([`configured_elsewhere`]). The secret is
/// kept out of the escrow as under [`WITHHELD_SHARES`]; an escrow that
/// stood under the key with the secret is not called exposed by it
/// ([`exposed_to_shares`]): no object read says that a share went out.
pub const WITHHELD_ACCOUNT: &str = "account";
/// [`EscrowState::pq_withheld`]: the set all hybrid of the key went
/// without `set: "hybrid"` from its first send (the account had no
/// protection yet): the secret never goes under this key, the status offers
/// a reissue (third review of task 5б, in place of N3).
pub const WITHHELD_SET_BEFORE_PROTECTION: &str = "set_before_protection";

/// The words of a refusal of the recovery of the module that no server
/// sends (cloud-api.md §12 names the shape, section 9 the server's words).
pub mod words {
    /// No escrow at the address of these words (`404` of vstore).
    pub const NOT_FOUND: &str = "not_found";
    /// Words put together by trusted people open an escrow of another
    /// account than the request's: not its key, nothing written (N4 of the
    /// second re-review).
    pub const OTHER_ACCOUNT: &str = "other_account";
    /// The device is not bound to a sync vault: the escrow has nothing to carry.
    pub const NO_SYNC_VAULT: &str = "no_sync_vault";
    /// The 12 words are not a Recovery Key (count, list or checksum).
    pub const BAD_WORDS: &str = "bad_words";
    /// A Recovery Key is already issued on this device: reissue it instead.
    pub const ALREADY_SET_UP: &str = "already_set_up";
    /// The escrow did not open with the words, or its nsec is not its npub.
    pub const ESCROW_INVALID: &str = "escrow_invalid";
    /// The box holds no escrow of this device, yet the row of the lock carries
    /// the words of a key (version 2) or the server knows a configured recovery:
    /// the Recovery Key was issued on another device, and issuing here would
    /// replace it unseen. Issued anyway only on the owner's explicit word.
    pub const ISSUED_ELSEWHERE: &str = "issued_elsewhere";
    /// A reissue is under way on this device.
    pub const REISSUE_PENDING: &str = "reissue_pending";
    /// The new words are confirmed with no words prepared on this device
    /// and no key in force (row 134 of the plan).
    pub const REISSUE_NOT_PREPARED: &str = "reissue_not_prepared";
    /// vstore: the account holds an escrow already and this one was asked
    /// to be its first ([`super::EscrowStore::put_alone`]).
    pub const ESCROW_EXISTS: &str = "escrow_exists";
    /// The escrow written is not the one vstore holds at the address.
    pub const ESCROW_NOT_STORED: &str = "escrow_not_stored";
    /// vstore holds two escrows of the account already and the write may
    /// not replace either (`409` of a `PUT` that names the escrow it
    /// knows, vstore 0.4.2): another device has words in force or words
    /// that wait. Nothing is written. For a reissue the way on is the
    /// person's own word to issue anew, which replaces the other one.
    pub const ESCROW_FULL: &str = "escrow_full";
    /// vstore: the write that replaces every other escrow of the account
    /// would remove one this device did not see when the person
    /// confirmed (`409` of a `PUT` with `replace=1&over=…`, vstore
    /// 0.4.2): it came since — other words confirmed, or waiting, on
    /// another device. Nothing is written and nothing removed.
    pub const ESCROW_UNSEEN: &str = "escrow_unseen";
    /// vstore: what stands at the address is not what this device looked
    /// at before its write (`412` of a `PUT` with `was=…`, vstore
    /// 0.4.2): another device wrote there since. Nothing is written; the
    /// device looks again.
    pub const ESCROW_CHANGED: &str = "escrow_changed";
    /// An escrow given up or replaced is not deleted yet (its `DELETE`
    /// was not answered): no new words until it is, or the third escrow
    /// would push out one in use (vstore keeps two for an account).
    pub const ESCROW_NOT_RETIRED: &str = "escrow_not_retired";
    /// Words issued anew are confirmed and their shares are with the
    /// people, but their escrow never stood beside the others (there was
    /// no room for it): nothing proves that no other set was confirmed
    /// since, so no pass of the app writes it in place of every other
    /// one. The person confirms the words once more, and that word does.
    pub const REISSUE_CONFIRM_AGAIN: &str = "reissue_confirm_again";
    /// The new words are confirmed after the app was started again: the
    /// wrap of the lock made when they were shown is gone from memory, and
    /// the secret of the lock is asked once more — the words are shown
    /// again with it, or the confirmation brings it (row 134).
    pub const REISSUE_SECRET_NEEDED: &str = "reissue_secret_needed";
    /// A restore needs a clean install: this device is bound to a vault or
    /// has a lock already (§7).
    pub const NOT_CLEAN: &str = "not_clean";
    /// The storage of the vault the escrow or a link names — the user's
    /// own S3, WebDAV or folder — does not answer, or is not on this device,
    /// or does not hold this vault (§7).
    pub const VAULT_UNREACHABLE: &str = "vault_unreachable";
    /// The storage of the account on Veydan Cloud answers and does not hold
    /// the vault the escrow or a link names: another vault stands in its
    /// root, not one made anew from it, or none at all (`vault id
    /// mismatch`, `no vault in this storage`). A restore and a link go on
    /// without it, and the device joins what the storage holds as a fresh
    /// sign-in does (§7, «Хранилища из escrow нет в облаке аккаунта»).
    pub const VAULT_ABSENT: &str = "vault_absent";
    /// The root points to a vault made anew from the one this device is
    /// bound to, and it has not moved yet: it writes no escrow naming the
    /// vault the account left (third review, D1).
    pub const VAULT_MOVED: &str = "vault_moved";
    /// The vault this device is bound to is not yet the one of the account
    /// that signs now: another key came and the switch of sync is under way
    /// (platform-spec 9.9). Nothing names the vault of the account before;
    /// the cycle settles it by itself, and the write is asked again.
    pub const ACCOUNT_SWITCHING: &str = veydan_sync_host::switch::WORD_SWITCHING;
    /// The account has a lock and the restore came without a secret for it
    /// (§7: asked only of an account with a lock, [`crate::restore::peek`]).
    pub const LOCK_SECRET_NEEDED: &str = "lock_secret_needed";
    /// The escrow at the address of the words is of a version this build
    /// does not read (a newer app wrote it): it is not written over.
    pub const ESCROW_NEWER: &str = "escrow_newer";
    /// The escrow of the words typed for the secret alone is of another
    /// account than the one on this device ([`super::take_secret`]).
    pub const ESCROW_OTHER_ACCOUNT: &str = "escrow_other_account";
    /// The Recovery Key in the box, or the escrow under it, is of another
    /// account than the identity that signs now: the key of the account
    /// before another key came (QA 2026-12-10, SW-1). Nothing is asked of
    /// the storage under it and nothing written; the key is forgotten. The
    /// word vstore answers a `PUT` at an id of another account with.
    pub const ESCROW_TAKEN: &str = "escrow_taken";
    /// The escrow of the words typed for the secret alone carries none:
    /// the account had none when it was written, or shares of the words
    /// are out ([`super::take_secret`]).
    pub const ESCROW_NO_SECRET: &str = "escrow_no_secret";
    /// Trusted people cannot be given shares of the Recovery Key in
    /// force: an escrow under it carried the post-quantum secret of the
    /// account (decision D25 of internal/pq-plan.md). A storage that kept
    /// that object opens it for whoever rebuilds the key from the shares,
    /// and writing over it takes nothing back. The key is issued anew
    /// «for the trusted people» first ([`crate::reissue::reissue`] with
    /// `for_shares`): new twelve words, an escrow that never carries the
    /// secret, and the shares are of that key. Nothing was sent and
    /// nothing written.
    pub const REISSUE_FIRST: &str = "recovery_reissue_first";
    /// What stands at the address of the Recovery Key does not open with
    /// it, and this device may not write over it: it holds no post-quantum
    /// secret by right, and the account has one or cannot be asked now.
    /// The object may be the only copy of that secret outside the devices,
    /// damaged on its way here. Nothing was written and nothing deleted:
    /// the write waits, and the device is confirmed (or the relays
    /// answer) first.
    pub const ESCROW_UNREADABLE: &str = "escrow_unreadable";
    /// vcloud records a generation of the shares far above everything this
    /// device knows ([`super::FLOOR_JUMP`]): no honest device got there,
    /// and a deal above it would spend the generations of this device for
    /// good. Nothing was dealt, written or sent (row 123 of the plan).
    pub const GENERATION_UNREAL: &str = "generation_unreal";
}

/// The path of the escrow under the `public_url` of a host of `storage[]`.
const ESCROW_PATH: &str = "/v1/escrow/";
/// The usage of the account with its escrows as they stand now
/// (vstore.md §6), after the `/vault` of a storage host.
const USAGE_ESCROW_PATH: &str = "/v1/usage?escrow=1";

/// What the box keeps of the last escrow written by this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscrowState {
    /// `hex sha256(auth_pub)`: the object in vstore.
    pub address: String,
    /// [`fingerprint`] of what was sealed, hex.
    pub fingerprint: String,
    pub generation: u32,
    /// Unix seconds of the write.
    pub written_at: u64,
    /// `hex sha256` of the sealed object as written or read: what the
    /// `ETag` of a `HEAD` is compared with (§4). None from an older build.
    #[serde(default)]
    pub sealed_sha256: Option<String>,
    /// The generation of the post-quantum secret the object carries; 0: it
    /// is version 1 and carries none.
    #[serde(default)]
    pub pq_generation: u32,
    /// Why this device wrote the object without the secret it holds
    /// ([`WITHHELD_SHARES`], [`WITHHELD_UNKNOWN`]); absent otherwise.
    #[serde(default)]
    pub pq_withheld: Option<String>,
    /// The numbers of the trusted people the object carries (`recovery.k`,
    /// `recovery.n`): a device with no trusted people of its own keeps
    /// them in its next write. 0 of 0 from an older build.
    #[serde(default)]
    pub recovery_k: u8,
    #[serde(default)]
    pub recovery_n: u8,
    /// This device turned the trusted people off since the object was
    /// written: its next write says 0 of 0 whatever stands at the address.
    #[serde(default)]
    pub numbers_off: bool,
    /// The secret the object carries was brought to the messenger and
    /// refused as another secret under the generation of the account
    /// (`pq_generation_conflict`), when the record of the account stood at
    /// this generation: it is not read again for the same answer.
    #[serde(default)]
    pub pq_refused_at: Option<u32>,
    /// The secret the object carries was brought to the messenger and
    /// refused as older than the record of the account
    /// (`pq_generation_stale`), when the record stood at this generation:
    /// dead for that record, and the object is not read again for it (N2
    /// of the second re-review: each read is a card on every device).
    #[serde(default)]
    pub pq_stale_at: Option<u32>,
    /// When the secret the object carries last failed on its way to the
    /// messenger (seconds): the same object is not read again for the
    /// same record before the wait of [`take_again_after`] (N2; third
    /// review, 10).
    #[serde(default)]
    pub pq_tried_at: Option<u64>,
    /// The record of the account when it failed ([`record_of`]).
    #[serde(default)]
    pub pq_tried_record: Option<u32>,
    /// How many times in a row it failed for that object and record.
    #[serde(default)]
    pub pq_tried_times: u32,
    /// A write is owed whatever the plaintext (N1: a restore or a locked
    /// screen with a classical answer): only a `PUT` clears it (third
    /// review, 9).
    #[serde(default)]
    pub write_pending: bool,
    /// The sha256 of an object found at the address after this state was
    /// made that the key does not open, and that this device may not
    /// write over ([`words::ESCROW_UNREADABLE`]): while it stands it is
    /// not read again (each read tells every device of the owner).
    #[serde(default)]
    pub unopened_sha256: Option<String>,
    /// When this device found its escrow gone and another one of the
    /// account in its place (seconds): the words of this device were
    /// replaced on another device. Nothing is written at the address
    /// while it is so; an escrow found standing there again clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_at: Option<u64>,
    /// [`fingerprint`] of the fields of version 1 of the object alone,
    /// whatever it carries of the secret: what a device whose secret the
    /// account has not settled on tells a changed field by, without
    /// reading an object that carries a secret ([`plain_unsettled`]). None
    /// from an older build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_fingerprint: Option<String>,
    /// Unix seconds of the issue of the words at [`Self::address`], when
    /// this device issued them (`reissue::finish`): what the screen calls
    /// «issued». Every later write at the same address keeps it
    /// ([`save_state`]); [`Self::written_at`] is the last write, by this
    /// device, of any device's words. None where this device did not issue
    /// them (a restore, a link, the trusted people) and in a state of a
    /// build before it: the screen then names no date (QA 2026-12-10, D6:
    /// a device to be confirmed wrote the escrow of words from November,
    /// and «issued» said the day of that write).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_at: Option<u64>,
    /// The vault this device left the note of [`Self::sealed_sha256`] in
    /// ([`Notes`]): none while it left none, and the next look that finds
    /// the object unchanged leaves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noted_in: Option<String>,
}

/// What this device knows of the shares of the Recovery Key whose escrow
/// is at `address`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareMark {
    pub address: String,
    /// Shares of it went out, or an escrow under it said that trusted
    /// people hold some. Never taken back for an address: a share that
    /// was sent may have been recorded on its way.
    pub issued: bool,
    /// An escrow under it was read in the form that keeps the secret out
    /// on purpose (version 2, `pq: null`): shares of the key are out and
    /// the account has a post-quantum secret, whatever this device knows
    /// of either by itself. It writes that form from then on, so that the
    /// sign is not washed off the escrow. Never taken back.
    #[serde(default)]
    pub sealed_off: bool,
    /// An escrow that carried the post-quantum secret of the account
    /// stood under this key, or may have: this device wrote one there
    /// (marked before the `PUT` leaves), or read one. Never taken back:
    /// the storage may keep the object whatever is written over it, so no
    /// share of this key leaves in a NIP-44 wrap (decision D25,
    /// [`words::REISSUE_FIRST`]).
    #[serde(default)]
    pub carried: bool,
    /// Every share of this key that went out went in a hybrid wrap, and
    /// this device knows how each went: its own set, all hybrid, once its
    /// last share left; a key of a reissue whose people all have a key; or
    /// an escrow under it that carries the secret and names trusted
    /// people, whose writer says the same (cloud-recovery.md 8.7). The
    /// escrow may then carry the secret while shares are out. Set only
    /// while [`Self::classical`] is not, and only for a key proven to have
    /// had no classical share (R1: a mark with `issued == false` of this
    /// build, a key a reissue of this build made, the escrow's word).
    #[serde(default)]
    pub hybrid: bool,
    /// A set all hybrid is under way under this key, or the key was made
    /// by a reissue of this build for the trusted people and no share of
    /// it left yet: no classical share of it exists. The escrow keeps the
    /// secret it carried and gets none it did not carry until the set is
    /// out ([`Self::hybrid`], R7).
    #[serde(default)]
    pub pending: bool,
    /// Why the key is a classical one: a share of it left in a NIP-44 wrap,
    /// or one whose wrap was not known before it left
    /// ([`WITHHELD_SHARES`]), or a share of it came back in one
    /// ([`WITHHELD_ANSWERS`]); or an escrow under it said that not every
    /// share is hybrid. Never taken back: no secret goes under this key.
    #[serde(default)]
    pub classical: Option<String>,
    /// The indexes of the shares of this key that came back to this device
    /// in a NIP-44 wrap, over all its requests, and the threshold of their
    /// set: the old object is called exposed once they are `k` (R4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered: Vec<u8>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub k: u8,
    /// Whether the first send of a set all hybrid of this key carried
    /// `set: "hybrid"`; written once and never changed. `None`: not known
    /// (taken as without it). Only a key whose set carried the word gets
    /// the secret into its escrow while shares are out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worded: Option<bool>,
    /// A look made on the word of the account ([`configured_elsewhere`])
    /// found no escrow under this key: the words were retired on another
    /// device — the way of decision D25, new words for the trusted people
    /// — and the people the account tells of are of the words after
    /// them. This device writes its escrow there again, and that object,
    /// silent on the shares, is its own: the word of the account is never
    /// taken for this key (the fifth review of pq/recreate-fixes, n3).
    #[serde(default)]
    pub gone: bool,
    /// 1: a mark made by a build that counts the wraps of the shares (task
    /// 5б). A mark without it that says «issued» is read as classical: its
    /// shares went uncounted. Never raised on a mark of an older build: a
    /// mark of version 1 that says «not issued» is the proof that no
    /// classical share of its key left (R1).
    #[serde(default)]
    pub v: u8,
}

/// The version of [`ShareMark`] this build writes.
const MARK_VERSION: u8 = 1;

fn is_zero(k: &u8) -> bool {
    *k == 0
}

/// The shares of a Recovery Key that came back to this device in a NIP-44
/// wrap when the account was recovered through the trusted people: their
/// indexes and the threshold of their set (cloud-recovery.md 8.7, R4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClassicalAnswers {
    pub indexes: Vec<u8>,
    pub k: u8,
}

impl ClassicalAnswers {
    /// Whether any share came classically.
    pub fn any(&self) -> bool {
        !self.indexes.is_empty()
    }
}

/// Whether shares of a Recovery Key are with trusted people, as far as
/// this device can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shares {
    /// The key was made on this device by a build that keeps count (or
    /// came with the words from an escrow that carried the post-quantum
    /// secret, whose writer knew so), and no share of it went out since.
    Never,
    /// Shares of it went out, at any time.
    Issued,
    /// Not known: taken as issued.
    Unknown,
}

/// The marks of the box, the latest last; a mark of a build from before
/// the count of the wraps that says «issued» is a classical one.
async fn load_marks(boxed: &dyn LockBox) -> Result<Vec<ShareMark>, CloudError> {
    let Some(bytes) = boxed.get(KEY_SHARES).await? else {
        return Ok(Vec::new());
    };
    let mut marks: Vec<ShareMark> =
        serde_json::from_slice(&bytes).map_err(|e| crypto(format!("the marks of the shares in the box: {e}")))?;
    for mark in marks.iter_mut().filter(|m| m.v < MARK_VERSION) {
        if mark.issued && mark.classical.is_none() {
            mark.classical = Some(WITHHELD_SHARES.to_string());
            mark.hybrid = false;
            mark.pending = false;
        }
    }
    Ok(marks)
}

/// How many Recovery Keys the marks remember: the one in force, the one
/// of a reissue under way and those just retired. The first two never give
/// way to the count.
const MARKS_KEPT: usize = 8;

/// Writes down what is known of the shares of the key at `address`.
/// `issued: false` (none ever went out) is believed only for an address
/// nothing is known of yet: once issued, always issued. Nothing is said
/// of how the shares go: a key marked issued this way carries no secret
/// until a set of it all hybrid is written down ([`mark_set`]).
pub async fn mark_shares(boxed: &dyn LockBox, address: &str, issued: bool) -> Result<(), CloudError> {
    mark(boxed, address, Marked { issued, ..Marked::default() }).await
}

/// Writes down, before the first of them leaves, that shares of the key at
/// `address` go out, and how: `hybrid` — every one in a hybrid wrap, a set
/// under way ([`ShareMark::pending`]; [`mark_sent_hybrid`] once the last
/// left), for a key proven to have had no classical share only (R1, see
/// [`mark`]); otherwise, and for any other key, the key is a classical one
/// for good ([`WITHHELD_SHARES`]).
pub async fn mark_set(boxed: &dyn LockBox, address: &str, hybrid: bool) -> Result<(), CloudError> {
    set_marked(boxed, address, hybrid, None).await
}

/// [`mark_set`] by the send of the set itself, with whether its shares
/// carry `set: "hybrid"` (`worded`): the first send of the key's set
/// decides [`ShareMark::worded`] for good.
pub async fn mark_set_as(boxed: &dyn LockBox, address: &str, hybrid: bool, worded: bool) -> Result<(), CloudError> {
    set_marked(boxed, address, hybrid, Some(worded)).await
}

async fn set_marked(boxed: &dyn LockBox, address: &str, hybrid: bool, worded: Option<bool>) -> Result<(), CloudError> {
    let say = if hybrid {
        Marked { issued: true, pending: true, worded, ..Marked::default() }
    } else {
        Marked { issued: true, classical: Some(WITHHELD_SHARES), ..Marked::default() }
    };
    mark(boxed, address, say).await
}

/// Writes down that every share of a set all hybrid left
/// ([`ShareMark::hybrid`]): the escrow under the key may carry the secret
/// from the next write on. A key [`mark_set`] made a classical one stays
/// one.
pub async fn mark_sent_hybrid(boxed: &dyn LockBox, address: &str) -> Result<(), CloudError> {
    mark(boxed, address, Marked { issued: true, hybrid: true, worded: Some(true), ..Marked::default() }).await
}

/// What a reissue of this build knows of the key it has just made, before
/// any share of it leaves and before its escrow is sealed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewKey {
    /// No share of it is to leave: the creator's «not issued».
    Never,
    /// For the trusted people, the set not made yet (or nobody in place):
    /// [`ShareMark::pending`].
    ForShares,
    /// Every trusted person in place has a key record: the shares of step
    /// 5 leave hybrid or not at all. `worded`: the account has the
    /// protection, so they carry `set: "hybrid"`; without it the first send
    /// of the set decides [`ShareMark::worded`] (`mark_set_as`), never this
    /// mark (review of the branch, 1: a set sent without the word under a
    /// key marked worded would let the secret into its escrow later).
    Hybrid { worded: bool },
    /// A trusted person in place has none: a classical key for good.
    Classical,
}

impl NewKey {
    /// The key a reissue makes, from how the shares of step 5 would leave
    /// (`form`, [`crate::reissue::ShareDelivery::form`] of the people in
    /// place), what the messenger holds, whether the words are «for the
    /// trusted people», and whether a set is in place (cloud-recovery.md
    /// 8.7). The one rule of the reissue and of what new words are told to
    /// carry before any is issued ([`new_words_withhold`]).
    pub fn of(form: Option<bool>, held: &PqHeld, for_shares: bool, in_place: bool) -> NewKey {
        let unconfirmed = matches!(held, PqHeld::Unconfirmed { .. });
        let protected = !matches!(held, PqHeld::None);
        match form {
            Some(true) if unconfirmed => NewKey::Classical,
            Some(true) => NewKey::Hybrid { worded: protected },
            Some(false) => NewKey::Classical,
            None if for_shares || in_place => NewKey::ForShares,
            None => NewKey::Never,
        }
    }

    fn marked(self) -> Marked {
        match self {
            NewKey::Never => Marked::default(),
            NewKey::ForShares => Marked { issued: true, pending: true, proven: true, ..Marked::default() },
            NewKey::Hybrid { worded } => {
                Marked { issued: true, hybrid: true, proven: true, worded: worded.then_some(true), ..Marked::default() }
            }
            NewKey::Classical => Marked { issued: true, classical: Some(WITHHELD_SHARES), ..Marked::default() },
        }
    }
}

/// Writes down the key a reissue of this build has just made at
/// `address` ([`NewKey`]): a key no share of which left yet, so a hybrid
/// one may be proven here (R1).
pub async fn mark_new_key(boxed: &dyn LockBox, address: &str, how: NewKey) -> Result<(), CloudError> {
    mark(boxed, address, how.marked()).await
}

/// Writes down that shares of the key at `address` came back in a NIP-44
/// wrap when the account was recovered through the trusted people
/// (cloud-recovery.md 8.7): the key is a classical one for good, and
/// their indexes are counted with those of earlier requests (R4).
pub async fn mark_answered_classically(
    boxed: &dyn LockBox,
    address: &str,
    answers: &ClassicalAnswers,
) -> Result<(), CloudError> {
    let say = Marked {
        issued: true,
        classical: Some(WITHHELD_ANSWERS),
        answered: answers.indexes.clone(),
        k: answers.k,
        ..Marked::default()
    };
    mark(boxed, address, say).await
}

/// Writes down that an escrow with the post-quantum secret of the account
/// goes, or went, under the key at `address` ([`ShareMark::carried`]):
/// before the `PUT` of one, and when one is read.
pub async fn mark_carried(boxed: &dyn LockBox, address: &str) -> Result<(), CloudError> {
    mark(boxed, address, Marked { carried: true, ..Marked::default() }).await
}

/// Whether an escrow with the post-quantum secret of the account ever
/// stood under the key at `address`, as far as this device knows: its
/// mark says so ([`ShareMark::carried`]), or the object it wrote or read
/// last there carries one (a state from before the mark was kept). Not
/// what the last write was: once carried, always.
pub async fn carried_at(boxed: &dyn LockBox, address: &str) -> Result<bool, CloudError> {
    if load_marks(boxed).await?.iter().any(|m| m.address == address && m.carried) {
        return Ok(true);
    }
    Ok(load_state(boxed).await?.is_some_and(|s| s.address == address && s.pq_generation > 0))
}

/// Why the key at `address` is a classical one ([`ShareMark::classical`]),
/// if it is.
pub async fn classical_at(boxed: &dyn LockBox, address: &str) -> Result<Option<String>, CloudError> {
    Ok(load_marks(boxed).await?.into_iter().find(|m| m.address == address).and_then(|m| m.classical))
}

/// Whether shares of the key at `address` are out and every one of them
/// went, and came back, hybrid as far as this device knows
/// ([`ShareMark::hybrid`] without [`ShareMark::classical`]): the escrow
/// under it may carry the secret all the same (cloud-recovery.md 8.7).
pub async fn shares_hybrid(boxed: &dyn LockBox, address: &str) -> Result<bool, CloudError> {
    Ok(load_marks(boxed)
        .await?
        .iter()
        .any(|m| m.address == address && m.issued && m.hybrid && m.classical.is_none()))
}

/// Why the escrow under the key at `address` is to be written without the
/// secret of the account a holder has, for the shares of the key: `None`
/// when no share of it ever went out, or every one went hybrid
/// ([`shares_hybrid`]); else the word of [`EscrowState::pq_withheld`]. The
/// one predicate of the secret and of the key of the vault alike (14.5).
pub async fn shares_withhold(boxed: &dyn LockBox, address: &str) -> Result<Option<&'static str>, CloudError> {
    let shares = shares_of(boxed, address).await?;
    let mark = load_marks(boxed).await?.into_iter().find(|m| m.address == address);
    let carried = match &mark {
        Some(m) if shares == Shares::Issued && m.classical.is_none() && m.pending => carried_at(boxed, address).await?,
        _ => false,
    };
    Ok(withhold_by(shares, mark.as_ref(), carried))
}

/// [`shares_withhold`] of what is known of a key: its [`Shares`], its mark
/// and whether an escrow with the secret ever stood under it
/// ([`carried_at`]).
fn withhold_by(shares: Shares, mark: Option<&ShareMark>, carried: bool) -> Option<&'static str> {
    match shares {
        Shares::Never => return None,
        Shares::Unknown => return Some(WITHHELD_UNKNOWN),
        Shares::Issued => {}
    }
    match mark {
        Some(m) if m.classical.as_deref() == Some(WITHHELD_ANSWERS) => Some(WITHHELD_ANSWERS),
        Some(m) if m.classical.is_none() && m.issued && m.hybrid && m.worded == Some(true) => None,
        Some(m) if m.classical.is_none() && m.issued && m.hybrid => Some(WITHHELD_SET_BEFORE_PROTECTION),
        // A set all hybrid under way: the secret that stood under the key
        // stays, none is added before the set is out (R7).
        Some(m) if m.classical.is_none() && m.pending && carried => None,
        _ => Some(WITHHELD_SHARES),
    }
}

/// Why the escrow of new words issued now would be written without the
/// secret of the account for their shares, decided before any is issued
/// by the rules a reissue goes by: the key a reissue would make
/// ([`NewKey::of`], the trusted people in place asked through `notes` what
/// they hold — nothing asked of the relays), marked as it would mark it,
/// under the predicate of the write ([`withhold_by`]); nothing carried
/// under a key not made yet. `None` where they would carry it, and for a
/// device that holds no secret of its own (`held`): nothing is withheld
/// from an escrow that cannot carry one. A set that another device turned
/// off is not in place, as a reissue finds it on vcloud.
///
/// Where it says [`WITHHELD_SHARES`] new words leave classically to the
/// same trusted people, and the screens offer the key backup or the four
/// steps, never new words (rows 276, 277 of §11 of internal/pq-plan.md).
/// Someone whose key record this messenger does not hold yet counts as
/// without one: a reissue that asks the relays may find the record, and
/// the words then carry the secret after all — said here as they would
/// not, never the other way round.
pub async fn new_words_withhold(
    held: &PqHeld,
    notes: Option<&dyn PeerNotes>,
    boxed: &dyn LockBox,
) -> Result<Option<&'static str>, CloudError> {
    if !matches!(held, PqHeld::Secret(_)) {
        return Ok(None);
    }
    let set = crate::social::load(boxed).await?;
    let in_place = set.as_ref().is_some_and(|t| {
        !matches!(t.stale_reason, Some(crate::social::StaleReason::TurnedOff | crate::social::StaleReason::TurnedOffHere))
    });
    // As `Social::form` answers: `None` without anybody, and from a product
    // whose reissue deals through `NoShares`.
    let form = match (&set, notes) {
        (Some(trustees), Some(notes)) if in_place && !trustees.people.is_empty() => {
            let mut all = true;
            for person in &trustees.people {
                all &= match notes.seal_form(&person.pubkey, false).await {
                    Ok(hybrid) => hybrid,
                    Err(e) if e.is(code::NOT_SUPPORTED) => false,
                    Err(e) => return Err(e),
                };
            }
            Some(all)
        }
        _ => None,
    };
    let fresh = fresh_mark("", NewKey::of(form, held, false, in_place).marked());
    Ok(withhold_by(shares_by(set.is_some(), Some(&fresh)), Some(&fresh), false))
}

/// Whether shares of the key at `address` that may rebuild it are, or may
/// be, out ([`shares_withhold`] has a word): what the vault notes of the
/// words in force for its remedy and for the card of this device
/// (`vault::note_shares`). Shares that all went hybrid with the word
/// (cloud-recovery.md 8.7) are out, yet nobody who recorded them can
/// rebuild the key, nor reach the key of the vault under it: the vault is
/// made anew at once, its escrow under these words is not exposed again,
/// and new words would be dealt to the same set — the circle of №12 of
/// the review of 2026-12-12 (row 125 of §11 of internal/pq-plan.md).
pub async fn shares_reach(boxed: &dyn LockBox, address: &str) -> Result<bool, CloudError> {
    Ok(shares_withhold(boxed, address).await?.is_some())
}

/// Whether the status offers new words «for the trusted people» of the key
/// at `address` (`shares_need_reissue`): an escrow with the secret stood
/// under it while shares of it went, or came back, classically
/// ([`exposed_to_shares`], decision D25), or its set went before the
/// protection ([`WITHHELD_SET_BEFORE_PROTECTION`]). An escrow that carried
/// the secret alone asks for none (the owner's variant A, 2026-12-12): on
/// an account with the protection — which such a key is
/// (`Social::strict`) — someone without a key record is not made a
/// trusted person (`trustee_needs_update`), so every share of a set leaves
/// hybrid and goes under these words (cloud-recovery.md 8.7). Words issued
/// for the trusted people there kept the secret out of their escrow for
/// nothing and left the vault exposed to shares that never existed (row
/// 262 of §11 of internal/pq-plan.md).
pub async fn needs_reissue(boxed: &dyn LockBox, address: &str) -> Result<bool, CloudError> {
    Ok(exposed_to_shares(boxed, address).await?
        || shares_withhold(boxed, address).await? == Some(WITHHELD_SET_BEFORE_PROTECTION))
}

/// Whether an escrow with the post-quantum secret of the account stood
/// under a key a share of which went, or `k` of which came back, in a
/// NIP-44 wrap, as far as this device knows: [`ShareMark::carried`] and
/// [`ShareMark::classical`] at `address`; for shares that came back,
/// once [`ShareMark::answered`] holds `k` of them (R4: fewer open
/// nothing). Another device cannot count them: it reads `pq: null` and
/// calls the key one whose shares went classically. Decision D25 keeps the two apart
/// wherever the order is «the secret first»; they meet when shares were
/// issued and taken back while the account had no secret (nothing in a
/// version 1 escrow outlives the numbers) and another device then put the
/// secret in, or when a share of a hybrid set came back classically in a
/// recovery. The object may be kept by the storage: the secret is to be
/// made anew and the words issued anew, and the status says so.
pub async fn exposed_to_shares(boxed: &dyn LockBox, address: &str) -> Result<bool, CloudError> {
    Ok(load_marks(boxed).await?.iter().any(|m| {
        m.address == address
            && m.carried
            && match m.classical.as_deref() {
                // Taken on the word of the account alone: not said.
                None | Some(WITHHELD_ACCOUNT) => false,
                Some(WITHHELD_ANSWERS) => m.k == 0 || m.answered.len() >= usize::from(m.k),
                Some(_) => true,
            }
    }))
}

/// Decision D25: no share of a Recovery Key under which an escrow with
/// the post-quantum secret of the account ever stood leaves in a NIP-44
/// wrap. The refusal every way such a share leaves goes through
/// ([`words::REISSUE_FIRST`]); a set whose shares all go hybrid is not
/// asked (cloud-recovery.md 8.7).
pub async fn refuse_shares_of_a_key_that_carried(boxed: &dyn LockBox, address: &str) -> Result<(), CloudError> {
    if carried_at(boxed, address).await? {
        return Err(CloudError::new(
            words::REISSUE_FIRST,
            "an escrow under the twelve words in force carried the post-quantum secret of the account, and a share would leave without the hybrid seal: issue new words for the trusted people first",
        ));
    }
    Ok(())
}

/// What an escrow read at `address` says of the shares of its key, written
/// down ([`ShareMark`]): the form that keeps the secret out on purpose
/// (version 2, `pq: null`) — shares are out, for good, not every one of
/// them hybrid, and this device writes that form too; trusted people a
/// version 1 names (`recovery.n > 0`) — shares are out, how they went is
/// not said; trusted people a version 2 with the secret names — its
/// writer put the secret in under shares only because every one went
/// hybrid (cloud-recovery.md 8.7), which this device takes over unless it
/// knows the key as a classical one; the secret inside and no trusted
/// people — its writer knew that no share exists, which a device that
/// knows nothing takes over. An escrow that says none of it leaves the
/// mark as it is. And whatever it says of the shares, an escrow with the
/// secret inside is remembered as one that stood under this key
/// ([`ShareMark::carried`]): no share of the key leaves NIP-44 after it
/// (decision D25). A key this device counts classical answers of
/// ([`WITHHELD_ANSWERS`]) becomes one whose shares went classically
/// ([`WITHHELD_SHARES`]) once an object read here keeps the secret out
/// too: another device wrote it, and the answers it saw are not counted
/// here (finding 6 of the re-review; on the safe side).
pub async fn mark_read(boxed: &dyn LockBox, address: &str, there: &Plain) -> Result<(), CloudError> {
    mark_read_of(boxed, address, there, true).await
}

/// [`mark_read`] of an object that is `foreign`: not the one this device
/// wrote or read last (its sha256 is not `EscrowState::sealed_sha256`).
/// Only such an object turns «answers» counted here into «shares» (N9 of
/// the second re-review).
async fn mark_read_of(boxed: &dyn LockBox, address: &str, there: &Plain, foreign: bool) -> Result<(), CloudError> {
    let carried = there.pq.is_some();
    let read = foreign;
    let say = if there.sealed_off {
        // Kept out on the word of the account alone: the reader has no
        // more than its writer had, and says no more.
        let classical = Some(if there.by_account { WITHHELD_ACCOUNT } else { WITHHELD_SHARES });
        Marked { issued: true, sealed_off: true, carried, classical, read, ..Marked::default() }
    } else if there.base.recovery.n > 0 && carried {
        // Its writer put the secret in only for a set that carried the word.
        Marked { issued: true, carried, hybrid: true, proven: true, worded: Some(true), ..Marked::default() }
    } else if there.base.recovery.n > 0 {
        Marked { issued: true, classical: Some(WITHHELD_SHARES), read, ..Marked::default() }
    } else if carried {
        Marked { carried, ..Marked::default() }
    } else {
        return Ok(());
    };
    mark(boxed, address, say).await
}

/// [`ShareMark::gone`] of the key at `address`, on the mark it has: a
/// key without a mark is none the word of the account is taken for.
async fn mark_gone(boxed: &dyn LockBox, address: &str) -> Result<(), CloudError> {
    let mut marks = load_marks(boxed).await?;
    match marks.iter_mut().find(|m| m.address == address && !m.gone) {
        Some(mark) => mark.gone = true,
        None => return Ok(()),
    }
    let json = serde_json::to_vec(&marks).map_err(crypto)?;
    boxed.put(KEY_SHARES, &json).await
}

/// Whether an escrow of the key at `address` was read in the form that
/// keeps the secret out on purpose ([`ShareMark::sealed_off`]).
async fn sealed_off_at(boxed: &dyn LockBox, address: &str) -> Result<bool, CloudError> {
    Ok(load_marks(boxed).await?.iter().any(|m| m.address == address && m.sealed_off))
}

/// What a mark is to say from now on; each `true` is for good, and so is
/// `classical`, which also takes `hybrid` and `pending` back; `answered`
/// adds to what is counted.
#[derive(Debug, Clone, Default)]
struct Marked {
    answered: Vec<u8>,
    k: u8,
    issued: bool,
    sealed_off: bool,
    carried: bool,
    hybrid: bool,
    pending: bool,
    /// The key is known to have had no classical share whatever its mark
    /// says, as long as it is not a classical one: a reissue of this build
    /// made it a moment ago, or an escrow under it says so (S6).
    proven: bool,
    classical: Option<&'static str>,
    /// Said by an object read at the address: its «shares» outweighs the
    /// «answers» counted here (finding 6).
    read: bool,
    /// [`ShareMark::worded`], taken only by a mark that has none yet.
    worded: Option<bool>,
}

/// Writes `say` down for the key at `address`. `hybrid` and `pending` are
/// taken only for a key proven to have had no classical share (R1,
/// cloud-recovery.md 8.7 «Кому можно `hybrid`»): its mark is one already,
/// or says «not issued» and is of this build, or `say.proven`. Any other
/// key — no mark (a released build gave shares without marks), a mark of
/// an older build, «issued» without a word on the wraps — asked to be a
/// hybrid one becomes a classical one for good.
async fn mark(boxed: &dyn LockBox, address: &str, say: Marked) -> Result<(), CloudError> {
    let mut marks = load_marks(boxed).await?;
    let before = marks.clone();
    let wants = say.hybrid || say.pending;
    match marks.iter_mut().find(|m| m.address == address) {
        Some(mark) => {
            let proven = mark.classical.is_none()
                && (say.proven || mark.hybrid || mark.pending || (!mark.issued && mark.v >= MARK_VERSION));
            let classical = say.classical.or((wants && !proven).then_some(WITHHELD_SHARES));
            mark.issued |= say.issued;
            mark.sealed_off |= say.sealed_off;
            mark.carried |= say.carried;
            let counted_here = mark.classical.as_deref() == Some(WITHHELD_ANSWERS);
            // The word of the account gives way to anything known: what
            // this device does itself, and what an object read says
            // without that word beside it.
            let on_a_word = mark.classical.as_deref() == Some(WITHHELD_ACCOUNT)
                && say.classical.is_some_and(|known| known != WITHHELD_ACCOUNT);
            if mark.classical.is_none()
                || on_a_word
                || (counted_here && say.read && classical == Some(WITHHELD_SHARES))
            {
                mark.classical = classical.map(str::to_string);
            }
            if mark.classical.is_some() {
                mark.hybrid = false;
                mark.pending = false;
            } else {
                mark.hybrid |= say.hybrid;
                mark.pending = !mark.hybrid && (mark.pending || say.pending);
            }
            for index in &say.answered {
                if !mark.answered.contains(index) {
                    mark.answered.push(*index);
                }
            }
            mark.answered.sort_unstable();
            if say.k > 0 {
                mark.k = say.k;
            }
            if mark.worded.is_none() {
                mark.worded = say.worded;
            }
        }
        None => marks.push(fresh_mark(address, say)),
    }
    if marks == before {
        return Ok(());
    }
    if marks.len() > MARKS_KEPT {
        // The oldest give way, never the key just marked, the one in force
        // or the one of a reissue under way (finding 9 of the re-review).
        let mut kept = vec![address.to_string()];
        kept.extend(load_state(boxed).await?.map(|s| s.address));
        if let Some(rk) = load_rk(boxed).await? {
            kept.push(address_of(&rk)?);
        }
        kept.extend(crate::reissue::load_pending(boxed).await?.map(|p| p.address));
        let mut extra = marks.len() - MARKS_KEPT;
        marks.retain(|m| {
            if extra > 0 && !kept.contains(&m.address) {
                extra -= 1;
                return false;
            }
            true
        });
    }
    let json = serde_json::to_vec(&marks).map_err(crypto)?;
    boxed.put(KEY_SHARES, &json).await
}

/// The mark [`mark`] writes for a key at `address` nothing was known of.
fn fresh_mark(address: &str, say: Marked) -> ShareMark {
    let wants = say.hybrid || say.pending;
    let classical = say.classical.or((wants && !say.proven).then_some(WITHHELD_SHARES));
    let open = classical.is_none();
    let mut answered = say.answered;
    answered.sort_unstable();
    answered.dedup();
    ShareMark {
        address: address.to_string(),
        issued: say.issued,
        sealed_off: say.sealed_off,
        carried: say.carried,
        hybrid: open && say.hybrid,
        pending: open && say.pending && !say.hybrid,
        classical: classical.map(str::to_string),
        answered,
        k: say.k,
        worded: say.worded,
        gone: false,
        v: MARK_VERSION,
    }
}

/// The mark of the key at `address` goes: a reissue rolled back, whose key
/// is never used again (finding 9 of the re-review).
pub async fn forget_mark(boxed: &dyn LockBox, address: &str) -> Result<(), CloudError> {
    let mut marks = load_marks(boxed).await?;
    let before = marks.len();
    marks.retain(|m| m.address != address);
    if marks.len() == before {
        return Ok(());
    }
    let json = serde_json::to_vec(&marks).map_err(crypto)?;
    boxed.put(KEY_SHARES, &json).await
}

/// What this device knows of the shares of the key at `address`. Trusted
/// people set up on this device hold shares of the key in force, and get
/// those of a key that replaces it (a reissue): with them in the box the
/// answer is [`Shares::Issued`] whatever the marks say.
pub async fn shares_of(boxed: &dyn LockBox, address: &str) -> Result<Shares, CloudError> {
    if crate::social::load(boxed).await?.is_some() {
        return Ok(Shares::Issued);
    }
    Ok(shares_by(false, load_marks(boxed).await?.iter().find(|m| m.address == address)))
}

/// [`shares_of`] of what is known: whether a set of trusted people is in
/// the box, and the mark of the key.
fn shares_by(set_here: bool, mark: Option<&ShareMark>) -> Shares {
    match mark {
        _ if set_here => Shares::Issued,
        Some(mark) if mark.issued => Shares::Issued,
        Some(_) => Shares::Never,
        None => Shares::Unknown,
    }
}

/// The plaintext of an escrow as it is sealed: the fields of version 1
/// and, when it goes as version 2, the post-quantum secret of the account
/// or the sign that it is kept out on purpose.
#[derive(Clone, PartialEq, Eq)]
pub struct Plain {
    pub base: Escrow,
    /// With it the escrow is version 2.
    pub pq: Option<PqSecret>,
    /// Why the secret this device holds is not in it.
    pub withheld: Option<&'static str>,
    /// Without the secret: version 2 with `pq: null` — the account has a
    /// secret, and it is kept out of this escrow on purpose, because
    /// shares of the Recovery Key are, or may be, with trusted people.
    /// `false` without the secret is version 1.
    pub sealed_off: bool,
    /// Beside `sealed_off` alone: the secret is kept out on the word of
    /// the account and nothing more ([`WITHHELD_ACCOUNT`]; the pair
    /// `pq_why` of the plaintext). Its writer knows of no share that went
    /// out, and a reader takes the key for no more than that: without it
    /// the form itself is the word «shares are out», said by a device
    /// that knew (the fifth review of pq/recreate-fixes, n2).
    pub by_account: bool,
}

impl Plain {
    /// An escrow of version 1: an account without a post-quantum secret,
    /// as far as its writer knows.
    pub fn v1(base: Escrow) -> Self {
        Self { base, pq: None, withheld: None, sealed_off: false, by_account: false }
    }

    /// An escrow of version 2 with `pq: null`: the secret is kept out on
    /// purpose; `withheld` says why when the writer holds it.
    pub fn sealed_off(base: Escrow, withheld: Option<&'static str>) -> Self {
        Self { base, pq: None, withheld, sealed_off: true, by_account: false }
    }

    /// The version it is sealed as.
    pub fn version(&self) -> u8 {
        if self.pq.is_some() || self.sealed_off {
            2
        } else {
            1
        }
    }

    /// The generation of the secret inside, 0 without one.
    pub fn pq_generation(&self) -> u32 {
        self.pq.as_ref().map_or(0, PqSecret::generation)
    }
}

impl std::fmt::Debug for Plain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plain")
            .field("base", &self.base)
            .field("pq_generation", &self.pq_generation())
            .field("withheld", &self.withheld)
            .field("sealed_off", &self.sealed_off)
            .field("by_account", &self.by_account)
            .finish()
    }
}

fn needs_confirm() -> CloudError {
    CloudError::new(
        pq_code::NEEDS_CONFIRM,
        "the escrow of the twelve words holds a post-quantum secret this device can neither take nor call dead: it is not written over until the device is confirmed or the secret made anew",
    )
}

/// The words a `PUT` of an escrow carries in the query of its address
/// (vstore.md §8, vstore 0.4.2; a server before it knows none of them and
/// writes as a plain [`EscrowStore::put`]: a third address replaces the
/// newer of the two it holds, whichever that is). Every write of this
/// crate carries one: none replaces an escrow unseen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PutWords<'a> {
    /// `alone=1`: a new address is refused with [`words::ESCROW_EXISTS`]
    /// when the account holds any escrow but the one `keep` names.
    pub alone: bool,
    /// `keep=<id>`: the escrow this device knows (its own address when
    /// it knows no other). A new address beside two that stand is
    /// refused with [`words::ESCROW_FULL`]: such a write replaces
    /// nothing.
    pub keep: Option<&'a str>,
    /// `replace=1`, with `keep`: the words of this escrow are confirmed
    /// as the account's, and every other escrow of the account goes but
    /// the one named. One set of words per account, the last one
    /// confirmed: sent only by a confirmation the person asked to issue
    /// anew, never when words are prepared.
    pub replace: bool,
    /// `over=<id>,…`, with `replace`: the other escrows of the account
    /// this device saw at its look before the write
    /// ([`EscrowStore::held`]) — what the write is sent to remove. One
    /// that came since refuses the write ([`words::ESCROW_UNSEEN`]):
    /// words confirmed, or waiting, on another device meanwhile are not
    /// removed unseen. None: every other escrow goes (a host that does
    /// not tell what the account holds).
    pub over: Option<&'a [String]>,
    /// `was=<sha256>|none`: what this device saw at the address at the
    /// look its write was decided over. Something else stands there
    /// now: [`words::ESCROW_CHANGED`], nothing written.
    pub was: Option<Was<'a>>,
}

/// What a look saw at the address of an escrow ([`PutWords::was`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Was<'a> {
    /// No object.
    Nothing,
    /// An object, by its sha256 (the `ETag` of its `HEAD`).
    Record(&'a str),
}

impl PutWords<'_> {
    fn query(&self) -> String {
        let mut words = Vec::new();
        if self.alone {
            words.push("alone=1".to_string());
        }
        if let Some(keep) = self.keep {
            words.push(format!("keep={keep}"));
        }
        if self.replace {
            words.push("replace=1".to_string());
        }
        if let Some(over) = self.over {
            words.push(format!("over={}", over.join(",")));
        }
        match self.was {
            Some(Was::Nothing) => words.push("was=none".to_string()),
            Some(Was::Record(sha256)) => words.push(format!("was={sha256}")),
            None => {}
        }
        words.join("&")
    }
}

/// The escrows of the account as a storage host tells them now
/// (`"escrow"` of `GET /vault/v1/usage?escrow=1`, vstore.md §6).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct HeldEscrows {
    /// Their addresses, in the order they were written.
    pub ids: Vec<String>,
    /// The host speaks for every host of its bucket. `false`: these are
    /// the escrows written through this host alone, and another host
    /// may hold more.
    #[serde(default)]
    pub across_hosts: bool,
}

/// The object store of the escrow: `/vault/v1/escrow/<id>` of vstore
/// (spec/vstore.md §8), or a fake of it in a test.
pub trait EscrowStore: Send + Sync {
    /// `PUT`, signed by the identity; a second object of the same npub is
    /// allowed for the time of a reissue.
    fn put<'a>(&'a self, address: &'a str, body: &'a [u8]) -> SeamFuture<'a, ()>;
    /// [`Self::put`] with the words of [`PutWords`].
    fn put_with<'a>(&'a self, address: &'a str, body: &'a [u8], words: PutWords<'a>) -> SeamFuture<'a, ()> {
        let _ = words;
        self.put(address, body)
    }
    /// The first escrow of the account: refused with
    /// [`words::ESCROW_EXISTS`] when the account holds one already. An
    /// address already written is written over.
    fn put_alone<'a>(&'a self, address: &'a str, body: &'a [u8]) -> SeamFuture<'a, ()> {
        self.put_with(address, body, PutWords { alone: true, ..PutWords::default() })
    }
    /// Beside the escrow at `keep`, replacing nothing: refused with
    /// [`words::ESCROW_FULL`] when two escrows stand already.
    fn put_keeping<'a>(&'a self, address: &'a str, body: &'a [u8], keep: &'a str) -> SeamFuture<'a, ()> {
        self.put_with(address, body, PutWords { keep: Some(keep), ..PutWords::default() })
    }
    /// As [`Self::put_alone`], beside the escrow at `keep` and no other:
    /// an address vstore does not hold is refused with
    /// [`words::ESCROW_EXISTS`] when any other escrow of the account
    /// stands. An escrow that is gone is never put back beside one that
    /// took its place.
    fn put_alone_keeping<'a>(&'a self, address: &'a str, body: &'a [u8], keep: &'a str) -> SeamFuture<'a, ()> {
        self.put_with(address, body, PutWords { alone: true, keep: Some(keep), ..PutWords::default() })
    }
    /// The escrow of words the person confirmed after asking to issue
    /// anew: every other escrow of the account goes but the one at
    /// `keep`. A storage that could not remove one answers an error
    /// (the escrow is written; the same call made again removes the
    /// rest).
    fn put_replacing<'a>(&'a self, address: &'a str, body: &'a [u8], keep: &'a str) -> SeamFuture<'a, ()> {
        self.put_replacing_over(address, body, keep, None)
    }
    /// [`Self::put_replacing`], removing only the escrows at `over`:
    /// refused with [`words::ESCROW_UNSEEN`], and nothing written or
    /// removed, when the account holds another one by now.
    fn put_replacing_over<'a>(
        &'a self,
        address: &'a str,
        body: &'a [u8],
        keep: &'a str,
        over: Option<&'a [String]>,
    ) -> SeamFuture<'a, ()> {
        self.put_with(address, body, PutWords { keep: Some(keep), replace: true, over, ..PutWords::default() })
    }
    /// The escrows the account holds now, as the storage host tells
    /// them; `None` from a host that does not tell (vstore before
    /// 0.4.2), and from a store that has nobody to ask.
    fn held(&self) -> SeamFuture<'_, Option<HeldEscrows>> {
        Box::pin(async { Ok(None) })
    }
    /// [`Self::head`], and — when an escrow stands there — [`Self::held`]
    /// asked of the same host: what stands at the address and what else
    /// the account holds, by one host's word.
    fn head_held<'a>(&'a self, address: &'a str) -> SeamFuture<'a, (Option<String>, Option<HeldEscrows>)> {
        Box::pin(async move {
            let etag = self.head(address).await?;
            let held = match etag {
                Some(_) => self.held().await?,
                None => None,
            };
            Ok((etag, held))
        })
    }
    /// `GET`, signed by the key `auth` of the Recovery Key, no npub in the
    /// request; [`words::NOT_FOUND`] when nothing is at the address.
    fn get<'a>(&'a self, auth: &'a AuthKey) -> SeamFuture<'a, Vec<u8>>;
    /// `HEAD`, signed by the identity: the `ETag` of an object of this npub.
    fn head<'a>(&'a self, address: &'a str) -> SeamFuture<'a, Option<String>>;
    /// `DELETE`, signed by the identity: whether there was one to delete.
    fn delete<'a>(&'a self, address: &'a str) -> SeamFuture<'a, bool>;
}

/// The sealed escrow a restore read last, kept for a while: the look before
/// the secret is asked (`restore::peek`), the restore after it and a try
/// again after a wrong secret read it once — each `GET` tells the owner's
/// devices that the escrow was read (§4), and one restore is one reading.
/// Sealed under the words as it came; nothing open is kept.
#[derive(Default)]
pub struct ReadEscrows(std::sync::Mutex<Option<(String, Vec<u8>, std::time::Instant)>>);

/// How long a read escrow is kept for the steps of one restore.
const READ_KEPT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

impl ReadEscrows {
    fn kept(&self, address: &str) -> Option<Vec<u8>> {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().filter(|(a, _, at)| a == address && at.elapsed() < READ_KEPT).map(|(_, bytes, _)| bytes.clone())
    }

    fn keep(&self, address: &str, bytes: &[u8]) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((address.to_string(), bytes.to_vec(), std::time::Instant::now()));
    }

    /// The restore is done: nothing is kept.
    pub fn forget(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// An [`EscrowStore`] that reads an escrow once for the steps of a restore
/// ([`ReadEscrows`]); the rest goes to `inner`.
pub struct ReadOnce<'a> {
    pub inner: &'a dyn EscrowStore,
    pub read: &'a ReadEscrows,
}

impl EscrowStore for ReadOnce<'_> {
    fn put<'a>(&'a self, address: &'a str, body: &'a [u8]) -> SeamFuture<'a, ()> {
        self.inner.put(address, body)
    }

    fn put_with<'a>(&'a self, address: &'a str, body: &'a [u8], words: PutWords<'a>) -> SeamFuture<'a, ()> {
        self.inner.put_with(address, body, words)
    }

    fn get<'a>(&'a self, auth: &'a AuthKey) -> SeamFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let address = auth.escrow_address();
            if let Some(bytes) = self.read.kept(&address) {
                return Ok(bytes);
            }
            let bytes = self.inner.get(auth).await?;
            self.read.keep(&address, &bytes);
            Ok(bytes)
        })
    }

    fn head<'a>(&'a self, address: &'a str) -> SeamFuture<'a, Option<String>> {
        self.inner.head(address)
    }

    fn held(&self) -> SeamFuture<'_, Option<HeldEscrows>> {
        self.inner.held()
    }

    fn head_held<'a>(&'a self, address: &'a str) -> SeamFuture<'a, (Option<String>, Option<HeldEscrows>)> {
        self.inner.head_held(address)
    }

    fn delete<'a>(&'a self, address: &'a str) -> SeamFuture<'a, bool> {
        self.inner.delete(address)
    }
}

/// When this device itself asked Veydan Cloud for an escrow, unix seconds
/// by its clock, for the run of the app. vstore tells every device of the
/// account of each read (§4, the card `recovery.escrow_read`, «у кого-то
/// есть ваши 12 слов»), the device that read it too: that one is not the
/// one to warn (QA 2026-12-10, F6, [`read_here`]).
static OWN_READS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// How far the time vstore wrote on the card of a read may be from the
/// time this device asked for it, for the read to be its own: the clocks
/// of a device and of vstore are within a minute of each other (the
/// window of NIP-98), and the request may wait for its host.
pub const OWN_READ_WINDOW_SECS: u64 = 10 * 60;

/// The reads of this device kept for [`read_here`]: a restore reads once
/// ([`ReadEscrows`]), a look at the words a few times a day.
const OWN_READS_KEPT: usize = 32;

/// This device asks for an escrow at `at` (unix seconds).
pub fn note_own_read(at: u64) {
    let mut reads = OWN_READS.lock().unwrap_or_else(|e| e.into_inner());
    reads.push(at);
    let over = reads.len().saturating_sub(OWN_READS_KEPT);
    reads.drain(..over);
}

/// Whether the read of an escrow vstore stamped `at` was this device's
/// own ([`note_own_read`], within [`OWN_READ_WINDOW_SECS`]). Another
/// device of the account that did not read is still warned; a read by
/// someone else this close to one of this device is warned of on those.
pub fn read_here(at: u64) -> bool {
    OWN_READS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|own| own.abs_diff(at) <= OWN_READ_WINDOW_SECS)
}

/// Where the reads of [`note_own_read`] are kept across a restart of the
/// app (`app_settings`, never synced): the card of a read may come after
/// the app was started again.
pub const OWN_READS_KEY: &str = "cloud.escrow_reads_own";

/// The reads of this run written into the data file ([`OWN_READS_KEY`]),
/// the latest [`OWN_READS_KEPT`]; as best it goes.
pub async fn keep_own_reads(db: &Pool<Sqlite>) {
    let mut kept: Vec<u64> = veydan_core::settings::get_json(db, OWN_READS_KEY).await.unwrap_or_default();
    let now: Vec<u64> = OWN_READS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for at in now {
        if !kept.contains(&at) {
            kept.push(at);
        }
    }
    kept.sort_unstable();
    let over = kept.len().saturating_sub(OWN_READS_KEPT);
    kept.drain(..over);
    if let Err(e) = veydan_core::settings::set_json(db, OWN_READS_KEY, &kept).await {
        eprintln!("cloud: the reads of the escrow by this device are not kept: {e}");
    }
}

/// [`read_here`], or a read kept from a run before ([`keep_own_reads`]).
pub async fn read_here_kept(db: &Pool<Sqlite>, at: u64) -> bool {
    read_here(at)
        || veydan_core::settings::get_json::<Vec<u64>>(db, OWN_READS_KEY)
            .await
            .unwrap_or_default()
            .iter()
            .any(|own| own.abs_diff(at) <= OWN_READ_WINDOW_SECS)
}

/// Who signs a request of the store.
enum Auth<'a> {
    Identity,
    Words(&'a AuthKey),
}

/// [`EscrowStore`] over the seams of the messenger: the hosts of
/// `storage[]` and the way to them (`VaultHosts`, the one made for the
/// `/vault/` traffic) and its key (`Signer`). The first host that answers
/// is the one.
pub struct HttpEscrowStore {
    hosts: Arc<dyn VaultHosts>,
    signer: Arc<dyn Signer>,
    /// The one account the identity may sign as ([`Self::of_account`]).
    only: Option<String>,
}

/// The header of a `PUT` and a `DELETE` of an escrow that names the
/// highest version of its format this build reads (`spec/vstore.md` §8):
/// the server lets a record be replaced or deleted only by an app that
/// reads it, and an app that names none reads version 1. So a build from
/// before version 2 no longer writes its escrow over one of version 2 —
/// the one that names a vault made anew (internal/pq-plan.md §11, row
/// 133) — and this build, which reads what stands before it writes
/// ([`look`]), is answered as before.
pub const READS_HEADER: &str = "x-escrow-reads";

impl HttpEscrowStore {
    pub fn new(hosts: Arc<dyn VaultHosts>, signer: Arc<dyn Signer>) -> Self {
        Self { hosts, signer, only: None }
    }

    /// The store of the account `npub` (public key, hex) alone: a request
    /// the identity of the device would sign as another account is refused
    /// with [`crate::sync::OTHER_ACCOUNT`] and never sent — the identity
    /// may be replaced between two requests (as
    /// `sync::IdentityRequests::of_account`).
    pub fn of_account(hosts: Arc<dyn VaultHosts>, signer: Arc<dyn Signer>, npub: &str) -> Self {
        Self { hosts, signer, only: Some(npub.to_string()) }
    }

    /// The `Authorization` of one request.
    async fn authorization(
        &self,
        auth: &Auth<'_>,
        method: &str,
        url: &str,
        body: &[u8],
    ) -> Result<String, CloudError> {
        let event = match auth {
            Auth::Identity => {
                let event = self.signer.nip98(method, url, nip98::payload_hash(body)).await?;
                // The key that signed this very event.
                if self.only.as_ref().is_some_and(|only| *only != event.pubkey) {
                    return Err(CloudError::new(
                        crate::sync::OTHER_ACCOUNT,
                        "the identity of this device is not the account this store was opened for",
                    ));
                }
                event
            }
            Auth::Words(key) => {
                let t = TempKey::new(Zeroizing::new(*key.secret_bytes()));
                nip98::event_by(&t, method, url, nip98::payload_hash(body), now()?)?
            }
        };
        nip98::authorization(&event)
    }

    /// The hosts of `storage[]`, the first to ask first.
    async fn hosts(&self) -> Result<Vec<StorageHost>, CloudError> {
        let hosts = self.hosts.storage_hosts().await?;
        if hosts.is_empty() {
            return Err(CloudError::new(
                code::NO_HOST,
                "no host of the vault of Veydan Cloud is known on this device",
            ));
        }
        Ok(hosts)
    }

    /// One request to `host`: `path` after its `/vault`.
    async fn send_to(
        &self,
        host: &StorageHost,
        method: &str,
        path: &str,
        body: &[u8],
        auth: &Auth<'_>,
    ) -> Result<HttpResponse, CloudError> {
        let url = format!("{}{path}", host.url.trim_end_matches('/'));
        let authorization = self.authorization(auth, method, &url, body).await?;
        let mut headers = vec![("Authorization".to_string(), authorization)];
        if method == "PUT" || method == "DELETE" {
            headers.push((READS_HEADER.to_string(), sealed::ESCROW_VERSION_2.to_string()));
        }
        if !body.is_empty() {
            headers.push((
                "Content-Type".to_string(),
                "application/octet-stream".to_string(),
            ));
        }
        let request = HttpRequest {
            method: method.to_string(),
            url,
            headers,
            body: body.to_vec(),
        };
        self.hosts.send(request).await
    }

    /// One request to the first host that answers; a host the network does
    /// not reach gives way to the next.
    async fn send(
        &self,
        method: &str,
        address: &str,
        body: Vec<u8>,
        auth: Auth<'_>,
    ) -> Result<HttpResponse, CloudError> {
        let mut last = None;
        for host in self.hosts().await? {
            match self.send_to(&host, method, &format!("{ESCROW_PATH}{address}"), &body, &auth).await {
                Ok(answer) => return Ok(answer),
                Err(e) if e.is(code::TRANSPORT) => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| CloudError::new(code::TRANSPORT, "no host answered")))
    }

    /// The escrows of the account as `host` tells them
    /// ([`EscrowStore::held`]): `GET /vault/v1/usage?escrow=1`, signed by
    /// the identity. A host of before the answer sends no `escrow`.
    async fn held_at(&self, host: &StorageHost) -> Result<Option<HeldEscrows>, CloudError> {
        let answer = self.send_to(host, "GET", USAGE_ESCROW_PATH, &[], &Auth::Identity).await?;
        if answer.status != 200 {
            return Err(refusal_of(&answer).error);
        }
        let usage: serde_json::Value = serde_json::from_slice(&answer.body)
            .map_err(|e| CloudError::new(code::TRANSPORT, format!("the usage of the vault did not parse: {e}")))?;
        Ok(usage.get("escrow").and_then(|held| serde_json::from_value(held.clone()).ok()))
    }
}

/// A refusal of vstore in the words of the seams; `404` is [`words::NOT_FOUND`].
fn refused(answer: &HttpResponse) -> CloudError {
    if answer.status == 404 {
        return CloudError::new(words::NOT_FOUND, "nothing is at this address");
    }
    refusal_of(answer).error
}

impl HttpEscrowStore {
    /// `PUT` at `target`: the address, with the word of the write after it.
    async fn put_at(&self, target: &str, body: &[u8]) -> Result<(), CloudError> {
        let answer = self.send("PUT", target, body.to_vec(), Auth::Identity).await?;
        match answer.status {
            200 | 201 => Ok(()),
            _ => Err(refused(&answer)),
        }
    }
}

impl EscrowStore for HttpEscrowStore {
    fn put<'a>(&'a self, address: &'a str, body: &'a [u8]) -> SeamFuture<'a, ()> {
        Box::pin(self.put_at(address, body))
    }

    fn put_with<'a>(&'a self, address: &'a str, body: &'a [u8], words: PutWords<'a>) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            match words.query() {
                query if query.is_empty() => self.put_at(address, body).await,
                query => self.put_at(&format!("{address}?{query}"), body).await,
            }
        })
    }

    fn get<'a>(&'a self, auth: &'a AuthKey) -> SeamFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let address = auth.escrow_address();
            // Before the request: vstore may tell of it before it answers.
            if let Ok(at) = now() {
                note_own_read(at);
            }
            let answer = self
                .send("GET", &address, Vec::new(), Auth::Words(auth))
                .await?;
            match answer.status {
                200 => Ok(answer.body),
                _ => Err(refused(&answer)),
            }
        })
    }

    fn head<'a>(&'a self, address: &'a str) -> SeamFuture<'a, Option<String>> {
        Box::pin(async move {
            let answer = self
                .send("HEAD", address, Vec::new(), Auth::Identity)
                .await?;
            match answer.status {
                200 => Ok(Some(answer.header("etag").unwrap_or_default().to_string())),
                404 => Ok(None),
                _ => Err(refused(&answer)),
            }
        })
    }

    fn held(&self) -> SeamFuture<'_, Option<HeldEscrows>> {
        Box::pin(async move {
            let mut last = None;
            for host in self.hosts().await? {
                match self.held_at(&host).await {
                    Ok(held) => return Ok(held),
                    Err(e) if e.is(code::TRANSPORT) => last = Some(e),
                    Err(e) => return Err(e),
                }
            }
            Err(last.unwrap_or_else(|| CloudError::new(code::TRANSPORT, "no host answered")))
        })
    }

    // Both of one host: the first that answers the `HEAD` is asked what
    // the account holds, and no other one in its place.
    fn head_held<'a>(&'a self, address: &'a str) -> SeamFuture<'a, (Option<String>, Option<HeldEscrows>)> {
        Box::pin(async move {
            let mut last = None;
            for host in self.hosts().await? {
                let answer = match self.send_to(&host, "HEAD", &format!("{ESCROW_PATH}{address}"), &[], &Auth::Identity).await {
                    Ok(answer) => answer,
                    Err(e) if e.is(code::TRANSPORT) => {
                        last = Some(e);
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                return match answer.status {
                    200 => {
                        let etag = answer.header("etag").unwrap_or_default().to_string();
                        Ok((Some(etag), self.held_at(&host).await?))
                    }
                    404 => Ok((None, None)),
                    _ => Err(refused(&answer)),
                };
            }
            Err(last.unwrap_or_else(|| CloudError::new(code::TRANSPORT, "no host answered")))
        })
    }

    fn delete<'a>(&'a self, address: &'a str) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            let answer = self
                .send("DELETE", address, Vec::new(), Auth::Identity)
                .await?;
            match answer.status {
                200 | 204 => Ok(true),
                404 => Ok(false),
                _ => Err(refused(&answer)),
            }
        })
    }
}

/// Where the fields of the escrow come from on this device.
pub struct Sources<'a> {
    pub lock: &'a Lock,
    pub db: &'a Pool<Sqlite>,
    pub signer: &'a dyn Signer,
    /// The post-quantum secret of the account, the messenger's; `None` in
    /// a product whose messenger keeps none: every escrow is version 1.
    pub pq: Option<&'a dyn PqAccount>,
    /// The server of the account, asked now what it says of the trusted
    /// people before a key is taken for a classical one on its word
    /// ([`configured_elsewhere`]); `None`: nothing is taken on it.
    pub api: Option<&'a dyn crate::api::CloudApi>,
    /// The notes of the messenger, asked what they hold of the key records
    /// of the trusted people for what new words would carry
    /// ([`new_words_withhold`]), as a reissue asks them; `None`: a product
    /// without them, whose reissue deals no share hybrid.
    pub notes: Option<&'a dyn PeerNotes>,
}

fn crypto(e: impl std::fmt::Display) -> CloudError {
    CloudError::new(code::CRYPTO, e.to_string())
}

/// Where the vault of sync of this device lives, as its settings of sync
/// say, with the access a clean device needs to reach it (§4).
pub async fn storage_of(db: &Pool<Sqlite>) -> Result<Storage, CloudError> {
    let cfg = veydan_sync_host::config::load_config(db).await;
    match cfg.backend.as_str() {
        veydan_sync_host::config::CLOUD_BACKEND => Ok(Storage::Cloud),
        "s3" => Ok(Storage::S3 {
            endpoint: cfg.s3.endpoint,
            region: cfg.s3.region,
            bucket: cfg.s3.bucket,
            prefix: cfg.s3.prefix,
            access_key: cfg.s3.access_key,
            secret_key: cfg.s3.secret_key.unwrap_or_default(),
            path_style: cfg.s3.path_style,
        }),
        "webdav" => Ok(Storage::WebDav {
            url: cfg.webdav.url,
            username: cfg.webdav.username,
            password: cfg.webdav.password.unwrap_or_default(),
        }),
        "folder" => Ok(Storage::Folder {
            path: cfg.folder_path,
        }),
        other => Err(crypto(format!("unknown sync backend {other}"))),
    }
}

/// The settings of sync `cfg` take the storage of a vault: the inverse of
/// [`storage_of`], on the device that restores or is linked.
pub fn apply_storage(cfg: &mut veydan_sync_host::SyncConfig, storage: &Storage) {
    match storage {
        Storage::Cloud => cfg.backend = veydan_sync_host::config::CLOUD_BACKEND.into(),
        Storage::S3 {
            endpoint,
            region,
            bucket,
            prefix,
            access_key,
            secret_key,
            path_style,
        } => {
            cfg.backend = "s3".into();
            cfg.s3.endpoint = endpoint.clone();
            cfg.s3.region = region.clone();
            cfg.s3.bucket = bucket.clone();
            cfg.s3.prefix = prefix.clone();
            cfg.s3.access_key = access_key.clone();
            cfg.s3.secret_key = Some(secret_key.clone());
            cfg.s3.has_secret_key = !secret_key.is_empty();
            cfg.s3.path_style = *path_style;
        }
        Storage::WebDav {
            url,
            username,
            password,
        } => {
            cfg.backend = "webdav".into();
            cfg.webdav.url = url.clone();
            cfg.webdav.username = username.clone();
            cfg.webdav.password = Some(password.clone());
            cfg.webdav.has_password = !password.is_empty();
        }
        Storage::Folder { path } => {
            cfg.backend = "folder".into();
            cfg.folder_path = path.clone();
        }
    }
}

/// The vault of sync this device is bound to — its id, its key and its
/// storage — or `None` without a binding.
pub async fn sync_keys(db: &Pool<Sqlite>) -> Result<Option<SyncKeys>, CloudError> {
    let Some(binding) = veydan_sync_host::config::load_binding(db).await else {
        return Ok(None);
    };
    let vmk = veydan_sync::Vmk::from_base64(&binding.vmk_b64)
        .map_err(|_| crypto("the key of the sync vault kept on this device is not 32 bytes"))?;
    Ok(Some(SyncKeys {
        vault_id: binding.vault_id,
        vmk: vmk.0,
        storage: storage_of(db).await?,
    }))
}

/// The Recovery Key at `address` in the box is of another identity than
/// the one that signs now, as the box says ([`crate::second_wrap::holder_of`]):
/// the key of the account before another key came, kept by a build whose
/// switch did not forget it (QA 2026-12-10, SW-1). Nothing is asked of the
/// storage under it — no `HEAD`, no `GET` that opens the escrow of that
/// account here and tells its devices so, no `PUT` of the escrow of this
/// identity under those words —, and it is forgotten with everything of
/// that account the module keeps ([`crate::delete::forget_other_account`]),
/// as a switch forgets it now: refused with [`words::ESCROW_TAKEN`] once,
/// and the device has no words of the account of now until it issues or
/// restores them. A key whose owner the box does not tell goes on: the
/// storage answers to its owner alone, and refuses an id of another
/// account.
async fn of_another_identity(sources: &Sources<'_>, boxed: &dyn LockBox, address: &str) -> Result<(), CloudError> {
    let Some(holder) = crate::second_wrap::holder_of(boxed, address).await? else {
        return Ok(());
    };
    if holder == sources.signer.pubkey().await? {
        return Ok(());
    }
    crate::delete::forget_other_account(sources.db, sources.lock, boxed).await?;
    eprintln!("cloud: the Recovery Key on this device was of another account: it is forgotten with what was kept of that account");
    Err(CloudError::new(
        words::ESCROW_TAKEN,
        "the Recovery Key on this device is of another account: it is forgotten, and nothing is written under it",
    ))
}

/// Whether the vault of the binding of this device may be named for the
/// identity of `signer` in what outlives the device — an escrow, a link:
/// not while another account's binding is here or the switch of sync is
/// under way ([`words::ACCOUNT_SWITCHING`], platform-spec 9.9).
pub async fn own_vault(db: &Pool<Sqlite>, signer: &dyn Signer) -> Result<(), CloudError> {
    let account = veydan_sync_host::config::Account {
        pubkey: signer.pubkey().await?,
        since: signer.since().await.ok().flatten(),
    };
    veydan_sync_host::switch::check_own(db, &account).await.map_err(|_| {
        CloudError::new(
            words::ACCOUNT_SWITCHING,
            "the sync vault of this device is not yet the one of this account",
        )
    })
}

/// The plaintext of the escrow as this device stands now (§4): the nsec
/// through the seam, the vault of sync from the binding and the settings
/// of sync, the key of the lock from the open vault (`None` while no lock
/// was ever set), the numbers of the trusted people as given. Fails
/// `locked` while the lock is closed and [`words::NO_SYNC_VAULT`] without
/// a binding.
pub async fn gather(
    sources: &Sources<'_>,
    generation: u32,
    recovery: RecoveryParams,
) -> Result<Escrow, CloudError> {
    // A device that saw the root point to a vault made anew from its own
    // writes no escrow naming its own until it moves: a device that moved
    // wrote one naming the new vault (third review, D1).
    let pointed_away = veydan_core::settings::get(sources.db, veydan_sync_host::config::POINTED_AWAY_KEY).await;
    let bound = veydan_sync_host::config::load_binding(sources.db).await.map(|b| b.vault_id);
    if pointed_away.is_some() && pointed_away == bound {
        return Err(CloudError::new(
            words::VAULT_MOVED,
            "the vault of this device was made anew and it has not moved yet",
        ));
    }
    // Nor one naming the vault of the account before another key came.
    own_vault(sources.db, sources.signer).await?;
    let nsec = sources.signer.export_for_escrow().await?;
    let npub = veydan_recovery::rk::npub_of(&nsec)
        .ok_or_else(|| crypto("the nsec of the identity is not a key"))?;
    let sync = sync_keys(sources.db).await?.ok_or_else(|| {
        CloudError::new(
            words::NO_SYNC_VAULT,
            "this device is not bound to a sync vault",
        )
    })?;
    let lock = if sources.lock.enabled().await {
        let (key, vault_id) = row_key(sources).await?;
        Some(LockKey {
            vault_id,
            vault_key: *key.to_bytes(),
        })
    } else {
        None
    };
    Ok(Escrow {
        npub,
        created_at: now()?,
        generation,
        nsec: *nsec,
        sync,
        lock,
        recovery,
    })
}

/// The open key of the lock, only while it is the key of the row: the
/// escrow carries the raw key, and a key another lock over the data file
/// already put out of the row (a reset, a key from sync) would restore a
/// lock nothing opens. The lock follows the row once; a key it still
/// cannot match is a closed lock (review round 8, item 5).
async fn row_key(sources: &Sources<'_>) -> Result<(veydan_lock::SecretKey, String), CloudError> {
    let open = || {
        sources.lock.require_open().map_err(|e| match e {
            veydan_lock::Error::VaultLocked | veydan_lock::Error::VaultMismatch => {
                CloudError::new(code::LOCKED, "the lock is closed")
            }
            other => crypto(other),
        })
    };
    let row_is = |vault_id: String| async move {
        veydan_lock::key_row_is(sources.db, &vault_id)
            .await
            .map_err(|e| CloudError::new(code::STORAGE, e.to_string()))
    };
    let (key, vault_id) = open()?;
    if row_is(vault_id.clone()).await? {
        return Ok((key, vault_id));
    }
    sources.lock.refresh_after_sync().await;
    let (key, vault_id) = open()?;
    if row_is(vault_id.clone()).await? {
        return Ok((key, vault_id));
    }
    Err(CloudError::new(
        code::LOCKED,
        "the key of the lock is not the key of the row",
    ))
}

/// The plaintext of the escrow this device writes under the key at
/// `address`: `base`, and the post-quantum secret of the account by the
/// rule at the top of this file — the one place that decides it, for
/// every writer. `live_unheld`: what stands at the address carries a
/// secret this device could neither take nor call dead ([`learn`]); a
/// device that holds no secret by right then writes nothing
/// (`pq_needs_confirm`).
///
/// A holder puts the secret in under a key no share of which went out, and
/// under one whose shares all went, and came back, hybrid
/// ([`shares_withhold`], cloud-recovery.md 8.7). An escrow without the
/// secret under a key whose shares are, or may be, out in a NIP-44 wrap
/// is version 2 with `pq: null` whenever this device knows that the
/// account has a secret — it holds one, it knows a record of the account,
/// or it read that form at this address ([`ShareMark::sealed_off`]): the
/// form is the sign «kept out on purpose» that the next reader takes as
/// «shares are out», and that the numbers of the trusted people, which go
/// back to 0 of 0 when they are turned off, cannot be. With no secret
/// known it is version 1, which every version of the app restores from.
///
/// The form says «on the word of the account» beside it
/// ([`Plain::by_account`]) while that word is all this device has for the
/// key ([`WITHHELD_ACCOUNT`]).
pub async fn plain_of(
    sources: &Sources<'_>,
    boxed: &dyn LockBox,
    address: &str,
    base: Escrow,
    live_unheld: bool,
) -> Result<Plain, CloudError> {
    let mut plain = plain_as_held(sources, boxed, address, base, live_unheld).await?;
    plain.by_account =
        plain.sealed_off && classical_at(boxed, address).await?.as_deref() == Some(WITHHELD_ACCOUNT);
    Ok(plain)
}

/// [`plain_of`] before the word of why.
async fn plain_as_held(
    sources: &Sources<'_>,
    boxed: &dyn LockBox,
    address: &str,
    base: Escrow,
    live_unheld: bool,
) -> Result<Plain, CloudError> {
    let held = held_of(sources).await?;
    let shares = shares_of(boxed, address).await?;
    // Under a key whose shares all went hybrid the escrow carries the
    // secret: a device to be confirmed that wrote `pq: null` there would
    // make the key a classical one for every reader (R6).
    let carries_with_shares = shares == Shares::Issued && shares_withhold(boxed, address).await?.is_none();
    let secret = match held {
        // What stands at the address carries a secret that is neither
        // this device's nor dead: never written over with another.
        PqHeld::Secret(_) if live_unheld => return Err(needs_confirm()),
        // The account has not settled on the secret of this device yet
        // (its record has not come back): it goes into no escrow. Two
        // devices may have made a secret each, and the one that yields
        // would leave the wrong one under the words. Asked of the very
        // secret read above ([`settled_this`]): one put in its place
        // since is another secret, and nothing is written this pass.
        PqHeld::Secret(carried) if !settled_this(sources, &carried).await? => {
            return Err(unsettled())
        }
        PqHeld::Secret(carried) => PqSecret::new(carried.generation, *carried.secret)
            .ok_or_else(|| crypto("a post-quantum secret of generation 0"))?,
        PqHeld::None | PqHeld::Unconfirmed { .. } if live_unheld => return Err(needs_confirm()),
        PqHeld::Unconfirmed { .. } if carries_with_shares => return Err(needs_confirm()),
        // No share of this key ever went out: nothing is kept out on
        // purpose, the device has no secret to put in.
        PqHeld::None | PqHeld::Unconfirmed { .. } if shares == Shares::Never => return Ok(Plain::v1(base)),
        PqHeld::Unconfirmed { .. } => return Ok(Plain::sealed_off(base, None)),
        PqHeld::None if sealed_off_at(boxed, address).await? => return Ok(Plain::sealed_off(base, None)),
        PqHeld::None => return Ok(Plain::v1(base)),
    };
    // Shares out, every one hybrid: the secret goes in all the same
    // (cloud-recovery.md 8.7); one classical, or not known how: kept out.
    Ok(match shares_withhold(boxed, address).await? {
        None => Plain { base, pq: Some(secret), withheld: None, sealed_off: false, by_account: false },
        Some(why) => Plain::sealed_off(base, Some(why)),
    })
}

/// The plaintext of a device whose secret the account has not settled on
/// ([`PqAccount::settled`]; [`plain_of`] answered [`pq_code::UNSETTLED`]):
/// every other field as this device holds it, and of the secret what
/// stands already. The record of the device may never come back (its
/// relays are gone), and the lock, the vault and the numbers of the
/// trusted people of an escrow that waited for it would go stale for
/// good.
///
/// - `there` carries a secret (an object read now): that very secret
///   stays, whoever's it is; the one of this device is put in its place
///   once the account settled on it.
/// - No secret there, or nothing there: the form of a device that has no
///   secret to put in — version 1 while no share of the key ever went
///   out, otherwise version 2 with `pq: null`. Under a key whose shares
///   all went hybrid that form would make the key a classical one for
///   every reader (R6): nothing is written ([`pq_code::UNSETTLED`]), as
///   for a device that is to be confirmed.
pub(crate) async fn plain_unsettled(
    boxed: &dyn LockBox,
    address: &str,
    base: Escrow,
    there: Option<&Plain>,
) -> Result<Plain, CloudError> {
    if let Some(pq) = there.and_then(|there| there.pq.clone()) {
        return Ok(Plain { base, pq: Some(pq), withheld: None, sealed_off: false, by_account: false });
    }
    let shares = shares_of(boxed, address).await?;
    if shares == Shares::Issued && shares_withhold(boxed, address).await?.is_none() {
        return Err(unsettled());
    }
    let mut plain = match shares {
        Shares::Never => Plain::v1(base),
        _ => Plain::sealed_off(base, None),
    };
    plain.by_account =
        plain.sealed_off && classical_at(boxed, address).await?.as_deref() == Some(WITHHELD_ACCOUNT);
    Ok(plain)
}

/// Before new words are made on a device whose secret the account has not
/// settled on ([`plain_unsettled`]), for a key that may carry a secret:
/// the escrow in force as it stands, when it carries a secret (round 4 of
/// pq/enable, A). The new words take the place of the ones in force,
/// whose escrow is deleted then; their own would carry no secret (the one
/// of this device goes into none yet), and the secret under the words in
/// force — the only copy outside the devices — would go with its escrow.
/// So what it carries is put under the new words as it stands, under its
/// own generation.
///
/// What the escrow carries is told by the escrow, not by what this device
/// remembers of it (round 5 of pq/enable, R5-5): another device of the
/// account, with the same words, may have put the secret there since
/// this device last looked, and [`settle_before_issue`], which read it a
/// moment ago, keeps no state. The object this device wrote or read last
/// (the same sha256, one `HEAD`) is what the state says of it; any other
/// is read (one `GET`, told to the devices of the owner as any read), and
/// one the state says carries a secret is read always.
///
/// None: no words in force, or their escrow carries no secret. An escrow
/// the state says carries a secret and that is gone, or that the key does
/// not open, is [`pq_code::UNSETTLED`]: no words are made that would cost
/// it. One that cannot be read now — the network, the storage, a host
/// that says «later» — refuses the words as well, with the error of that
/// read and its own code (round 6 of pq/enable, R6-3): under
/// `pq_unsettled` it said «the record of this device has not come back
/// from the relays yet», which sends the person to wait for the relays
/// while the storage is what does not answer. An object the key does not
/// open and of which this device knows no secret is left to [`may_heal`],
/// which [`settle_before_issue`] asked.
pub(crate) async fn in_force_for_new_words(
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
) -> Result<Option<Plain>, CloudError> {
    let Some(rk) = load_rk(boxed).await? else {
        return Ok(None);
    };
    let address = address_of(&rk)?;
    let state = load_state(boxed).await?.filter(|s| s.address == address);
    let carried = state.as_ref().is_some_and(|s| s.pq_generation > 0);
    match look(store, &rk, state.as_ref(), carried).await {
        Ok(Standing::Read(there, _)) if there.pq.is_some() => Ok(Some(*there)),
        // Read now, and it carries none; or the very object the state
        // says carries none.
        Ok(Standing::Read(..)) => Ok(None),
        Ok(Standing::Known | Standing::Nothing | Standing::Unopened(_)) if !carried => Ok(None),
        // It carried a secret, and it is gone or does not open.
        Ok(_) => Err(unsettled()),
        // Not read now: the error of the network or of the storage, as
        // it is.
        Err(e) => Err(e),
    }
}

/// The secret of this device is not the one the account settled on yet
/// ([`PqAccount::settled`]): nothing was written.
pub(crate) fn unsettled() -> CloudError {
    CloudError::new(
        pq_code::UNSETTLED,
        "the record of the post-quantum secret of this device has not come back from the relays yet: tried again once it has",
    )
}

/// Whether the secret of this device is the one the account settled on
/// ([`PqAccount::settled`]); a product whose messenger keeps none has
/// nothing unsettled.
pub(crate) async fn settled_of(sources: &Sources<'_>) -> Result<bool, CloudError> {
    match sources.pq {
        Some(pq) => pq.settled().await,
        None => Ok(true),
    }
}

/// Whether the secret `carried`, which this device read a moment ago
/// ([`held_of`]), is the one the account settled on: asked by the mark of
/// its key ([`PqAccount::settled_as`]), so that the answer is of that
/// secret and of no other (round 4 of pq/enable, D3: the secret may be
/// replaced between the two reads — a copy of the account brought
/// another one —, and «settled», true of the new one, let the replaced
/// one into the escrow once). A messenger that gives no mark is asked as
/// before ([`settled_of`]).
async fn settled_this(
    sources: &Sources<'_>,
    carried: &veydan_shell::seams::PqCarried,
) -> Result<bool, CloudError> {
    let Some(pq) = sources.pq else {
        return Ok(true);
    };
    match pq.key_mark(carried).await? {
        Some(mark) => pq.settled_as(&mark).await,
        None => pq.settled().await,
    }
}

/// What the device may hand on of the secret, `None` of the seam read as
/// «no secret» (a product whose messenger keeps none).
pub(crate) async fn held_of(sources: &Sources<'_>) -> Result<PqHeld, CloudError> {
    match sources.pq {
        Some(pq) => pq.held().await,
        None => Ok(PqHeld::None),
    }
}

/// What stands at the address of a key before this device writes there.
#[derive(Debug)]
pub enum Standing {
    /// Nothing: no object.
    Nothing,
    /// An object of a version this build reads that the key of its own
    /// address does not open: nobody restores from it as it came. Whether
    /// it may be written over is [`may_heal`]'s to say; its sha256.
    Unopened(String),
    /// The object this device wrote or read last, by its sha256: nothing
    /// in it is new, and it was not read.
    Known,
    /// An object read and opened: its plaintext and its sha256.
    Read(Box<Plain>, String),
}

/// What a device of the vault says in its note of an object it wrote or
/// knows at the address of the words (`veydan_sync::escrow_note`,
/// internal/cloud-recovery.md 14.3, «Заметка об escrow»): the hashes a
/// look compares with ([`fingerprint_of`], [`beside_of`], [`fingerprint`]
/// of the fields of version 1) and when it was sealed — nothing of what it
/// keeps. It lies in the sync vault under its key, which the escrow
/// carries anyway; only a device of the vault writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    v: u32,
    address: String,
    /// [`Plain::version`].
    version: u8,
    print: String,
    beside: String,
    base: String,
    created_at: u64,
}

/// The version of [`Note`] this build writes and reads.
const NOTE_VERSION: u32 = 1;

impl Note {
    fn of(address: &str, plain: &Plain) -> Note {
        Note {
            v: NOTE_VERSION,
            address: address.to_string(),
            version: plain.version(),
            print: fingerprint_of(plain),
            beside: beside_of(plain),
            base: fingerprint(&plain.base),
            created_at: plain.base.created_at,
        }
    }
}

/// [`fingerprint_of`] with the vault of sync and the key of the lock left
/// out: what a look takes from an object ([`learn`]) is all in it. Two
/// devices with the same words that differ only by those — the vault each
/// is bound to at a move — hold the same of it.
fn beside_of(plain: &Plain) -> String {
    let mut beside = plain.clone();
    beside.base.sync = SyncKeys { vault_id: String::new(), vmk: [0; 32], storage: Storage::Cloud };
    beside.base.lock = None;
    fingerprint_of(&beside)
}

/// An object at the address the look knows by a note, not read.
struct Noted {
    sha256: String,
    note: Note,
}

impl Noted {
    /// The object as far as the look takes from it: the draft, which the
    /// note says holds the same but for the vault and the lock, with the
    /// time of the object. Where they differ the note speaks for the
    /// object ([`Self::print`], [`Self::state`]).
    fn there(&self, draft: &Plain) -> Plain {
        let mut there = draft.clone();
        there.base.created_at = self.note.created_at;
        there
    }

    /// [`fingerprint_of`] of the object.
    fn print(&self) -> &str {
        &self.note.print
    }

    /// The state of a look that saw it as [`Self::there`].
    fn state(&self, address: String, there: &Plain) -> EscrowState {
        EscrowState {
            fingerprint: self.note.print.clone(),
            base_fingerprint: Some(self.note.base.clone()),
            ..state_of(address, there, self.sha256.clone())
        }
    }
}

/// The notes of the escrow in the vault this device is bound to: before a
/// `GET` the look asks them what stands, and a write leaves its own (QA
/// 2026-12-10, R4-1: at a move to a vault made anew every device with the
/// words writes its escrow anew, and each one after the first read the
/// one before it from the server — a card «someone has your 12 words» on
/// every device of the owner, at each move). Best effort: none without a
/// binding or a way to its storage, and the look then reads as it always
/// did.
struct Notes {
    engine: veydan_sync::Engine,
}

impl Notes {
    async fn of(db: &Pool<Sqlite>) -> Option<Notes> {
        use veydan_sync_host::config;
        let binding = config::load_binding(db).await?;
        let vmk = veydan_sync::Vmk::from_base64(&binding.vmk_b64).ok()?;
        let storage = config::bound_storage(db, &config::load_config(db).await).await.ok()?;
        let device = config::device_id(db).await.ok()?;
        Some(Notes { engine: veydan_sync::Engine::with_key(storage, &vmk, &binding.vault_id, &device) })
    }

    /// The vault the notes are in.
    fn vault_id(&self) -> &str {
        self.engine.vault_id()
    }

    /// The object `sha256` at `address`, when a note of the vault tells it
    /// and what it holds is `draft` but for the vault and the lock: a
    /// device with these words wrote it, and nothing in it is to be learnt
    /// by a read.
    async fn find(&self, address: &str, sha256: &str, draft: &Plain) -> Option<Noted> {
        let bytes = match self.engine.read_escrow_note(sha256).await {
            Ok(found) => found?,
            Err(e) => {
                eprintln!("cloud: the notes of the escrow were not read: {e}");
                return None;
            }
        };
        let note: Note = serde_json::from_slice(&bytes).ok()?;
        let fits = note.v == NOTE_VERSION
            && note.address == address
            && note.version == draft.version()
            && note.beside == beside_of(draft);
        fits.then(|| Noted { sha256: sha256.to_ascii_lowercase(), note })
    }

    /// Leaves the note of this device of the object `sha256`, which holds
    /// `plain`; whether it was left.
    async fn leave(&self, address: &str, sha256: &str, plain: &Plain) -> bool {
        let left = match serde_json::to_vec(&Note::of(address, plain)) {
            Ok(bytes) => self.engine.write_escrow_note(sha256, &bytes).await,
            Err(e) => Err(veydan_sync::SyncError::Format(e.to_string())),
        };
        if let Err(e) = &left {
            eprintln!("cloud: the note of the escrow was not left: {e}");
        }
        left.is_ok()
    }

    /// The notes of this device but the one of `keep` go.
    async fn settle(&self, keep: &str) {
        if let Err(e) = self.engine.clear_escrow_notes(Some(keep)).await {
            eprintln!("cloud: the notes of the escrow before were not cleared: {e}");
        }
    }
}

/// The object the state knows stands as it was: its note is left in the
/// vault this device is bound to, once there ([`EscrowState::noted_in`]),
/// so that a device with the same words that did not see it knows it
/// without a read — the first to move, at the next move (the carry takes
/// the note along). `plain` is what it holds, its print the state's.
/// Nothing for an object owed again or gone.
async fn note_known(sources: &Sources<'_>, boxed: &dyn LockBox, state: &EscrowState, plain: &Plain) {
    let Some(sha256) = state.sealed_sha256.as_deref() else {
        return;
    };
    if state.write_pending || state.replaced_at.is_some() || state.fingerprint != fingerprint_of(plain) {
        return;
    }
    if state.noted_in.as_deref() == Some(plain.base.sync.vault_id.as_str()) {
        return;
    }
    let Some(notes) = Notes::of(sources.db).await else {
        return;
    };
    if notes.vault_id() != plain.base.sync.vault_id {
        return;
    }
    let mut known = plain.clone();
    known.base.created_at = state.written_at;
    if !notes.leave(&state.address, sha256, &known).await {
        return;
    }
    notes.settle(sha256).await;
    let noted = EscrowState { noted_in: Some(notes.vault_id().to_string()), ..state.clone() };
    if let Err(e) = save_state(boxed, &noted).await {
        eprintln!("cloud: the state of the escrow was not kept: {e}");
    }
}

/// Looks at what stands at the address of `rk` before a write there:
/// `HEAD` by the identity, then a `GET` by the key of the words only when
/// the object is not the one `state` knows by its sha256, or when `open`
/// asks for the plaintext of that one too (each `GET` tells the owner's
/// devices that the escrow was read, §4). A failure of the network is an
/// error, and nothing is written over what could not be read; an object
/// of a version this build does not read is [`words::ESCROW_NEWER`].
///
/// The body of the `GET` must be the object the `HEAD` named: its sha256
/// is the `ETag` (spec/vstore.md §8), and a body that is not is a failure
/// of the network like any other — damaged on its way, cut, or another
/// object written in between — never «garbage stands there». Only an
/// answer without an `ETag` goes unchecked. A body that is the object and
/// still does not open is [`Standing::Unopened`].
pub async fn look(
    store: &dyn EscrowStore,
    rk: &RecoveryKey,
    state: Option<&EscrowState>,
    open: bool,
) -> Result<Standing, CloudError> {
    Ok(look_noted(store, rk, state, open, None).await?.0)
}

/// [`look`] that asks the notes of the vault (`with`, beside the draft of
/// the write) before a `GET`: an object another device of the vault noted,
/// which holds the draft but for the vault and the lock, is not read
/// ([`Noted`]). The plaintext of the look is then the draft with the time
/// of the object, and the note speaks for the rest.
async fn look_noted(
    store: &dyn EscrowStore,
    rk: &RecoveryKey,
    state: Option<&EscrowState>,
    open: bool,
    with: Option<(&Notes, &Plain)>,
) -> Result<(Standing, Option<Noted>), CloudError> {
    let auth = rk.escrow_auth().map_err(crypto)?;
    let address = auth.escrow_address();
    let Some(etag) = store.head(&address).await? else {
        return Ok((Standing::Nothing, None));
    };
    let etag = etag.trim().trim_matches('"');
    let known = state.and_then(|s| s.sealed_sha256.as_deref());
    if !open && known == Some(etag) {
        return Ok((Standing::Known, None));
    }
    // The object that did not open the last time, still there.
    if !etag.is_empty() && state.and_then(|s| s.unopened_sha256.as_deref()) == Some(etag) {
        return Ok((Standing::Unopened(etag.to_string()), None));
    }
    if let (false, false, Some((notes, draft))) = (open, etag.is_empty(), with) {
        if let Some(noted) = notes.find(&address, etag, draft).await {
            let there = noted.there(draft);
            return Ok((Standing::Read(Box::new(there), noted.sha256.clone()), Some(noted)));
        }
    }
    let bytes = match store.get(&auth).await {
        Ok(bytes) => bytes,
        Err(e) if e.is(words::NOT_FOUND) => return Ok((Standing::Nothing, None)),
        Err(e) => return Err(e),
    };
    if !etag.is_empty() && !etag.eq_ignore_ascii_case(&sha256_hex(&bytes)) {
        return Err(CloudError::new(
            code::TRANSPORT,
            "the escrow that came is not the object its ETag names: it is read again later, and nothing is written over it",
        ));
    }
    if let Err(sealed::EscrowError::Version(version)) = sealed::Header::parse_any(&bytes) {
        return Err(CloudError::new(
            words::ESCROW_NEWER,
            format!("the escrow at this address is of version {version}: a newer app wrote it, and this one does not write over it"),
        ));
    }
    let sha256 = sha256_hex(&bytes);
    match open_any(rk, bytes).await {
        Ok(plain) => Ok((Standing::Read(Box::new(plain), sha256), None)),
        // Of a version this build reads, at the address of this key, and
        // the key does not open it: nobody restores from it as it is.
        Err(e) if e.is(words::ESCROW_INVALID) => Ok((Standing::Unopened(sha256), None)),
        Err(e) => Err(e),
    }
}

/// Whether this device may write over (or, in a reissue, delete) an
/// object at the address of its key that the key does not open
/// ([`Standing::Unopened`]). The object may be the only copy of the
/// post-quantum secret of the account outside its devices, as it was
/// before something damaged it, and a device that writes over it puts
/// there what it has:
///
/// - a device that holds the secret by right heals it: what it writes
///   carries the secret, or keeps it out on purpose;
/// - a device of an account that has no secret at all — the relays
///   answered now that the account has no key record
///   ([`PqAccount::fresh`]) — heals it too: there is no secret to lose,
///   and the rest of the escrow is what this device holds;
/// - any other — a device to be confirmed, one whose relays do not answer
///   now, a product whose messenger keeps no secret — does not
///   ([`words::ESCROW_UNREADABLE`]).
///
/// A refusal is remembered by the sha256 of the object, in a state that
/// exists, so that the same object is not read again for the same answer.
async fn may_heal(
    sources: &Sources<'_>,
    boxed: &dyn LockBox,
    state: Option<&EscrowState>,
    sha256: &str,
) -> Result<(), CloudError> {
    // By right: the secret the account settled on. One it has not settled
    // on goes into no escrow, and what this device would write in the
    // place of the object carries none.
    if matches!(held_of(sources).await?, PqHeld::Secret(_)) && settled_of(sources).await? {
        return Ok(());
    }
    if let Some(pq) = sources.pq {
        if matches!(pq.fresh().await?, Some(PqHeld::None)) {
            return Ok(());
        }
    }
    if let Some(state) = state.filter(|s| s.unopened_sha256.as_deref() != Some(sha256)) {
        save_state(boxed, &EscrowState { unopened_sha256: Some(sha256.to_string()), ..state.clone() }).await?;
    }
    Err(CloudError::new(
        words::ESCROW_UNREADABLE,
        "the escrow at the address of the twelve words does not open with them, and this device holds no post-quantum secret to write in its place: it is left as it stands",
    ))
}

/// What a look taught, for the write that follows.
#[derive(Debug, Default)]
struct Learned {
    /// A secret stands there that this device could neither take nor call
    /// dead.
    live_unheld: bool,
    /// The generation of the record of the account when that secret was
    /// refused as a conflict.
    refused_at: Option<u32>,
    /// The numbers of the trusted people of an object that was read.
    numbers: Option<(u8, u8)>,
    /// The generation of the record of the account when that secret was
    /// refused as older than it (N2).
    stale_at: Option<u32>,
    /// The secret failed on its way to the messenger: the error, given
    /// back once what was read is remembered (N2).
    failed: Option<CloudError>,
}

/// The longest an object whose secret failed on its way to the messenger
/// is not read again for it (N2 of the second re-review): a day, the term
/// of the daily check.
pub const TAKE_AGAIN_AFTER_SECS: u64 = 24 * 60 * 60;
/// The wait after the first failure: an hour, doubled with each failure
/// in a row up to [`TAKE_AGAIN_AFTER_SECS`] (third review, 10).
pub const TAKE_AGAIN_FIRST_SECS: u64 = 60 * 60;

/// The wait after `times` failures in a row.
pub fn take_again_after(times: u32) -> u64 {
    let doubled = TAKE_AGAIN_FIRST_SECS.saturating_mul(1u64 << times.saturating_sub(1).min(16));
    doubled.min(TAKE_AGAIN_AFTER_SECS)
}

/// Whether the secret of the object `state` describes was refused as older
/// than the record this device knows now (N2).
fn stale_already(state: Option<&EscrowState>, held: &PqHeld) -> bool {
    state.is_some_and(|s| s.pq_generation > 0 && s.pq_stale_at == Some(record_of(held)))
}

/// Whether the secret of the object `state` describes failed on its way to
/// the messenger within the wait of its failures in a row (N2), for the
/// record this device knows now and for the object that stands there now:
/// a `HEAD` tells (no `GET`, so no card on the owner's devices); another
/// object, or another record, is read at once (third review, 10).
async fn tried_lately(
    store: &dyn EscrowStore,
    address: &str,
    state: Option<&EscrowState>,
    held: &PqHeld,
) -> Result<bool, CloudError> {
    let Some(s) = state else { return Ok(false) };
    let Some(at) = s.pq_tried_at else { return Ok(false) };
    if s.pq_tried_record != Some(record_of(held)) {
        return Ok(false);
    }
    let waits = now().is_ok_and(|now| now < at.saturating_add(take_again_after(s.pq_tried_times)));
    if !waits {
        return Ok(false);
    }
    let Some(etag) = store.head(address).await? else {
        return Ok(false);
    };
    let etag = etag.trim().trim_matches('"');
    Ok(s.sealed_sha256.as_deref().is_some_and(|known| known.eq_ignore_ascii_case(etag)))
}

/// The look may open the known object for its secret: none is held, a
/// messenger would take it, and it was not refused already for the record
/// this device knows (as a conflict or as stale).
fn may_open(sources: &Sources<'_>, state: Option<&EscrowState>, held: &PqHeld) -> bool {
    let untaken = state.is_some_and(|s| s.pq_generation > 0) && !matches!(held, PqHeld::Secret(_));
    untaken && sources.pq.is_some() && !refused_already(state, held) && !stale_already(state, held)
}

/// The secret failed on its way lately: nothing is read again for it yet.
fn not_yet() -> CloudError {
    CloudError::new(
        code::TRANSPORT,
        "the post-quantum secret of the escrow did not reach the messenger lately: it is tried again later",
    )
}

/// The generation of the record of the account as a device that is to be
/// confirmed knows it; 0 for any other.
fn record_of(held: &PqHeld) -> u32 {
    match held {
        PqHeld::Unconfirmed { record_generation } => *record_generation,
        _ => 0,
    }
}

/// Whether the secret of the object `state` describes — the one this
/// device wrote or read last — was refused as a conflict under the record
/// of the account as it still stands: then it is not read again.
fn refused_already(state: Option<&EscrowState>, held: &PqHeld) -> bool {
    state.is_some_and(|s| s.pq_generation > 0 && s.pq_refused_at == Some(record_of(held)))
}

/// Takes from what stands at the address what this device is to know
/// before it writes there:
///
/// - what it says of the shares of this key ([`mark_read`]): trusted
///   people it names, or the form that keeps the secret out on purpose —
///   shares are out, and the mark of it is made here too, for good; an
///   object that carries the secret and names none was written by a
///   device that knew of no share, which a device that knows nothing
///   takes over;
/// - a secret it carries that this device does not hold by right, a
///   later one than its own, or another one under the very generation of
///   its own (two devices made a secret each at the same moment): brought
///   to the messenger, which takes it after the record of the account, or
///   by the rule of the two keys, or says why not. Taken: this device is
///   a holder from here on. `pq_generation_stale`: the secret is dead and
///   may be written over. `pq_generation_yields`: the key of this device
///   is the one that stands, and the secret there may be written over
///   with its own. Anything else — another secret under the generation
///   of the account, no messenger to take it — leaves a secret that is
///   neither this device's nor dead (`live_unheld`), and nothing is
///   written over it.
async fn learn(
    sources: &Sources<'_>,
    boxed: &dyn LockBox,
    address: &str,
    standing: &Standing,
    state: Option<&EscrowState>,
) -> Result<Learned, CloudError> {
    let held = held_of(sources).await?;
    let there = match standing {
        Standing::Nothing | Standing::Unopened(_) => return Ok(Learned::default()),
        Standing::Known => {
            let untaken = state.is_some_and(|s| s.pq_generation > 0) && !matches!(held, PqHeld::Secret(_));
            return Ok(Learned {
                live_unheld: untaken && !stale_already(state, &held),
                refused_at: state.and_then(|s| s.pq_refused_at),
                stale_at: state.and_then(|s| s.pq_stale_at),
                numbers: None,
                failed: None,
            });
        }
        Standing::Read(there, sha256) => (there, sha256),
    };
    let (there, sha256) = there;
    // An escrow of another account teaches nothing here, and its secret
    // is never brought to the messenger of this one (SW-1).
    if crate::nip98::hex(&there.base.npub) != sources.signer.pubkey().await? {
        return Err(CloudError::new(
            words::ESCROW_TAKEN,
            "the escrow at the address of these words is of another account: nothing of it is taken",
        ));
    }
    take_standing(boxed, there.base.generation).await?;
    let recovery = there.base.recovery;
    let foreign = state.and_then(|s| s.sealed_sha256.as_deref()) != Some(sha256.as_str());
    mark_read_of(boxed, address, there, foreign).await?;
    let mut learned = Learned { numbers: Some((recovery.k, recovery.n)), ..Learned::default() };
    let Some(brought) = &there.pq else {
        return Ok(learned);
    };
    let mine = match &held {
        PqHeld::Secret(c) => Some((c.generation, *c.secret)),
        _ => None,
    };
    // The secret of this device, or one below it (this device made the
    // secret anew): nothing to take. Another one under the generation of
    // this device goes to the messenger like any other: which of the two
    // the account settles on is the rule of their keys, not who wrote
    // here last.
    if mine.is_some_and(|(generation, secret)| {
        brought.generation() < generation || (brought.generation() == generation && *brought.secret() == secret)
    }) {
        return Ok(learned);
    }
    let Some(pq) = sources.pq else {
        learned.live_unheld = true;
        return Ok(learned);
    };
    let carried = veydan_shell::seams::PqCarried {
        generation: brought.generation(),
        secret: Zeroizing::new(*brought.secret()),
    };
    match pq.adopt_by(carried, veydan_shell::seams::PqRoad::Words).await {
        Ok(veydan_shell::seams::PqAdopted::Installed) => {}
        Ok(veydan_shell::seams::PqAdopted::Refused(word)) if word == pq_code::STALE => {
            learned.stale_at = Some(record_of(&held));
        }
        // The key of this device stands over the one of the secret there:
        // that one yields, and this device writes its own over it.
        Ok(veydan_shell::seams::PqAdopted::Refused(word)) if word == pq_code::YIELDS && mine.is_some() => {}
        Ok(veydan_shell::seams::PqAdopted::Refused(_)) => {
            learned.live_unheld = true;
            learned.refused_at = Some(record_of(&held_of(sources).await?));
        }
        Err(e) => {
            learned.live_unheld = true;
            learned.failed = Some(e);
        }
    }
    Ok(learned)
}

/// Before a new Recovery Key takes the place of the one in force (a
/// reissue deletes the escrow of the old one): the escrow in force is
/// looked at as before any write, a secret in it that this device does
/// not hold is taken, and one it can neither take nor call dead refuses
/// the reissue (`pq_needs_confirm`): new words would delete its only copy
/// under the words; so does an object the key does not open, on a device
/// that may not write over it ([`may_heal`], `escrow_unreadable`). Nothing
/// to look at before the first key.
pub async fn settle_before_issue(
    sources: &Sources<'_>,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
) -> Result<(), CloudError> {
    let Some(rk) = load_rk(boxed).await? else {
        return Ok(());
    };
    let address = address_of(&rk)?;
    of_another_identity(sources, boxed, &address).await?;
    let state = load_state(boxed).await?.filter(|s| s.address == address);
    let held = held_of(sources).await?;
    let open = may_open(sources, state.as_ref(), &held) && !crate::link::confirming(sources.db).await;
    if open && tried_lately(store, &address, state.as_ref(), &held).await? {
        return Err(not_yet());
    }
    let standing = look(store, &rk, state.as_ref(), open).await?;
    if let Standing::Unopened(sha256) = &standing {
        // The reissue deletes it: only a device that could write over it.
        may_heal(sources, boxed, state.as_ref(), sha256).await?;
    }
    let learned = learn(sources, boxed, &address, &standing, state.as_ref()).await?;
    if let Some(e) = learned.failed {
        return Err(e);
    }
    if learned.live_unheld && !matches!(held_of(sources).await?, PqHeld::Secret(_)) {
        return Err(needs_confirm());
    }
    Ok(())
}

/// What became of the secret of an escrow opened for it alone
/// ([`take_secret`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TakenSecret {
    /// `installed`, or the word the messenger refused the secret with
    /// (`pq_generation_stale`, `pq_generation_conflict`).
    pub pq: String,
    /// The generation of the record of the account when the device is
    /// left to be confirmed.
    pub unconfirmed: Option<u32>,
}

/// The post-quantum secret of the account alone, from the escrow of the
/// twelve words typed on a device that has the account and no Recovery
/// Key in its box (signed in by the key, never restored): the escrow is
/// read with the words (one `GET`, told to the owner's devices as any
/// read), must be of this account ([`words::ESCROW_OTHER_ACCOUNT`]) and
/// carry a secret ([`words::ESCROW_NO_SECRET`]), and the secret is taken
/// by the messenger after the record of the account. Nothing else of the
/// escrow is used and nothing is kept: no key, no lock, no vault, no
/// Recovery Key in the box — the device does not become a writer of the
/// escrow, and nothing of a restore is done or counted.
pub async fn take_secret(
    pq: &dyn PqAccount,
    signer: &dyn Signer,
    store: &dyn EscrowStore,
    typed_words: &str,
) -> Result<TakenSecret, CloudError> {
    let rk = RecoveryKey::from_words(typed_words).map_err(|e| CloudError::new(words::BAD_WORDS, e.to_string()))?;
    let me = signer.pubkey().await?;
    let bytes = store.get(&rk.escrow_auth().map_err(crypto)?).await?;
    let plain = open_any(&rk, bytes).await?;
    if !nip98::hex(&plain.base.npub).eq_ignore_ascii_case(&me) {
        return Err(CloudError::new(
            words::ESCROW_OTHER_ACCOUNT,
            "the escrow of these words is of another account than the one on this device",
        ));
    }
    let Some(secret) = &plain.pq else {
        return Err(CloudError::new(
            words::ESCROW_NO_SECRET,
            "the escrow of these words carries no post-quantum secret",
        ));
    };
    let carried = veydan_shell::seams::PqCarried {
        generation: secret.generation(),
        secret: Zeroizing::new(*secret.secret()),
    };
    let word = match pq.adopt_by(carried, veydan_shell::seams::PqRoad::Words).await? {
        veydan_shell::seams::PqAdopted::Installed => "installed".to_string(),
        veydan_shell::seams::PqAdopted::Refused(word) => word,
    };
    Ok(TakenSecret { pq: word, unconfirmed: Some(record_of(&pq.held().await?)).filter(|record| *record > 0) })
}

/// What tells one escrow from another but the time of its write: the
/// sha256 of the plaintext with `created_at` zeroed, hex. The same
/// fields twice give the same fingerprint, so a write is made only when a
/// field changed (§4).
pub fn fingerprint(escrow: &Escrow) -> String {
    let mut stamped = escrow.clone();
    stamped.created_at = 0;
    nip98::hex(&Sha256::digest(stamped.to_cbor().as_slice()))
}

/// [`fingerprint`] of a plaintext of either version: of version 1 the
/// very same (an escrow written before version 2 is not written again for
/// nothing), of version 2 over the secret and its generation as well, so
/// that a new secret is a changed field, and of version 2 without the
/// secret over that form, so that it is told from version 1 — and over
/// the word of why beside it ([`Plain::by_account`]), a field like the
/// others: a device that knows more than the word of the account writes
/// the form again without it, and that is what its readers take the word
/// back by (the sixth review of pq/recreate-fixes, 1). Without the word
/// the form hashes as it did.
pub fn fingerprint_of(plain: &Plain) -> String {
    if plain.version() == 1 {
        return fingerprint(&plain.base);
    }
    let mut stamped = plain.base.clone();
    stamped.created_at = 0;
    let mut hasher = Sha256::new();
    hasher.update(stamped.to_cbor().as_slice());
    hasher.update(b"\0veydan-escrow-pq\0");
    match &plain.pq {
        Some(pq) => {
            hasher.update(pq.generation().to_be_bytes());
            hasher.update(pq.secret());
        }
        // No generation is 0: the form cannot meet a secret's.
        None => {
            hasher.update(0u32.to_be_bytes());
            if plain.by_account {
                hasher.update(b"\0veydan-escrow-pq-why\0");
                hasher.update(WITHHELD_ACCOUNT.as_bytes());
            }
        }
    }
    nip98::hex(&hasher.finalize())
}

/// `seal` of crates/recovery in a blocking thread: Argon2id of 64 MiB.
/// Version 1, the escrow of an account without a post-quantum secret.
pub async fn seal(rk: &RecoveryKey, escrow: &Escrow) -> Result<Vec<u8>, CloudError> {
    seal_plain(rk, &Plain::v1(escrow.clone())).await
}

/// Seals a plaintext as the version it is ([`Plain::version`]): 2 with
/// the secret or with `pq: null`, else 1.
pub async fn seal_plain(rk: &RecoveryKey, plain: &Plain) -> Result<Vec<u8>, CloudError> {
    let rk = rk.clone();
    let plain = plain.clone();
    tokio::task::spawn_blocking(move || match plain.version() {
        1 => sealed::seal(&rk, &plain.base),
        _ => {
            let pq_why = (plain.sealed_off && plain.by_account).then(|| WITHHELD_ACCOUNT.to_string());
            sealed::seal_v2(&rk, &EscrowV2 { base: plain.base.clone(), pq: plain.pq.clone(), pq_why })
        }
    })
    .await
    .map_err(crypto)?
    .map_err(crypto)
}

/// `open_any` of crates/recovery in a blocking thread: an escrow of either
/// version, with the secret a version 2 carries. A wrong key, a wrong
/// address and a changed byte all end in [`words::ESCROW_INVALID`].
pub async fn open_any(rk: &RecoveryKey, bytes: Vec<u8>) -> Result<Plain, CloudError> {
    let rk = rk.clone();
    let opened = tokio::task::spawn_blocking(move || sealed::open_any(&rk, &bytes))
        .await
        .map_err(crypto)?
        .map_err(|e| CloudError::new(words::ESCROW_INVALID, e.to_string()))?;
    Ok(match opened {
        sealed::Opened::V1(base) => Plain::v1(base),
        // A word beside the secret kept out that this build does not
        // know is as no word: the form alone, «shares are out».
        sealed::Opened::V2(v2) => Plain {
            base: v2.base.clone(),
            pq: v2.pq.clone(),
            withheld: None,
            sealed_off: v2.pq.is_none(),
            by_account: v2.pq.is_none() && v2.pq_why.as_deref() == Some(WITHHELD_ACCOUNT),
        },
    })
}

/// [`open_any`] of an escrow under words a request put together: only
/// with the production parameters of the key derivation, read from the
/// header before any derivation runs (third review of task 5б, 2: a
/// forged header could ask up to 1 GiB times 16 of every candidate).
pub async fn open_any_of_a_request(rk: &RecoveryKey, bytes: Vec<u8>) -> Result<Plain, CloudError> {
    // A version this build does not read: a newer app's under the real
    // words, or anyone's under words of their own — the request puts the
    // candidate behind the others (review of the branch, 15 and F2).
    let (header, _) = sealed::Header::parse_any(&bytes).map_err(|e| match e {
        sealed::EscrowError::Version(version) => CloudError::new(
            words::ESCROW_NEWER,
            format!("the escrow under these words is of version {version}: update the app"),
        ),
        e => CloudError::new(words::ESCROW_INVALID, e.to_string()),
    })?;
    if header.kdf != veydan_recovery::KdfParams::production() {
        return Err(CloudError::new(
            words::ESCROW_INVALID,
            "the escrow under these words is sealed with other parameters than the production ones",
        ));
    }
    open_any(rk, bytes).await
}

/// The fields every version of an escrow has ([`open_any`] without the
/// secret): what a look at the escrow needs.
pub async fn open(rk: &RecoveryKey, bytes: Vec<u8>) -> Result<Escrow, CloudError> {
    Ok(open_any(rk, bytes).await?.base)
}

/// The state of the last write, from the box.
pub async fn load_state(boxed: &dyn LockBox) -> Result<Option<EscrowState>, CloudError> {
    let Some(bytes) = boxed.get(KEY_ESCROW_STATE).await? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| crypto(format!("the state of the escrow in the box: {e}")))
}

/// Keeps the state of a write in the box. A state that does not say when
/// the words at its address were issued takes it from the one it replaces
/// at the same address ([`EscrowState::issued_at`]): a write of the escrow
/// is not an issue of the words.
pub async fn save_state(boxed: &dyn LockBox, state: &EscrowState) -> Result<(), CloudError> {
    let issued_at = match state.issued_at {
        Some(at) => Some(at),
        None => load_state(boxed)
            .await
            .ok()
            .flatten()
            .filter(|before| before.address == state.address)
            .and_then(|before| before.issued_at),
    };
    let state = EscrowState { issued_at, ..state.clone() };
    let json = serde_json::to_vec(&state).map_err(crypto)?;
    boxed.put(KEY_ESCROW_STATE, &json).await
}

/// The Recovery Key of this account, from the box; `None` before the
/// cloud's recovery was set up on this device.
pub async fn load_rk(boxed: &dyn LockBox) -> Result<Option<RecoveryKey>, CloudError> {
    let Some(bytes) = boxed.get(KEY_RK).await? else {
        return Ok(None);
    };
    let mut entropy = Zeroizing::new([0u8; 16]);
    if bytes.len() != entropy.len() {
        return Err(crypto("the recovery key in the box is not 16 bytes"));
    }
    entropy.copy_from_slice(&bytes);
    RecoveryKey::from_bytes(*entropy).map(Some).map_err(crypto)
}

/// Keeps the Recovery Key and its generation in the box.
pub async fn save_rk(boxed: &dyn LockBox, rk: &RecoveryKey, generation: u32) -> Result<(), CloudError> {
    boxed.put(KEY_RK, rk.as_bytes()).await?;
    boxed
        .put(KEY_GENERATION, generation.to_string().as_bytes())
        .await
}

/// The generation of the Recovery Key kept on this device; 0 before any.
pub async fn load_generation(boxed: &dyn LockBox) -> Result<u32, CloudError> {
    let Some(bytes) = boxed.get(KEY_GENERATION).await? else {
        return Ok(0);
    };
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| crypto("the generation in the box is not a number"))
}

/// [`KEY_TOP`]; 0 before any.
pub async fn load_top(boxed: &dyn LockBox) -> Result<u32, CloudError> {
    let Some(bytes) = boxed.get(KEY_TOP).await? else {
        return Ok(0);
    };
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| crypto("the highest generation in the box is not a number"))
}

/// The one lane of [`KEY_TOP`]: a generation is taken and written down in
/// one step, never two deals under one (round 8 of the review, 1).
static TOP_LANE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How far above everything this device knows the generation vcloud
/// records may stand (row 123 of the plan): the record is the server's
/// word, and a server that lies — a number near `u32::MAX` — would leave
/// no generation to deal under, here and after the account is deleted
/// ([`KEY_TOP`] is kept through it). A generation moves by one a deal, so
/// the devices of one owner never stand this far apart.
pub const FLOOR_JUMP: u32 = 1 << 16;

/// The generation of the next deal of shares, taken: above the highest
/// this device dealt or tried, the generation in force, `also` (the set in
/// place) and `floor` (the one vcloud records, the floor of every device
/// of the owner). A floor more than [`FLOOR_JUMP`] above all this device
/// knows is refused ([`words::GENERATION_UNREAL`]) and nothing is written.
///
/// [`KEY_TOP`] moves here by this device's own count alone — one above
/// what it knew, so a deal that fails after it never gives that number to
/// another. What the floor raised it by is the server's word: it is
/// written down ([`note_top`]) only once vcloud took the write of that
/// generation (row 123).
pub async fn take_generation(boxed: &dyn LockBox, floor: u32, also: u32) -> Result<u32, CloudError> {
    let _lane = TOP_LANE.lock().await;
    let known = load_top(boxed).await?.max(load_generation(boxed).await?).max(also);
    if floor > known.saturating_add(FLOOR_JUMP) {
        return Err(CloudError::new(
            words::GENERATION_UNREAL,
            format!("vcloud records the generation {floor}, this device knows {known}: no deal is made above it"),
        ));
    }
    let own = known.checked_add(1).ok_or_else(|| crypto("no generation is left"))?;
    let generation = known.max(floor).checked_add(1).ok_or_else(|| crypto("no generation is left"))?;
    boxed.put(KEY_TOP, own.to_string().as_bytes()).await?;
    Ok(generation)
}

/// `generation` was dealt, tried or seen elsewhere: [`KEY_TOP`] is at
/// least it.
pub async fn note_top(boxed: &dyn LockBox, generation: u32) -> Result<(), CloudError> {
    let _lane = TOP_LANE.lock().await;
    if generation <= load_top(boxed).await? {
        return Ok(());
    }
    boxed.put(KEY_TOP, generation.to_string().as_bytes()).await
}

/// The escrow under the words in force names a higher generation than this
/// device holds: another device with the same words dealt above it. This
/// one takes it (and never deals under it), so that neither writes the
/// other's escrow over with an older number (round 8 of the review, 6).
async fn take_standing(boxed: &dyn LockBox, standing: u32) -> Result<(), CloudError> {
    if standing <= load_generation(boxed).await? {
        return Ok(());
    }
    note_top(boxed, standing).await?;
    boxed.put(KEY_GENERATION, standing.to_string().as_bytes()).await
}

/// `hex sha256` of a sealed object: the `ETag` vstore gives it.
pub fn sha256_hex(bytes: &[u8]) -> String {
    nip98::hex(&Sha256::digest(bytes))
}

/// Whether vstore holds at `address` the object whose sha256 is `sha`,
/// by a `HEAD` of the owner: `Some(false)` another object, `None` nothing.
/// A server that names no `ETag` is believed to hold what was written.
pub async fn stands(store: &dyn EscrowStore, address: &str, sha: &str) -> Result<Option<bool>, CloudError> {
    Ok(store
        .head(address)
        .await?
        .map(|etag| etag.is_empty() || etag.trim_start_matches("W/").trim_matches('"') == sha))
}

/// The address of the escrow of `rk`.
fn address_of(rk: &RecoveryKey) -> Result<String, CloudError> {
    Ok(rk.escrow_auth().map_err(crypto)?.escrow_address())
}

/// The address of the escrow of `rk`: what names the key in the marks of
/// its shares.
pub fn address_of_key(rk: &RecoveryKey) -> Result<String, CloudError> {
    address_of(rk)
}

/// The state of a write of `plain` whose sealed object has `sealed_sha256`.
pub fn state_of(address: String, plain: &Plain, sealed_sha256: String) -> EscrowState {
    EscrowState {
        address,
        fingerprint: fingerprint_of(plain),
        generation: plain.base.generation,
        written_at: plain.base.created_at,
        sealed_sha256: Some(sealed_sha256),
        pq_generation: plain.pq_generation(),
        pq_withheld: plain.withheld.map(str::to_string),
        recovery_k: plain.base.recovery.k,
        recovery_n: plain.base.recovery.n,
        numbers_off: false,
        pq_refused_at: None,
        pq_stale_at: None,
        pq_tried_at: None,
        pq_tried_record: None,
        pq_tried_times: 0,
        write_pending: false,
        unopened_sha256: None,
        replaced_at: None,
        base_fingerprint: Some(fingerprint(&plain.base)),
        // Kept from the state it replaces at this address ([`save_state`]).
        issued_at: None,
        noted_in: None,
    }
}

/// What a restore by the words leaves in the box of the device (step 6 of
/// §7): what the escrow read says of the shares of its key
/// ([`mark_read`]), the shares that came back classically, if any
/// ([`mark_answered_classically`]), and the state of the object read. With
/// such a share the next write puts a new object even when its plaintext
/// is the one read, to the byte ([`write_once_more`]): the other devices
/// count no answer of this one and learn of it only from an object they
/// did not write (N1 of the second re-review).
pub async fn note_restored(
    boxed: &dyn LockBox,
    address: &str,
    plain: &Plain,
    sealed_sha256: String,
    answers: &ClassicalAnswers,
) -> Result<(), CloudError> {
    mark_read(boxed, address, plain).await?;
    if answers.any() {
        mark_answered_classically(boxed, address, answers).await?;
    }
    save_state(boxed, &state_of(address.to_string(), plain, sealed_sha256)).await?;
    if answers.any() {
        write_once_more(boxed, address).await?;
    }
    Ok(())
}

/// The next write of the escrow at `address` puts an object whatever its
/// plaintext (N1): the write is owed until a `PUT` (third review, 9).
pub async fn write_once_more(boxed: &dyn LockBox, address: &str) -> Result<(), CloudError> {
    if let Some(state) = load_state(boxed).await?.filter(|s| s.address == address) {
        save_state(boxed, &EscrowState { fingerprint: String::new(), write_pending: true, ..state }).await?;
    }
    Ok(())
}

/// Whether a write of the escrow is owed whatever its plaintext.
pub async fn write_owed(boxed: &dyn LockBox) -> Result<bool, CloudError> {
    Ok(load_state(boxed).await?.is_some_and(|s| s.write_pending))
}

/// This device turned its trusted people off: the next write of the
/// escrow says 0 of 0, whatever another device left at the address.
pub async fn numbers_off(boxed: &dyn LockBox) -> Result<(), CloudError> {
    match load_state(boxed).await? {
        Some(state) if !state.numbers_off => save_state(boxed, &EscrowState { numbers_off: true, ..state }).await,
        _ => Ok(()),
    }
}

/// Seals and writes the escrow at the address of `rk`, whatever the box
/// says, and keeps the state of the write there.
pub async fn upload(
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    rk: &RecoveryKey,
    plain: &Plain,
) -> Result<(), CloudError> {
    // Named as the escrow this device knows: at its own address it is
    // written over as ever, and at an address vstore does not hold it
    // replaces nothing ([`words::ESCROW_FULL`] beside two that stand).
    let address = address_of(rk)?;
    upload_with(store, boxed, rk, plain, PutWords { keep: Some(&address), ..PutWords::default() }).await
}

/// [`upload`] over what a look saw at the address ([`PutWords::was`]):
/// refused with [`words::ESCROW_CHANGED`], and nothing written, when
/// another device wrote there since the look.
async fn upload_over(
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    rk: &RecoveryKey,
    plain: &Plain,
    was: Option<Was<'_>>,
    notes: Option<&Notes>,
) -> Result<(), CloudError> {
    let address = address_of(rk)?;
    upload_noted(store, boxed, rk, plain, PutWords { keep: Some(&address), was, ..PutWords::default() }, notes).await
}

/// [`upload`] with the words of [`PutWords`].
async fn upload_with(
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    rk: &RecoveryKey,
    plain: &Plain,
    words: PutWords<'_>,
) -> Result<(), CloudError> {
    upload_noted(store, boxed, rk, plain, words, None).await
}

/// [`upload_with`] that leaves the note of the object in the vault before
/// the `PUT` ([`Notes`]) and clears the notes of before after it; a note
/// that could not be left takes nothing from the write.
async fn upload_noted(
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    rk: &RecoveryKey,
    plain: &Plain,
    words: PutWords<'_>,
    notes: Option<&Notes>,
) -> Result<(), CloudError> {
    let address = address_of(rk)?;
    // Never the escrow of one identity at the id of another one's words,
    // as the box tells whose they are (SW-1): the storage refuses it too,
    // but only after the object left the device.
    if crate::second_wrap::holder_of(boxed, &address)
        .await?
        .is_some_and(|holder| holder != crate::nip98::hex(&plain.base.npub))
    {
        return Err(CloudError::new(
            words::ESCROW_TAKEN,
            "the words at this address are of another account: the escrow of this one is not written under them",
        ));
    }
    let body = seal_plain(rk, plain).await?;
    let sha256 = sha256_hex(&body);
    if plain.pq.is_some() {
        // Before the object leaves: whatever becomes of the `PUT`, no
        // share of this key is issued from here on (decision D25). A
        // refusal takes nothing back, [`words::ESCROW_CHANGED`] neither
        // (round 8, G): the body with the secret reached the storage, and
        // that it stored nothing is the storage's word alone. A device
        // whose write lost an honest race says «exposed» of a key that
        // was not: the safe side.
        mark_carried(boxed, &address).await?;
    }
    let noted = match notes {
        Some(notes) if notes.vault_id() == plain.base.sync.vault_id => notes.leave(&address, &sha256, plain).await,
        _ => false,
    };
    store.put_with(&address, &body, words).await?;
    let noted_in = match notes {
        Some(notes) if noted => {
            notes.settle(&sha256).await;
            Some(notes.vault_id().to_string())
        }
        _ => None,
    };
    save_state(boxed, &EscrowState { noted_in, ..state_of(address, plain, sha256) }).await
}

/// Whether this device learnt that its words were replaced on another
/// device ([`EscrowState::replaced_at`]).
pub async fn replaced_elsewhere(boxed: &dyn LockBox) -> Result<bool, CloudError> {
    Ok(load_state(boxed).await?.is_some_and(|s| s.replaced_at.is_some()))
}

/// Other words were confirmed for the account in place of this device's
/// ([`crate::reissue`], a confirmation that found its escrow replaced):
/// the state says so from here, and no write of the escrow is owed. A
/// look that finds the escrow of this device standing takes the mark
/// back ([`refresh`]). Nothing on a device without an escrow.
pub async fn mark_replaced(boxed: &dyn LockBox) -> Result<(), CloudError> {
    match load_state(boxed).await? {
        Some(state) if state.replaced_at.is_none() => {
            save_state(boxed, &EscrowState { replaced_at: now().ok(), write_pending: false, ..state }).await
        }
        _ => Ok(()),
    }
}

/// The escrow in force of this device is gone from vstore — its own
/// last write or read stood there — and is to be written again. Before
/// that the device asks whether its key is still the one of the account
/// (row 134 of the plan, B2): a reissue on another device deletes the
/// escrow of the old words, and a device that still holds them would
/// put it back every day, beside the new one or in its place.
///
/// - The trusted people of this device were dealt anew by another one
///   (the set is stale as superseded, by vcloud's record): the words
///   were replaced; nothing is written.
/// - Else the escrow is written with the word `alone`, naming the one
///   other escrow this device knows to be its own there (words that
///   wait or were given up, an old one not deleted yet). vstore refuses
///   it when the account holds any other escrow: that one took the place
///   of this device's. With two of its own there, there is no room, and
///   the write waits for the pass that deletes them.
///
/// Replaced: the state says so ([`EscrowState::replaced_at`]) and nothing
/// is written at the address until an escrow is found standing there
/// again (another device with the same words wrote it: the key is the
/// account's after all). `true` when the escrow was written.
async fn write_vanished(
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    rk: &RecoveryKey,
    plain: &Plain,
    state: &EscrowState,
) -> Result<bool, CloudError> {
    // The time it was first learnt; a look that finds the same again
    // keeps it. No write is owed from here on, and the state is of what
    // this device would write: the passes between the daily looks ask
    // nothing of an address where nothing is to be written.
    let replaced = |state: &EscrowState| EscrowState {
        replaced_at: state.replaced_at.or(now().ok()),
        write_pending: false,
        fingerprint: fingerprint_of(plain),
        ..state.clone()
    };
    let superseded = crate::social::load(boxed)
        .await?
        .is_some_and(|t| t.stale && t.stale_reason == Some(crate::social::StaleReason::Superseded));
    if superseded {
        eprintln!("cloud: the escrow of this device's words is gone and its trusted people were dealt anew elsewhere: the words were replaced");
        save_state(boxed, &replaced(state)).await?;
        return Ok(false);
    }
    let mut own: Vec<String> = crate::reissue::load_retired(boxed).await?.into_iter().filter(|r| !r.deleted).map(|r| r.address).collect();
    if let Some(pending) = crate::reissue::load_pending(boxed).await? {
        own.push(pending.address);
    }
    own.retain(|address| *address != state.address);
    own.dedup();
    let keep = match own.as_slice() {
        [] => None,
        [one] => Some(one.as_str()),
        _ => {
            return Err(CloudError::new(
                words::ESCROW_NOT_STORED,
                "the escrow in force is gone and two older ones of this device stand: it is written once they are deleted",
            ))
        }
    };
    // Nothing stood there at the look: written only while nothing does.
    let words = PutWords { alone: true, keep, was: Some(Was::Nothing), ..PutWords::default() };
    match upload_with(store, boxed, rk, plain, words).await {
        Ok(()) => Ok(true),
        Err(e) if e.is(words::ESCROW_EXISTS) => {
            eprintln!("cloud: the escrow of this device's words is gone and another one of the account stands: the words were replaced");
            save_state(boxed, &replaced(state)).await?;
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Writes the escrow when its fields changed since the last write by this
/// device, or when it was never written: `true` when a `PUT` was made. The
/// state of the write goes to the box.
pub async fn ensure_uploaded(
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    rk: &RecoveryKey,
    plain: &Plain,
) -> Result<bool, CloudError> {
    let address = address_of(rk)?;
    let print = fingerprint_of(plain);
    if let Some(state) = load_state(boxed).await? {
        if state.address == address && state.fingerprint == print && !state.write_pending {
            // The same object; why the secret is not in it may have
            // changed its word (no share known → shares issued).
            if state.pq_withheld.as_deref() != plain.withheld {
                let state = EscrowState { pq_withheld: plain.withheld.map(str::to_string), ..state };
                save_state(boxed, &state).await?;
            }
            return Ok(false);
        }
    }
    upload(store, boxed, rk, plain).await?;
    Ok(true)
}

/// The same object as the state knows: only the word of why the secret
/// is not in it may have changed (no share known → shares issued).
async fn settle_word(boxed: &dyn LockBox, state: &EscrowState, plain: &Plain) -> Result<(), CloudError> {
    if state.pq_withheld.as_deref() == plain.withheld {
        return Ok(());
    }
    let state = EscrowState { pq_withheld: plain.withheld.map(str::to_string), ..state.clone() };
    save_state(boxed, &state).await
}

/// §4, «перезаписывается при любом изменении поля»: writes the escrow again
/// when a field of this device changed since the last write — the lock
/// was set, changed or reset, the binding of sync changed, the
/// post-quantum secret of the account was made, taken or made anew, shares
/// of the key went out — after a look at what stands at the address
/// ([`write`]). With `force` the look is made although nothing changed
/// here (the daily check). Nothing while the recovery is not set up on
/// this device. `true` when a `PUT` was made.
pub async fn refresh(
    sources: &Sources<'_>,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    force: bool,
) -> Result<bool, CloudError> {
    write(sources, store, boxed, force, None).await
}

/// [`refresh`] before the first share of the key in force leaves this
/// device for `n` trusted people, `k` of them enough: the look is made
/// whatever the box says, and the escrow that is written names the numbers
/// already, so that another device with the same words reads «shares are
/// out» from then on.
///
/// `hybrid`: every share of the set is to leave in a hybrid wrap
/// (`Social::set_form`, cloud-recovery.md 8.7). Then the key is marked as
/// one whose shares are all hybrid, and its escrow carries the secret of a
/// holder all the same, unless the key is a classical one already.
/// Otherwise it is refused with [`words::REISSUE_FIRST`] when an escrow
/// with the post-quantum secret of the account ever stood under this key
/// (decision D25) — by what this device wrote or read before, or by what
/// the look finds now: then nothing is written, the key is not marked, and
/// no share may leave; and else the key is marked as a classical one
/// before its escrow is sealed, so that the escrow never carries the
/// secret from then on.
pub async fn refresh_announcing(
    sources: &Sources<'_>,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    k: u8,
    n: u8,
    hybrid: bool,
) -> Result<bool, CloudError> {
    write(sources, store, boxed, true, Some(Announce { k, n, hybrid })).await
}

/// A set of shares about to leave ([`refresh_announcing`]).
#[derive(Debug, Clone, Copy)]
struct Announce {
    k: u8,
    n: u8,
    /// Every share of it in a hybrid wrap.
    hybrid: bool,
}

/// The one way an escrow of the key in force is written (§4, «Чтение
/// перед записью»):
///
/// 1. what this device would write as it stands; when that is what its
///    last write (or read) was and nobody asked to compare, nothing is
///    done and nothing is asked of the network — except by a device that
///    is to be confirmed, which looks every time: the escrow may hold the
///    secret it lacks;
/// 2. the look ([`look`]) and what it teaches ([`learn`]): the shares, the
///    numbers of the trusted people, a secret to take;
/// 3. the plaintext by the one rule ([`plain_of`]), with the numbers of
///    the trusted people of this device, or those that stand there when it
///    has none (0 of 0 once it turned its own off);
/// 4. a `PUT` when nothing stands there, or when what stands differs from
///    the plaintext; else the state takes what stands as written.
///
/// An escrow that carries a secret is so replaced by one that carries
/// none only on purpose: by a holder of a later generation, by a holder
/// under a key marked as one whose shares are out, or when the record of
/// the account called it stale. Shares are never issued under a key whose
/// escrow carried the secret (`announce`, decision D25:
/// [`refresh_announcing`]), so the second happens only to a device that
/// learns of shares it did not know (another device issued them, a key of
/// before the count). An object the key does not open is written over
/// only by a device that cannot lose a secret by it ([`may_heal`]). The
/// messenger is told what the escrow carries now ([`note`]).
/// Whether shares of the words at `address` that may rebuild them are, or
/// may be, out ([`shares_reach`]), told to the vault: its status reads it
/// for its remedy (eleventh review, 2), and under such words the key of
/// the vault `vault_id` is within reach round its passphrase (§14.5,
/// decision Р3). The storage key is within reach of the shares only under
/// a key whose shares are not all hybrid (cloud-recovery.md 8.7): whoever
/// recorded hybrid shares cannot rebuild the key — nor is the remedy held
/// back by them (№12 of the review of 2026-12-12).
async fn note_shares(sources: &Sources<'_>, boxed: &dyn LockBox, address: &str, vault_id: Option<&str>) -> Result<(), CloudError> {
    let out = shares_reach(boxed, address).await?;
    crate::vault::note_shares(sources.db, address, out).await;
    if let (true, Some(vault_id)) = (out, vault_id) {
        crate::vault::note_exposed(sources.db, vault_id, crate::vault::exposed::ESCROW_SHARES).await;
    }
    Ok(())
}

/// Trusted people this device was told of by nothing under its words,
/// set up by an app from before version 2 of the escrow. Such an app
/// sends its shares in NIP-44 wraps and says so in an escrow of version 1
/// — which the server refuses over an escrow of version 2
/// (`spec/vstore.md` §8): nothing under the words would tell, and the
/// secret would stay in an escrow whose key is with other people (the
/// third review of the branch, M4).
///
/// The mark it leads to is for good and keeps the secret out of the
/// escrow of every device with these words, so it is made on all of this
/// and nothing less (the fourth review, MJ1):
///
/// - a pass that compares with the server (`force`: the daily check, the
///   step of a deletion), with the server of the account at hand;
/// - this device keeps no set of its own, and its mark of the key at
///   `address` says that no share was issued;
/// - the account kept in the box is of the identity in use and says
///   «configured, with no deal» — and so does the server **asked now**
///   (the answer is kept): a kept answer is up to a day old, and people
///   turned off since are not people;
/// - **no deal**: every app that deals shares since `recovery.deal`
///   exists records the deal of its set (`spec/cloud-api.md` 5.1), and
///   such an app says of its shares in the escrow itself; a config
///   without one is of an app from before. A set made for words issued
///   anew for the trusted people (decision D25) has its deal, and the
///   devices still on the words before take nothing from it. A server
///   from before 0.4.2 names no deal at all: there the rest decides.
///
/// And then, in [`write_once`]: the escrow at the address is read now,
/// whatever the state knows ([`Standing::Read`] — words whose escrow is
/// gone are words retired, and an object that does not open says
/// nothing), and what it says of the shares is taken first
/// ([`mark_read`]); only an escrow that stands, opens and names no
/// trusted people leaves the word of the account. The key is then one
/// whose shares went classically as far as the secret goes
/// ([`WITHHELD_ACCOUNT`]): the secret leaves the escrow at this write.
/// The status does not call the object that stood exposed for it.
async fn configured_elsewhere(sources: &Sources<'_>, boxed: &dyn LockBox, address: &str) -> Result<bool, CloudError> {
    let Some(api) = sources.api else {
        return Ok(false);
    };
    if shares_of(boxed, address).await? != Shares::Never {
        return Ok(false);
    }
    // Words found retired once: the object there since is this device's.
    if load_marks(boxed).await?.iter().any(|m| m.address == address && m.gone) {
        return Ok(false);
    }
    let Ok(me) = sources.signer.pubkey().await else {
        return Ok(false);
    };
    // The box keeps the account of the identity before until the server
    // answers for this one.
    let said = |npub: &str, trusted: Option<bool>, deal: Option<&str>| npub == me && trusted == Some(true) && deal.is_none();
    match crate::account::read(boxed).await? {
        Some(kept) if said(&kept.npub, kept.trusted, kept.deal.as_deref()) => {}
        _ => return Ok(false),
    }
    // A server that does not answer now says nothing: the next pass asks.
    let Ok(Some(account)) = crate::account::refresh(api, boxed).await else {
        return Ok(false);
    };
    let recovery = account.recovery.as_ref();
    Ok(said(&account.npub, recovery.map(|r| r.configured), recovery.and_then(|r| r.deal.as_deref())))
}

async fn write(
    sources: &Sources<'_>,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    force: bool,
    announce: Option<Announce>,
) -> Result<bool, CloudError> {
    // What new words would carry is known here without the network: the
    // screen hears it before the look, which may wait on the storage.
    note(sources, boxed).await;
    let written = write_once(sources, store, boxed, force, announce).await;
    // The look may teach that shares are out (another device with the
    // same words issued them), and an announce marks them: told again
    // after the write, and after its refusals too (twelfth review, 1).
    if let Ok(Some(rk)) = load_rk(boxed).await {
        let vault_id = veydan_sync_host::config::load_binding(sources.db).await.map(|b| b.vault_id);
        if let Ok(address) = address_of(&rk) {
            if let Err(e) = note_shares(sources, boxed, &address, vault_id.as_deref()).await {
                eprintln!("cloud: the shares of the words were not told to the vault: {e}");
            }
        }
    }
    // And again whatever the write came to: a write refused told it
    // nothing before, and the screen offered new words that would carry
    // no secret either (rows 276, 277 of §11 of internal/pq-plan.md). The
    // same word again tells the screen nothing.
    note(sources, boxed).await;
    written
}

/// How often a write that found the escrow changed since its look
/// ([`words::ESCROW_CHANGED`]) looks again before it is left to the next
/// pass.
const LOOKS: usize = 3;

/// One look at the escrow and the write it calls for ([`write_look`]).
/// The write is made only over what the look saw: when another device
/// wrote there in between, the storage refuses it and the device looks
/// again — what it decided over is no longer what stands. So a device
/// that holds the secret and knows of no share does not write the
/// secret over the escrow by which another device, a moment ago, said
/// that shares of these words are leaving.
async fn write_once(
    sources: &Sources<'_>,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    force: bool,
    announce: Option<Announce>,
) -> Result<bool, CloudError> {
    let mut written = write_look(sources, store, boxed, force, announce).await;
    for _ in 1..LOOKS {
        match &written {
            // What stands there now is not what the state knows: the
            // look reads it.
            Err(e) if e.is(words::ESCROW_CHANGED) => written = write_look(sources, store, boxed, force, announce).await,
            _ => break,
        }
    }
    written
}

async fn write_look(
    sources: &Sources<'_>,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    force: bool,
    announce: Option<Announce>,
) -> Result<bool, CloudError> {
    let Some(rk) = load_rk(boxed).await? else {
        return Ok(false);
    };
    let address = address_of(&rk)?;
    of_another_identity(sources, boxed, &address).await?;
    let state = load_state(boxed).await?.filter(|s| s.address == address);
    if announce.is_some_and(|a| !a.hybrid) {
        // Decision D25, by what this device knows already: nothing is
        // asked of anybody and nothing written.
        refuse_shares_of_a_key_that_carried(boxed, &address).await?;
    }
    let generation = load_generation(boxed).await?;
    // A stale set says nothing of the numbers (row 123 of the plan):
    // another device set the people up above it, or turned them off, and
    // the escrow keeps what stands there, not the numbers of a set nobody
    // holds the shares of.
    let own = crate::social::load(boxed).await?.filter(|t| !t.stale).map(|t| (t.k, t.n));
    let numbers = |there: Option<(u8, u8)>| {
        announce.map(|a| (a.k, a.n)).or(own).unwrap_or_else(|| match &state {
            Some(s) if s.numbers_off => (0, 0),
            Some(s) => there.unwrap_or((s.recovery_k, s.recovery_n)),
            None => there.unwrap_or((0, 0)),
        })
    };
    let params = |(k, n): (u8, u8)| RecoveryParams { k, n, generation };
    let mut base = gather(sources, generation, params(numbers(None))).await?;

    // 1. By what this device knows.
    let held = held_of(sources).await?;
    // A device to be confirmed under a key whose escrow carries the secret
    // with shares out writes nothing of its own (R6), but it looks first:
    // the escrow may hold the secret it is to take (finding 2). No draft:
    // changed, look.
    let mut unsettled = false;
    let draft = match plain_of(sources, boxed, &address, base.clone(), false).await {
        Ok(draft) => Some(draft),
        Err(e) if e.is(pq_code::NEEDS_CONFIRM) && matches!(held, PqHeld::Unconfirmed { .. }) => None,
        // A secret the account has not settled on yet is written into
        // nothing, and the other fields are written all the same
        // ([`plain_unsettled`]). The draft is what goes over an object
        // this device knows to carry no secret; one that carries a secret
        // is read first, and only when another field changed. The look
        // goes on either way: the escrow may hold the secret the account
        // does settle on.
        Err(e) if e.is(pq_code::UNSETTLED) => {
            unsettled = true;
            match &state {
                Some(s) if s.pq_generation == 0 => plain_unsettled(boxed, &address, base.clone(), None).await.ok(),
                _ => None,
            }
        }
        Err(e) => return Err(e),
    };
    // The escrow carries the key of the sync vault whatever it does with
    // the secret (§14.5, decision Р3): under a key whose shares are, or
    // may be, with other people that key is within reach round the
    // passphrase of the vault, and the vault is told so.
    note_shares(sources, boxed, &address, Some(&base.sync.vault_id)).await?;
    let unchanged = match (&state, &draft) {
        (Some(s), Some(draft)) => s.fingerprint == fingerprint_of(draft),
        // The object carries a secret that stays as it stands: changed
        // when a field beside it did.
        (Some(s), None) if unsettled && s.pq_generation > 0 => {
            s.base_fingerprint.as_deref() == Some(fingerprint(&base).as_str())
        }
        _ => false,
    };
    // A state of an older build has no sha256 to compare by: as before,
    // it is not compared, and nothing is read for it alone.
    let comparable = state.as_ref().is_some_and(|s| s.sealed_sha256.is_some());
    let looks = force || unsettled || matches!(held, PqHeld::Unconfirmed { .. });
    // Before shares leave the look is made whatever the state says: the
    // key is marked only after it.
    let owed = state.as_ref().is_some_and(|s| s.write_pending);
    // Trusted people the server knows of and nothing here does: looked
    // at, and read, whatever the state says ([`configured_elsewhere`]).
    let elsewhere = force && announce.is_none() && configured_elsewhere(sources, boxed, &address).await?;
    if announce.is_none() && unchanged && !owed && !(looks && comparable) && !elsewhere {
        if let (Some(state), Some(draft)) = (&state, &draft) {
            settle_word(boxed, state, draft).await?;
            note_known(sources, boxed, state, draft).await;
        }
        note(sources, boxed).await;
        crate::vault::note_escrow(sources.db, &base.sync.vault_id).await;
        // What stands is the draft, to the secret: noted as the copy it
        // is. An object that keeps a secret this device did not read now
        // (`draft` none) stays noted as it was.
        if let Some(draft) = &draft {
            let mark = mark_of(sources, draft).await;
            crate::vault::note_escrow_secret(sources.db, &base.sync.vault_id, draft.pq_generation(), mark).await;
        }
        return Ok(false);
    }

    // 2. What stands there.
    let open = may_open(sources, state.as_ref(), &held) && !crate::link::confirming(sources.db).await;
    if open && tried_lately(store, &address, state.as_ref(), &held).await? {
        return Err(not_yet());
    }
    // The secret that stays in an object written again is read from it:
    // once for a changed field, never for the look alone (each read is a
    // card on every device of the owner).
    let keeps = unsettled && (!unchanged || owed) && state.as_ref().is_some_and(|s| s.pq_generation > 0);
    // The notes of the vault: an object another device with these words
    // wrote, which holds the draft but for the vault and the lock, is
    // known without a read (R4-1); a write leaves its own.
    let notes = Notes::of(sources.db).await;
    let wants = open || elsewhere || keeps;
    let with = match (&notes, &draft, wants) {
        (Some(notes), Some(draft), false) => Some((notes, draft)),
        _ => None,
    };
    let (standing, noted) = look_noted(store, &rk, state.as_ref(), wants, with).await?;
    if elsewhere && matches!(standing, Standing::Nothing) {
        // Nothing under the words while the account tells of trusted
        // people: remembered before this pass writes there again.
        mark_gone(boxed, &address).await?;
    }
    if let Standing::Unopened(sha256) = &standing {
        // An object the key does not open is written over only by a
        // device that cannot lose a secret by it.
        may_heal(sources, boxed, state.as_ref(), sha256).await?;
    }
    let learned = learn(sources, boxed, &address, &standing, state.as_ref()).await?;
    // What was read is remembered when the write is refused, so that it
    // is not read again for the same answer.
    // A failure again for the same object and record waits longer
    // (third review, 10); the write owed stays owed (9).
    let record = record_of(&held);
    let seen = |learned: &Learned| match &standing {
        Standing::Read(there, sha256) => {
            let again = state.as_ref().filter(|s| {
                s.pq_tried_at.is_some() && s.pq_tried_record == Some(record) && s.sealed_sha256.as_deref() == Some(sha256.as_str())
            });
            let failed = learned.failed.is_some();
            Some(EscrowState {
                numbers_off: state.as_ref().is_some_and(|s| s.numbers_off),
                pq_refused_at: learned.refused_at,
                pq_stale_at: learned.stale_at,
                pq_tried_at: failed.then(|| now().ok()).flatten(),
                pq_tried_record: failed.then_some(record),
                pq_tried_times: if failed { again.map_or(1, |s| s.pq_tried_times.saturating_add(1)) } else { 0 },
                write_pending: owed,
                ..match &noted {
                    Some(noted) => noted.state(address.clone(), there),
                    None => state_of(address.clone(), there, sha256.clone()),
                }
            })
        }
        _ => None,
    };
    if let Some(e) = &learned.failed {
        if let Some(seen) = seen(&learned) {
            save_state(boxed, &seen).await?;
        }
        return Err(e.clone());
    }
    if let Some(announce) = announce {
        // Decision D25 again, by what the look found, for a set with a
        // share that leaves NIP-44: another device with the same words may
        // have put the secret there. Only then is the key marked as one
        // whose shares are out, and how they go, before the escrow that
        // says so is sealed and before any share exists.
        if !announce.hybrid {
            if let Err(e) = refuse_shares_of_a_key_that_carried(boxed, &address).await {
                if let Some(seen) = seen(&learned) {
                    save_state(boxed, &seen).await?;
                    note(sources, boxed).await;
                }
                return Err(e);
            }
        }
        mark_set(boxed, &address, announce.hybrid).await?;
    }

    // The escrow in force was read now and did not tell of the shares
    // the server knows of: an app of before issued them, and its escrow
    // that would say so was refused ([`configured_elsewhere`]).
    if elsewhere && matches!(standing, Standing::Read(..)) && shares_of(boxed, &address).await? == Shares::Never {
        let say = Marked { issued: true, classical: Some(WITHHELD_ACCOUNT), ..Marked::default() };
        mark(boxed, &address, say).await?;
    }

    // 3. The plaintext, under the generation another device with the
    // same words dealt above this one's, when the look found it (round 8,
    // 6).
    let generation = load_generation(boxed).await?;
    base.generation = generation;
    base.recovery = RecoveryParams { generation, ..params(numbers(learned.numbers)) };
    let plain = match plain_of(sources, boxed, &address, base.clone(), learned.live_unheld).await {
        Ok(plain) => Ok(Some(plain)),
        Err(e) if e.is(pq_code::UNSETTLED) => match &standing {
            Standing::Read(there, _) => plain_unsettled(boxed, &address, base, Some(there)).await.map(Some),
            // Known to carry no secret.
            Standing::Known if state.as_ref().is_some_and(|s| s.pq_generation == 0) => {
                plain_unsettled(boxed, &address, base, None).await.map(Some)
            }
            // Known to carry a secret, and no field beside it changed
            // (it was read above otherwise): it stands as it is.
            Standing::Known => Ok(None),
            Standing::Nothing => plain_unsettled(boxed, &address, base, None).await.map(Some),
            // An object the key does not open is healed by a holder by
            // right alone ([`may_heal`] let a device of an account
            // without a record through, which this one is not).
            Standing::Unopened(_) => Err(e),
        },
        Err(e) => Err(e),
    };
    let plain = match plain {
        Ok(Some(plain)) => plain,
        Ok(None) => {
            note(sources, boxed).await;
            return Ok(false);
        }
        Err(e) => {
            if let Some(seen) = seen(&learned) {
                save_state(boxed, &seen).await?;
                note(sources, boxed).await;
            }
            return Err(e);
        }
    };

    // 4. The write, when what stands is not this.
    let put = owed || match (&standing, &state) {
        (Standing::Nothing | Standing::Unopened(_), _) | (Standing::Known, None) => true,
        (Standing::Known, Some(state)) => state.fingerprint != fingerprint_of(&plain),
        (Standing::Read(there, _), _) => {
            noted.as_ref().map_or_else(|| fingerprint_of(there), |noted| noted.print().to_string()) != fingerprint_of(&plain)
        }
    };
    // What the write is decided over: the storage makes it only while
    // that still stands (an answer of a `HEAD` without an `ETag` names
    // nothing to compare by).
    let known = state.as_ref().and_then(|s| s.sealed_sha256.clone());
    let was = match &standing {
        Standing::Nothing => Some(Was::Nothing),
        Standing::Unopened(sha256) | Standing::Read(_, sha256) => Some(Was::Record(sha256)),
        Standing::Known => known.as_deref().map(Was::Record),
    };
    let put = match (&standing, &state) {
        // Gone from where this device wrote or read it: written again
        // only by a device whose key is still the account's.
        (Standing::Nothing, Some(state)) => {
            if !write_vanished(store, boxed, &rk, &plain, state).await? {
                // The words of this device were replaced on another one:
                // no escrow of them stands, so no share of them leaves,
                // and nothing is told of an escrow that is not there —
                // the messenger forgets what it was told of it ([`note`]).
                note(sources, boxed).await;
                if announce.is_some() {
                    return Err(CloudError::new(
                        words::ISSUED_ELSEWHERE,
                        "the words of this device were replaced on another device: no share of them is issued",
                    ));
                }
                return Ok(false);
            }
            true
        }
        _ if put => {
            upload_over(store, boxed, &rk, &plain, was, notes.as_ref()).await?;
            true
        }
        _ => false,
    };
    if !put {
        match (standing, &state) {
            (Standing::Read(there, sha256), _) => {
                // The same fields as stand there: theirs is the write.
                let mut seen = plain.clone();
                seen.base.created_at = there.base.created_at;
                save_state(boxed, &state_of(address.clone(), &seen, sha256.clone())).await?;
                if noted.is_some() {
                    // Known by its note: the vault it names is the draft's.
                    crate::vault::note_escrow_standing(sources.db, &address, &sha256, Some(&plain.base.sync.vault_id)).await;
                }
            }
            (Standing::Nothing, _) => {}
            (_, Some(state)) => {
                settle_word(boxed, state, &plain).await?;
                if let Some(now_state) = load_state(boxed).await? {
                    note_known(sources, boxed, &now_state, &plain).await;
                }
                if state.replaced_at.is_some() {
                    // An escrow stands at the address again: the key is
                    // the account's after all.
                    if let Some(now_state) = load_state(boxed).await? {
                        save_state(boxed, &EscrowState { replaced_at: None, ..now_state }).await?;
                    }
                }
            }
            _ => {}
        }
    }
    note(sources, boxed).await;
    // The escrow names this vault now: the deletion of the vault before a
    // re-creation waits for it (cloud-recovery.md 14.3, fourth review).
    crate::vault::note_escrow(sources.db, &plain.base.sync.vault_id).await;
    let mark = mark_of(sources, &plain).await;
    crate::vault::note_escrow_secret(sources.db, &plain.base.sync.vault_id, plain.pq_generation(), mark).await;
    Ok(put)
}

/// What names the key of the secret `plain` carries
/// ([`PqAccount::key_mark`]); none without a secret, or from a messenger
/// that gives no mark.
async fn mark_of(sources: &Sources<'_>, plain: &Plain) -> Option<String> {
    let pq = plain.pq.as_ref()?;
    let carried = veydan_shell::seams::PqCarried { generation: pq.generation(), secret: Zeroizing::new(*pq.secret()) };
    sources.pq?.key_mark(&carried).await.ok().flatten()
}

/// Tells the messenger what the escrow of this device carries of the
/// post-quantum secret, as the state of the last write has it: for the
/// screen that warns before a logout, and the card of this device. Best
/// effort; nothing without the seam or before a write.
///
/// Words of this device replaced on another device
/// ([`EscrowState::replaced_at`]): the state is of an escrow that no
/// longer stands, and the words in force are another device's — the
/// messenger is told that nothing is known here of them
/// ([`PqAccount::escrow_replaced`]), never the generation of the words
/// before. Else a computer that wrote the words of 5.2 without the secret
/// went on saying «the words do not carry it» over the words with the
/// secret the phone issued since, and its screen asked for new words that
/// would replace those (№3 of the review of 2026-12-12, the review of the
/// seams). A look that finds the escrow of this device standing again
/// takes the mark back, and the next note tells the generation again.
///
/// The word of why ([`told_withheld`]) is, on a device that holds the
/// secret, the one a write of now and new words issued now would go by,
/// not the one of the last write: told on every look and every write,
/// refused or not, before the first write since the protection.
pub async fn note(sources: &Sources<'_>, boxed: &dyn LockBox) {
    let (Some(pq), Ok(Some(state))) = (sources.pq, load_state(boxed).await) else {
        return;
    };
    let told = match state.replaced_at {
        Some(_) => pq.escrow_replaced().await,
        None => {
            let withheld = match told_withheld(sources, boxed, &state).await {
                Ok(word) => word,
                Err(e) => {
                    eprintln!("cloud: what new words would carry is not known: {e}");
                    state.pq_withheld.clone()
                }
            };
            pq.escrow_noted(state.pq_generation, withheld.as_deref()).await
        }
    };
    if let Err(e) = told {
        eprintln!("cloud: the messenger was not told what the escrow carries: {e}");
    }
}

/// The word of why [`note`] tells beside the generation. A device that
/// holds no secret of its own: the word of the last write, as before. A
/// holder: why the escrow under the words in force leaves the secret out
/// ([`shares_withhold`], as a write of now and `cloud_recovery_status`
/// decide — the state of a write from before the protection has none,
/// rows 276, 277 of §11 of internal/pq-plan.md), and then what new words
/// would do ([`new_words_withhold`]): [`WITHHELD_SHARES`] when they would
/// leave it out for the shares too, so the screen offers the key backup
/// and never words that carry nothing; no word where they would carry it
/// though the words in force do not for their shares (trusted people
/// turned off, step 1 of the four steps; words «for the trusted people»
/// whose set never came), so the screen offers new words; the word in
/// force otherwise. Nothing where the words in force carry it.
async fn told_withheld(
    sources: &Sources<'_>,
    boxed: &dyn LockBox,
    state: &EscrowState,
) -> Result<Option<String>, CloudError> {
    let held = held_of(sources).await?;
    if !matches!(held, PqHeld::Secret(_)) {
        return Ok(state.pq_withheld.clone());
    }
    let address = match load_rk(boxed).await? {
        Some(rk) => address_of(&rk)?,
        None => state.address.clone(),
    };
    let Some(in_force) = shares_withhold(boxed, &address).await? else {
        return Ok(None);
    };
    Ok(match new_words_withhold(&held, sources.notes, boxed).await? {
        Some(WITHHELD_SHARES) => Some(WITHHELD_SHARES.to_string()),
        _ if in_force == WITHHELD_SHARES => None,
        _ => Some(in_force.to_string()),
    })
}

/// The daily check of §4: what this device would write is gathered first
/// (so the lock must be open), then the object in vstore is compared by
/// `HEAD` with the one this device wrote or read last. Another one is read, and what
/// it teaches is taken ([`write`]: the shares, the numbers, a secret this
/// device lacks); it is written again only when it differs from what this
/// device would write, and one that is gone is written again. `true` when
/// a `PUT` was made; nothing without a write to compare with.
pub async fn check(
    sources: &Sources<'_>,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
) -> Result<bool, CloudError> {
    if load_state(boxed).await?.is_none() {
        return Ok(false);
    }
    refresh(sources, store, boxed, true).await
}

#[cfg(test)]
pub(crate) mod testing {
    //! A fake of `/vault/v1/escrow/` behind the `VaultHosts` seam, and a
    //! box in memory: what the store and the flows are tested against
    //! without a network.

    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use veydan_shell::seams::WireEvent;

    /// The escrows of one account as the hosts of one bucket hold them,
    /// and the rules of vstore 0.4.2 over them (vstore.md §8): the one
    /// place every fake of vstore in this crate takes them from
    /// ([`FakeVstore`], `crate::fake`), so that no test passes on half a
    /// server. `order`: the addresses as they were first written.
    pub mod rules {
        use std::collections::HashMap;

        use super::sha256_hex;

        /// The oldest first; one a test put there by hand is older than
        /// every one written.
        fn settle(objects: &HashMap<String, Vec<u8>>, order: &mut Vec<String>) {
            order.retain(|known| objects.contains_key(known));
            let mut unlisted: Vec<String> = objects.keys().filter(|known| !order.contains(known)).cloned().collect();
            unlisted.sort();
            unlisted.append(order);
            *order = unlisted;
        }

        /// The highest version the writer reads (`x-escrow-reads`; 1
        /// without the header), and whether `there` is above it.
        fn newer(there: &[u8], reads: Option<&str>) -> bool {
            let reads = reads.and_then(|v| v.trim().parse::<u8>().ok()).unwrap_or(1);
            there.first().is_some_and(|version| *version > reads)
        }

        /// `PUT <id>?<query>`: the status and, for a refusal, its code.
        /// `200`, `201` and `502` leave the body stored (`502 storage`:
        /// words confirmed whose other records could not be removed,
        /// `fail_delete`).
        pub fn put(
            objects: &mut HashMap<String, Vec<u8>>,
            order: &mut Vec<String>,
            fail_delete: bool,
            id: &str,
            query: &str,
            reads: Option<&str>,
            body: &[u8],
        ) -> (u16, &'static str) {
            let word = |name: &str| query.split('&').find_map(|word| word.strip_prefix(name)).map(str::to_string);
            let alone = query.split('&').any(|word| word == "alone=1");
            let replace = query.split('&').any(|word| word == "replace=1");
            let keep = word("keep=");
            let over: Option<Vec<String>> =
                word("over=").map(|ids| ids.split(',').filter(|id| !id.is_empty()).map(str::to_string).collect());
            settle(objects, order);
            let stood = objects.get(id);
            // A record the app does not read is not replaced by it.
            if stood.is_some_and(|there| newer(there, reads)) {
                return (409, "escrow_newer");
            }
            // Nor one it did not look at.
            if let Some(was) = word("was=") {
                let same = match stood {
                    Some(there) => was == sha256_hex(there),
                    None => was == "none",
                };
                if !same {
                    return (412, "escrow_changed");
                }
            }
            let fresh = stood.is_none();
            let others: Vec<String> = order.iter().filter(|known| known.as_str() != id).cloned().collect();
            // Nor is a new address written beside one, or one removed.
            if (fresh || replace) && others.iter().any(|known| newer(&objects[known], reads)) {
                return (409, "escrow_newer");
            }
            let kept = |known: &String| keep.as_deref() == Some(known.as_str());
            if fresh && alone && others.iter().any(|known| !kept(known)) {
                return (409, "escrow_exists");
            }
            // A write that names the escrow it knows replaces nothing,
            // unless it says so.
            if fresh && keep.is_some() && !replace && others.len() >= 2 {
                return (409, "escrow_full");
            }
            // And then only what the app saw.
            if let (true, Some(over)) = (replace, &over) {
                if others.iter().any(|known| !kept(known) && !over.contains(known)) {
                    return (409, "escrow_unseen");
                }
            }
            objects.insert(id.to_string(), body.to_vec());
            if fresh {
                order.push(id.to_string());
            }
            if replace {
                // Words confirmed: every other escrow goes but the one to
                // keep — also when the address was written before. One
                // that cannot be removed fails the request, the new one
                // written.
                if fail_delete && others.iter().any(|known| !kept(known)) {
                    return (502, "storage");
                }
                order.retain(|known| {
                    let stays = known == id || kept(known);
                    if !stays {
                        objects.remove(known);
                    }
                    stays
                });
            } else if fresh {
                // A request without the words: a third address replaces
                // the newer of the two.
                while order.len() > 2 {
                    let gone = order.remove(order.len() - 2);
                    objects.remove(&gone);
                }
            }
            (if fresh { 201 } else { 200 }, "")
        }

        /// `DELETE <id>`: `204`, `404`, or `409 escrow_newer` for a
        /// record the app does not read.
        pub fn delete(objects: &mut HashMap<String, Vec<u8>>, id: &str, reads: Option<&str>) -> (u16, &'static str) {
            match objects.get(id) {
                Some(there) if newer(there, reads) => (409, "escrow_newer"),
                Some(_) => {
                    objects.remove(id);
                    (204, "")
                }
                None => (404, "not_found"),
            }
        }

        /// `"escrow"` of `GET /vault/v1/usage?escrow=1` (§6): the fake is
        /// the bucket every host of it shares.
        pub fn held(objects: &HashMap<String, Vec<u8>>, order: &mut Vec<String>) -> serde_json::Value {
            settle(objects, order);
            serde_json::json!({ "records": order.len(), "ids": order.clone(), "across_hosts": true })
        }
    }

    /// vstore's escrow table, in memory: `PUT`/`HEAD`/`DELETE` by the
    /// identity, `GET` by the key whose sha256 is the address (vstore.md §8).
    #[derive(Default)]
    pub struct FakeVstore {
        pub objects: Mutex<HashMap<String, Vec<u8>>>,
        pub requests: Mutex<Vec<(String, String)>>,
        pub identity: Mutex<Option<String>>,
        /// Every `DELETE` answers `502 storage`, as a host whose bucket is away.
        pub fail_delete: Mutex<bool>,
        /// Every `HEAD` and `GET` answers `502 storage`.
        pub fail_read: Mutex<bool>,
        /// Every `PUT` answers `403 no_account`.
        pub refuse_put: Mutex<bool>,
        /// Every body a `PUT` ever stored, with its address, in order: what
        /// a storage that keeps a history (or a backup, or a seized disk)
        /// holds whatever was written over or deleted since.
        pub history: Mutex<Vec<(String, Vec<u8>)>>,
        /// The body of a `GET` arrives damaged (its last byte changed)
        /// while the `HEAD` names the object the store holds.
        pub mangle_get: Mutex<bool>,
        /// A `HEAD` answers without an `ETag`.
        pub no_etag: Mutex<bool>,
        /// Every `GET` answers this status with this code, while a `HEAD`
        /// answers as ever: a host that says «later» (`429`), or whose
        /// bucket went away between the two requests (`502`).
        pub refuse_get: Mutex<Option<(u16, &'static str)>>,
        /// The addresses in the order they were first written: vstore
        /// keeps two escrows of an account, and a third address written
        /// without a word replaces the newer of the two
        /// (`ESCROW_PER_NPUB`, vstore.md §8).
        pub order: Mutex<Vec<String>>,
        /// An object put at its address right before the next `PUT`
        /// there is judged: a write of another device between the look
        /// of this one and its write.
        pub before_put: Mutex<Option<(String, Vec<u8>)>>,
        /// An escrow of the account that arrives right before the next
        /// `PUT` with `replace=1` is judged — written by another device
        /// between the look of this one and its replacing write.
        pub before_replace: Mutex<Option<(String, Vec<u8>)>>,
        /// Escrows of the account that go right before the next `PUT`
        /// with `replace=1` is judged: what the replacing write of
        /// another device removed in between.
        pub gone_before_replace: Mutex<Vec<String>>,
        /// Escrows of the account that go right after the next `DELETE`
        /// is answered: the same, while this device removes one by one.
        pub gone_after_delete: Mutex<Vec<String>>,
        /// What another device makes of the account right before the
        /// next `GET /vault/v1/usage` is answered.
        pub before_usage: Mutex<Option<Meanwhile>>,
        /// A vstore before 0.4.2: it does not know the words of a `PUT`
        /// (`alone`, `keep`, `replace`, `over`, `was`) nor the rule of the
        /// version, and does not tell what the account holds
        /// (`GET /vault/v1/usage?escrow=1` answers without `escrow`).
        pub before_the_words: Mutex<bool>,
    }

    /// Words confirmed on another device: the escrows at `gone` go, the
    /// one at `came` (its address, its body) stands.
    pub struct Meanwhile {
        pub gone: Vec<String>,
        pub came: (String, Vec<u8>),
    }

    pub const HOST: &str = "https://media-eu.example.com";

    fn event_of(request: &HttpRequest) -> Option<WireEvent> {
        let auth = request
            .headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case("authorization"))?;
        let encoded = auth.1.strip_prefix("Nostr ")?;
        let json = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).ok()?;
        serde_json::from_slice(&json).ok()
    }

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .filter_map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
            .collect()
    }

    impl FakeVstore {
        /// How many requests of `method` were made so far.
        pub fn count(&self, method: &str) -> usize {
            self.requests.lock().expect("requests").iter().filter(|(m, _)| m == method).count()
        }

        fn answer(&self, request: &HttpRequest) -> HttpResponse {
            let path = request.url.strip_prefix(HOST).unwrap_or_default();
            let knows = !*self.before_the_words.lock().expect("before_the_words");
            if let Some(query) = path.strip_prefix("/vault/v1/usage") {
                return self.usage(request, knows && query == "?escrow=1");
            }
            let target = path.strip_prefix("/vault/v1/escrow/").unwrap_or_default();
            let (id, query) = target.split_once('?').unwrap_or((target, ""));
            let id = id.to_string();
            // A server before the words reads none of them, and lets
            // every app write over every version.
            let reads = request.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(READS_HEADER)).map(|(_, v)| v.as_str());
            let (query, reads) = if knows { (query, reads) } else { ("", Some("255")) };
            self.requests
                .lock()
                .expect("requests")
                .push((request.method.clone(), id.clone()));
            let Some(event) = event_of(request) else {
                return response(401, b"{\"error\":{\"code\":\"auth_invalid\"}}".to_vec());
            };
            if event.tags.first().map(|t| t[1].as_str()) != Some(request.url.as_str()) {
                return response(401, b"{\"error\":{\"code\":\"auth_invalid\"}}".to_vec());
            }
            let mut objects = self.objects.lock().expect("objects");
            match request.method.as_str() {
                "GET" | "HEAD" if *self.fail_read.lock().expect("fail_read") => {
                    response(502, b"{\"error\":{\"code\":\"storage\"}}".to_vec())
                }
                "PUT" if *self.refuse_put.lock().expect("refuse_put") => {
                    response(403, b"{\"error\":{\"code\":\"no_account\"}}".to_vec())
                }
                "GET" if self.refuse_get.lock().expect("refuse_get").is_some() => {
                    let (status, code) = self
                        .refuse_get
                        .lock()
                        .expect("refuse_get")
                        .unwrap_or_default();
                    response(
                        status,
                        format!("{{\"error\":{{\"code\":\"{code}\"}}}}").into_bytes(),
                    )
                }
                "GET" => {
                    let of_key = nip98::hex(&Sha256::digest(unhex(&event.pubkey)));
                    match objects.get(&id) {
                        Some(body) if of_key == id => {
                            let mut body = body.clone();
                            if *self.mangle_get.lock().expect("mangle_get") {
                                if let Some(last) = body.last_mut() {
                                    *last ^= 1;
                                }
                            }
                            response(200, body)
                        }
                        _ => response(404, b"{\"error\":{\"code\":\"not_found\"}}".to_vec()),
                    }
                }
                method => {
                    let identity = self.identity.lock().expect("identity");
                    if identity.as_deref() != Some(event.pubkey.as_str()) {
                        return response(403, b"{\"error\":{\"code\":\"no_account\"}}".to_vec());
                    }
                    match method {
                        "PUT" => {
                            let mut order = self.order.lock().expect("order");
                            let mut racing = self.before_put.lock().expect("before_put");
                            if racing.as_ref().is_some_and(|(address, _)| *address == id) {
                                if let Some((address, raced)) = racing.take() {
                                    self.history.lock().expect("history").push((address.clone(), raced.clone()));
                                    objects.insert(address, raced);
                                }
                            }
                            drop(racing);
                            if query.split('&').any(|word| word == "replace=1") {
                                if let Some((address, came)) = self.before_replace.lock().expect("before_replace").take() {
                                    objects.insert(address, came);
                                }
                                for gone in self.gone_before_replace.lock().expect("gone_before_replace").drain(..) {
                                    objects.remove(&gone);
                                }
                            }
                            let fail_delete = *self.fail_delete.lock().expect("fail_delete");
                            let (status, code) =
                                rules::put(&mut objects, &mut order, fail_delete, &id, query, reads, &request.body);
                            if matches!(status, 200 | 201 | 502) {
                                self.history.lock().expect("history").push((id.clone(), request.body.clone()));
                            }
                            answer_of(status, code)
                        }
                        "HEAD" => match objects.get(&id) {
                            Some(body) => {
                                // vstore.md §8: a strong ETag, the sha256 in quotes.
                                let mut answer = response(200, Vec::new());
                                if !*self.no_etag.lock().expect("no_etag") {
                                    answer
                                        .headers
                                        .push(("etag".into(), format!("\"{}\"", sha256_hex(body))));
                                }
                                answer
                            }
                            None => response(404, Vec::new()),
                        },
                        "DELETE" if *self.fail_delete.lock().expect("fail_delete") => {
                            response(502, b"{\"error\":{\"code\":\"storage\"}}".to_vec())
                        }
                        "DELETE" => {
                            let (status, code) = rules::delete(&mut objects, &id, reads);
                            for gone in self.gone_after_delete.lock().expect("gone_after_delete").drain(..) {
                                objects.remove(&gone);
                            }
                            answer_of(status, code)
                        }
                        _ => response(405, Vec::new()),
                    }
                }
            }
        }

        /// `GET /vault/v1/usage` of the host, by the identity: with
        /// `escrow`, what the account holds now (vstore.md §6).
        fn usage(&self, request: &HttpRequest, escrow: bool) -> HttpResponse {
            self.requests.lock().expect("requests").push((request.method.clone(), "usage".into()));
            let signed = event_of(request).filter(|event| {
                event.tags.first().map(|t| t[1].as_str()) == Some(request.url.as_str())
                    && self.identity.lock().expect("identity").as_deref() == Some(event.pubkey.as_str())
            });
            if request.method != "GET" || signed.is_none() {
                return response(401, b"{\"error\":{\"code\":\"auth_invalid\"}}".to_vec());
            }
            if *self.fail_read.lock().expect("fail_read") {
                return response(502, b"{\"error\":{\"code\":\"storage\"}}".to_vec());
            }
            let mut body = serde_json::json!({ "as_of": 1_796_000_600u64, "host": "eu-1", "layout": 2 });
            if let Some(Meanwhile { gone, came }) = self.before_usage.lock().expect("before_usage").take() {
                let mut objects = self.objects.lock().expect("objects");
                objects.retain(|known, _| !gone.contains(known));
                objects.insert(came.0, came.1);
            }
            if escrow {
                let objects = self.objects.lock().expect("objects");
                body["escrow"] = rules::held(&objects, &mut self.order.lock().expect("order"));
            }
            response(200, body.to_string().into_bytes())
        }
    }

    /// An answer of the rules: a refusal carries its code.
    fn answer_of(status: u16, code: &str) -> HttpResponse {
        match code {
            "" if status == 204 => response(204, Vec::new()),
            "" => response(status, b"{}".to_vec()),
            code => response(status, format!("{{\"error\":{{\"code\":\"{code}\"}}}}").into_bytes()),
        }
    }

    fn response(status: u16, body: Vec<u8>) -> HttpResponse {
        HttpResponse {
            status,
            headers: Vec::new(),
            body,
        }
    }

    impl VaultHosts for FakeVstore {
        fn storage_hosts(&self) -> SeamFuture<'_, Vec<StorageHost>> {
            Box::pin(async {
                Ok(vec![StorageHost {
                    url: format!("{HOST}/vault"),
                    regions: vec!["eu".into()],
                    priority: 1,
                }])
            })
        }
        fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse> {
            Box::pin(async move { Ok(self.answer(&request)) })
        }
    }

    /// A box in memory, open or closed; a `put` of one key can be made to
    /// fail once (`fail_put`), the way a data file does.
    #[derive(Default)]
    pub struct MemoryBox {
        pub values: Mutex<HashMap<String, Vec<u8>>>,
        pub locked: Mutex<bool>,
        pub fail_put: Mutex<Option<String>>,
    }

    impl MemoryBox {
        fn check(&self) -> Result<(), CloudError> {
            if *self.locked.lock().expect("locked") {
                return Err(CloudError::new(code::LOCKED, "the lock is closed"));
            }
            Ok(())
        }
    }

    impl LockBox for MemoryBox {
        fn get<'a>(&'a self, key: &'a str) -> SeamFuture<'a, Option<Zeroizing<Vec<u8>>>> {
            Box::pin(async move {
                self.check()?;
                Ok(self
                    .values
                    .lock()
                    .expect("values")
                    .get(key)
                    .cloned()
                    .map(Zeroizing::new))
            })
        }
        fn put<'a>(&'a self, key: &'a str, value: &'a [u8]) -> SeamFuture<'a, ()> {
            Box::pin(async move {
                self.check()?;
                let mut fail = self.fail_put.lock().expect("fail_put");
                if fail.as_deref() == Some(key) {
                    *fail = None;
                    return Err(CloudError::new(code::STORAGE, "the data file is busy"));
                }
                self.values
                    .lock()
                    .expect("values")
                    .insert(key.to_string(), value.to_vec());
                Ok(())
            })
        }
        fn delete<'a>(&'a self, key: &'a str) -> SeamFuture<'a, ()> {
            Box::pin(async move {
                self.values.lock().expect("values").remove(key);
                Ok(())
            })
        }
    }

    /// A signer over a plain nsec, for the fakes: what `MemorySigner` of
    /// the restore is.
    pub fn signer(nsec: [u8; 32]) -> Arc<dyn Signer> {
        Arc::new(crate::restore::MemorySigner::new(Zeroizing::new(nsec)).expect("key"))
    }

    /// A note of the escrow the module told the messenger: generation,
    /// withheld ([`PqAccount::escrow_noted`]).
    pub type Note = (u32, Option<String>);

    /// The messenger's seam of the post-quantum secret, in memory: what
    /// the device holds, whether it is to be confirmed, what it was told
    /// of the escrow, and the secrets it was handed.
    #[derive(Default)]
    pub struct FakePq {
        /// The secret this device holds: generation and bytes.
        pub secret: Mutex<Option<(u32, [u8; 32])>>,
        /// The generation of the record of an account whose secret this
        /// device does not hold: it is to be confirmed.
        pub unconfirmed: Mutex<Option<u32>>,
        /// What a secret that is brought is refused with.
        pub refuse: Mutex<Option<String>>,
        /// What the module told of its escrow: generation, withheld.
        pub noted: Mutex<Vec<(u32, Option<String>)>>,
        /// Everything the module told of its escrow, in order: a note, or
        /// `None` for «the words of this device were replaced elsewhere»
        /// ([`PqAccount::escrow_replaced`]).
        pub told: Mutex<Vec<Option<Note>>>,
        /// Asked through `look`.
        pub looked: Mutex<u32>,
        /// No relay answers the question of `fresh`.
        pub silent: Mutex<bool>,
        /// A secret that is brought fails on its way (the relays of the
        /// record do not answer).
        pub adopt_fails: Mutex<bool>,
        /// The record of the secret held has not come back yet.
        pub unsettled: Mutex<bool>,
        /// The secret that takes the place of the one held, settled from
        /// its first moment, right before the device answers whether its
        /// secret is settled — after so many such questions answered as
        /// they stood: what a copy of the account brings between the read
        /// of the secret and the question about it.
        pub replaced_by: Mutex<Option<(u32, u32, [u8; 32])>>,
        /// The secrets brought, as they came.
        pub brought: Mutex<Vec<(u32, [u8; 32])>>,
    }

    impl FakePq {
        /// What this messenger names the key of a secret by.
        pub fn mark_of(secret: &[u8; 32]) -> String {
            format!("mark-{}", crate::nip98::hex(&secret[..4]))
        }
        pub fn hold(&self, generation: u32, secret: [u8; 32]) {
            *self.secret.lock().expect("secret") = Some((generation, secret));
            *self.unconfirmed.lock().expect("unconfirmed") = None;
        }
        /// The account has a secret of `generation` that is not here.
        pub fn confirm_needed(&self, generation: u32) {
            *self.unconfirmed.lock().expect("unconfirmed") = Some(generation);
        }
        pub fn last_note(&self) -> Option<(u32, Option<String>)> {
            self.noted.lock().expect("noted").last().cloned()
        }
        /// What the messenger keeps of the escrow now, as the real one
        /// does: the last note, or none once the module said the words of
        /// this device were replaced elsewhere.
        pub fn kept_note(&self) -> Option<Note> {
            self.told.lock().expect("told").last().cloned().flatten()
        }
    }

    impl PqAccount for FakePq {
        fn account(&self) -> SeamFuture<'_, String> {
            Box::pin(async { Ok("ab".repeat(32)) })
        }
        fn held(&self) -> SeamFuture<'_, PqHeld> {
            Box::pin(async move {
                if let Some(record_generation) = *self.unconfirmed.lock().expect("unconfirmed") {
                    return Ok(PqHeld::Unconfirmed { record_generation });
                }
                Ok(match *self.secret.lock().expect("secret") {
                    Some((generation, secret)) => PqHeld::Secret(veydan_shell::seams::PqCarried {
                        generation,
                        secret: Zeroizing::new(secret),
                    }),
                    None => PqHeld::None,
                })
            })
        }
        fn look(&self) -> SeamFuture<'_, PqHeld> {
            *self.looked.lock().expect("looked") += 1;
            self.held()
        }
        fn fresh(&self) -> SeamFuture<'_, Option<PqHeld>> {
            Box::pin(async move {
                if *self.silent.lock().expect("silent") {
                    return Ok(None);
                }
                Ok(Some(self.held().await?))
            })
        }
        fn adopt(&self, pq: veydan_shell::seams::PqCarried) -> SeamFuture<'_, veydan_shell::seams::PqAdopted> {
            Box::pin(async move {
                self.brought.lock().expect("brought").push((pq.generation, *pq.secret));
                if *self.adopt_fails.lock().expect("fails") {
                    return Err(CloudError::new(code::TRANSPORT, "no relay answered"));
                }
                if let Some(word) = self.refuse.lock().expect("refuse").clone() {
                    return Ok(veydan_shell::seams::PqAdopted::Refused(word));
                }
                // As the messenger does after the record of the account.
                if self.unconfirmed.lock().expect("unconfirmed").is_some_and(|record| pq.generation < record) {
                    return Ok(veydan_shell::seams::PqAdopted::Refused(pq_code::STALE.into()));
                }
                self.hold(pq.generation, *pq.secret);
                Ok(veydan_shell::seams::PqAdopted::Installed)
            })
        }
        fn changes(&self) -> SeamFuture<'_, tokio::sync::mpsc::Receiver<()>> {
            Box::pin(async { Ok(tokio::sync::mpsc::channel(1).1) })
        }
        fn escrow_noted<'a>(&'a self, generation: u32, withheld: Option<&'a str>) -> SeamFuture<'a, ()> {
            self.noted.lock().expect("noted").push((generation, withheld.map(str::to_string)));
            self.told.lock().expect("told").push(Some((generation, withheld.map(str::to_string))));
            Box::pin(async { Ok(()) })
        }
        fn escrow_replaced(&self) -> SeamFuture<'_, ()> {
            self.told.lock().expect("told").push(None);
            Box::pin(async { Ok(()) })
        }
        fn settled(&self) -> SeamFuture<'_, bool> {
            Box::pin(async move {
                let brought = {
                    let mut replaced = self.replaced_by.lock().expect("replaced");
                    match replaced.as_mut() {
                        Some((after, ..)) if *after > 0 => {
                            *after -= 1;
                            None
                        }
                        _ => replaced.take(),
                    }
                };
                if let Some((_, generation, secret)) = brought {
                    self.hold(generation, secret);
                    *self.unsettled.lock().expect("unsettled") = false;
                }
                Ok(!*self.unsettled.lock().expect("unsettled"))
            })
        }
        fn settled_as<'a>(&'a self, mark: &'a str) -> SeamFuture<'a, bool> {
            Box::pin(async move {
                let settled = self.settled().await?;
                let held = *self.secret.lock().expect("secret");
                Ok(settled && held.is_some_and(|(_, secret)| Self::mark_of(&secret) == mark))
            })
        }
        fn key_mark<'a>(&'a self, pq: &'a veydan_shell::seams::PqCarried) -> SeamFuture<'a, Option<String>> {
            Box::pin(async move { Ok(Some(Self::mark_of(&pq.secret))) })
        }
    }

    /// An escrow with fixed fields.
    pub fn escrow(nsec: [u8; 32], generation: u32) -> Escrow {
        Escrow {
            npub: veydan_recovery::rk::npub_of(&nsec).expect("npub"),
            created_at: 1_791_012_345,
            generation,
            nsec,
            sync: SyncKeys::cloud("3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c", [0x77; 32]),
            lock: Some(LockKey {
                vault_id: "b1c2d3e4-f5a6-4b7c-8d9e-0f1a2b3c4d5e".into(),
                vault_key: [0x99; 32],
            }),
            recovery: RecoveryParams {
                k: 0,
                n: 0,
                generation,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{escrow, signer, FakeVstore, MemoryBox};
    use super::*;

    const NSEC: [u8; 32] = [0x42; 32];
    const RK: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];

    async fn store() -> (Arc<FakeVstore>, HttpEscrowStore) {
        let vstore = Arc::new(FakeVstore::default());
        let identity = signer(NSEC);
        *vstore.identity.lock().expect("identity") = Some(identity.pubkey().await.expect("pubkey"));
        let store = HttpEscrowStore::new(vstore.clone(), identity);
        (vstore, store)
    }

    /// The store of one account ([`HttpEscrowStore::of_account`], round 8,
    /// C) sends nothing the identity of the device would sign as another:
    /// the course of a re-creation asks what its own account holds, and
    /// the identity may be replaced meanwhile.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_store_of_an_account_signs_as_no_other() {
        let vstore = Arc::new(FakeVstore::default());
        let identity = signer(NSEC);
        let npub = identity.pubkey().await.expect("pubkey");
        *vstore.identity.lock().expect("identity") = Some(npub.clone());
        let own = HttpEscrowStore::of_account(vstore.clone(), identity.clone(), &npub);
        assert_eq!(own.held().await.expect("held"), Some(HeldEscrows { ids: vec![], across_hosts: true }));
        let asked = vstore.requests.lock().expect("requests").len();
        let other = HttpEscrowStore::of_account(vstore.clone(), identity, &"0".repeat(64));
        for refused in [
            other.held().await.map(|_| ()).expect_err("held"),
            other.head("address").await.map(|_| ()).expect_err("head"),
            other.put("address", b"body").await.expect_err("put"),
            other.delete("address").await.map(|_| ()).expect_err("delete"),
        ] {
            assert_eq!(refused.code, crate::sync::OTHER_ACCOUNT, "{refused}");
        }
        assert_eq!(vstore.requests.lock().expect("requests").len(), asked, "nothing was sent");
    }

    /// Review of the branch, 15: an escrow under the words of a request of
    /// a version this build does not read is no «not the key» — only the
    /// account writes there, a newer app did — and says so.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_newer_escrow_under_the_words_of_a_request_is_told_as_newer() {
        let rk = RecoveryKey::from_bytes(RK).expect("rk");
        let mut body = seal_plain(&rk, &Plain::v1(escrow(NSEC, 1))).await.expect("seal");
        body[0] = 9;
        let refused = open_any_of_a_request(&rk, body).await.expect_err("newer");
        assert_eq!(refused.code, words::ESCROW_NEWER);
    }

    /// The look before a write (§4): the object this device wrote last is
    /// known by `HEAD` alone and not read; one another device wrote is
    /// read and opened; one that is gone, or that the key of its own
    /// address does not open, is nothing; one of a version this build
    /// does not know is refused; a failure of the network is an error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_look_tells_what_stands_at_the_address() {
        let (vstore, store) = store().await;
        let boxed = MemoryBox::default();
        let rk = RecoveryKey::from_bytes(RK).expect("rk");
        let first = escrow(NSEC, 1);
        upload(&store, &boxed, &rk, &Plain::v1(first.clone())).await.expect("upload");
        let state = load_state(&boxed).await.expect("state").expect("written");
        assert_eq!(state.sealed_sha256.as_deref().map(str::len), Some(64));
        assert!(matches!(look(&store, &rk, Some(&state), false).await.expect("look"), Standing::Known));
        assert_eq!(vstore.count("GET"), 0);
        // Asked to open it, or without a sha256 to know it by (a state of
        // an older build, no state): read.
        let old_build = EscrowState { sealed_sha256: None, ..state.clone() };
        for (state, open) in [(Some(&state), true), (Some(&old_build), false), (None, false)] {
            match look(&store, &rk, state, open).await.expect("look") {
                Standing::Read(plain, sha256) => {
                    assert_eq!(plain.base, first);
                    assert_eq!(Some(sha256), load_state(&boxed).await.expect("state").expect("written").sealed_sha256);
                }
                other => panic!("not read: {other:?}"),
            }
        }
        assert_eq!(vstore.count("GET"), 3);

        // Another device wrote, with a secret.
        let mut theirs = Plain::v1(escrow(NSEC, 1));
        theirs.pq = PqSecret::new(4, [0x44; 32]);
        let body = seal_plain(&rk, &theirs).await.expect("seal");
        vstore.objects.lock().expect("objects").insert(state.address.clone(), body);
        match look(&store, &rk, Some(&state), false).await.expect("look") {
            Standing::Read(plain, _) => assert_eq!(plain.pq_generation(), 4),
            other => panic!("not read: {other:?}"),
        }

        let lying = |bytes: Vec<u8>| vstore.objects.lock().expect("objects").insert(state.address.clone(), bytes);
        let written = lying(b"nobody opens this".to_vec()).expect("an object");
        let garbage = sha256_hex(b"nobody opens this");
        match look(&store, &rk, Some(&state), false).await.expect("look") {
            Standing::Unopened(sha256) => assert_eq!(sha256, garbage),
            other => panic!("not told as an object that does not open: {other:?}"),
        }
        // Remembered by its sha256, it is not read again while it stands.
        let remembered = EscrowState { unopened_sha256: Some(garbage.clone()), ..state.clone() };
        let gets = vstore.count("GET");
        assert!(matches!(look(&store, &rk, Some(&remembered), false).await.expect("look"), Standing::Unopened(_)));
        assert_eq!(vstore.count("GET"), gets);
        let mut newer = written;
        newer[0] = 9;
        lying(newer);
        let refused = look(&store, &rk, Some(&state), false).await.expect_err("newer");
        assert_eq!(refused.code, words::ESCROW_NEWER);
        *vstore.fail_read.lock().expect("fail_read") = true;
        assert_eq!(look(&store, &rk, Some(&state), false).await.expect_err("away").code, "storage");
        *vstore.fail_read.lock().expect("fail_read") = false;
        vstore.objects.lock().expect("objects").clear();
        assert!(matches!(look(&store, &rk, Some(&state), false).await.expect("look"), Standing::Nothing));
    }

    #[test]
    fn the_fingerprint_ignores_the_time_of_the_write_and_nothing_else() {
        let a = escrow(NSEC, 3);
        let mut later = a.clone();
        later.created_at += 60;
        assert_eq!(fingerprint(&a), fingerprint(&later));
        let mut other = a.clone();
        other.generation = 4;
        assert_ne!(fingerprint(&a), fingerprint(&other));
        let mut unlocked = a.clone();
        unlocked.lock = None;
        assert_ne!(fingerprint(&a), fingerprint(&unlocked));
        assert_eq!(fingerprint(&a).len(), 64);
    }

    /// The store speaks to vstore as §8 of its contract says: `PUT`, `HEAD`
    /// and `DELETE` by the identity at the address of the key `auth`,
    /// `GET` by `auth` alone, and `404` is `not_found`.
    /// The look before the secret, the restore and a try again read the
    /// escrow once: each `GET` tells the owner's devices; a forgotten read
    /// asks again, and a refusal is not kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_steps_of_a_restore_read_the_escrow_once() {
        let (vstore, http) = store().await;
        let rk = RecoveryKey::from_bytes(RK).expect("rk");
        let auth = rk.escrow_auth().expect("auth");
        let read = ReadEscrows::default();
        let once = ReadOnce { inner: &http, read: &read };
        let gets = || vstore.requests.lock().expect("requests").iter().filter(|(m, _)| m == "GET").count();
        assert_eq!(once.get(&auth).await.err().map(|e| e.code).as_deref(), Some(words::NOT_FOUND));
        http.put(&auth.escrow_address(), b"sealed").await.expect("put");
        assert_eq!(once.get(&auth).await.expect("get"), b"sealed");
        assert_eq!(once.get(&auth).await.expect("get"), b"sealed");
        assert_eq!(gets(), 2, "the refusal and one read");
        read.forget();
        assert_eq!(once.get(&auth).await.expect("get"), b"sealed");
        assert_eq!(gets(), 3);
    }

    /// Two hosts of `storage[]`: the first does not answer for an escrow
    /// (the network does not reach it for a `HEAD`), yet would tell of
    /// the account when asked; the second answers both.
    struct TwoHosts {
        second: Arc<FakeVstore>,
        asked: std::sync::Mutex<Vec<String>>,
    }

    const FIRST: &str = "https://media-us.example.com";

    impl VaultHosts for TwoHosts {
        fn storage_hosts(&self) -> SeamFuture<'_, Vec<StorageHost>> {
            Box::pin(async {
                let host = |url: &str| StorageHost { url: format!("{url}/vault"), regions: vec!["eu".into()], priority: 1 };
                Ok(vec![host(FIRST), host(testing::HOST)])
            })
        }
        fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse> {
            self.asked.lock().expect("asked").push(format!("{} {}", request.method, request.url));
            Box::pin(async move {
                match request.url.strip_prefix(FIRST) {
                    // What a host of another bucket, or one that lags,
                    // would say: one escrow, and for every host.
                    Some(path) if path.starts_with("/vault/v1/usage") => Ok(HttpResponse {
                        status: 200,
                        headers: Vec::new(),
                        body: br#"{"escrow":{"records":1,"ids":["first"],"across_hosts":true}}"#.to_vec(),
                    }),
                    Some(_) => Err(CloudError::new(code::TRANSPORT, "the first host is not reached")),
                    None => self.second.send(request).await,
                }
            })
        }
    }

    /// Round 7 of pq/recreate-fixes, step 1: what the account holds is
    /// asked of the storage host that answered for the escrow, by the
    /// way of the vault — never of another host in its place, whose
    /// answer is of other rows (or of another bucket). A host of before
    /// the answer tells nothing, and that is «not known», not «none».
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_the_account_holds_is_asked_of_the_host_that_answered_for_the_escrow() {
        let signer = signer([0x42; 32]);
        let second = Arc::new(FakeVstore::default());
        *second.identity.lock().expect("identity") = Some(signer.pubkey().await.expect("pubkey"));
        let hosts = Arc::new(TwoHosts { second: second.clone(), asked: Default::default() });
        let store = HttpEscrowStore::new(hosts.clone(), signer);
        let (address, other) = ("11".repeat(32), "22".repeat(32));
        assert_eq!(store.head_held(&address).await.expect("asked"), (None, None), "nothing stands: nothing more is asked");
        store.put_alone(&address, b"\x02sealed").await.expect("put");
        store.put_keeping(&other, b"\x02sealed too", &address).await.expect("put");

        let (etag, held) = store.head_held(&address).await.expect("asked");
        assert_eq!(etag.as_deref().map(|etag| etag.trim_matches('"').to_string()), Some(sha256_hex(b"\x02sealed")));
        let both = HeldEscrows { ids: vec![address.clone(), other.clone()], across_hosts: true };
        assert_eq!(held, Some(both), "by the host that answered the HEAD, in the order written");
        let asked = hosts.asked.lock().expect("asked").clone();
        assert!(!asked.iter().any(|request| request.starts_with(&format!("GET {FIRST}"))), "{asked:?}");
        assert_eq!(asked.last().map(String::as_str), Some(format!("GET {}/vault/v1/usage?escrow=1", testing::HOST).as_str()));
        // Asked alone, the first host that answers tells.
        assert_eq!(store.held().await.expect("held").map(|held| held.ids), Some(vec!["first".to_string()]));

        // A host of before the answer.
        *second.before_the_words.lock().expect("before_the_words") = true;
        let (etag, held) = store.head_held(&address).await.expect("asked");
        assert!(etag.is_some());
        assert_eq!(held, None, "not known");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_store_writes_by_the_identity_and_reads_by_the_words() {
        let (vstore, store) = store().await;
        let rk = RecoveryKey::from_bytes(RK).expect("rk");
        let auth = rk.escrow_auth().expect("auth");
        let address = auth.escrow_address();

        assert_eq!(
            store.get(&auth).await.err().map(|e| e.code).as_deref(),
            Some(words::NOT_FOUND)
        );
        assert_eq!(store.head(&address).await.expect("head"), None);
        assert!(!store.delete(&address).await.expect("delete"));

        // (The first byte of a record is the version of its format.)
        store.put(&address, b"\x02sealed").await.expect("put");
        assert_eq!(store.get(&auth).await.expect("get"), b"\x02sealed");
        assert!(store.head(&address).await.expect("head").is_some());
        // Another key reads nothing: the address is not its.
        let other = RecoveryKey::generate().expect("rk");
        assert_eq!(
            store
                .get(&other.escrow_auth().expect("auth"))
                .await
                .err()
                .map(|e| e.code)
                .as_deref(),
            Some(words::NOT_FOUND)
        );
        assert!(store.delete(&address).await.expect("delete"));
        assert_eq!(
            store.get(&auth).await.err().map(|e| e.code).as_deref(),
            Some(words::NOT_FOUND)
        );
        let requests = vstore.requests.lock().expect("requests");
        assert_eq!(requests[0], ("GET".to_string(), address.clone()));
        assert_eq!(requests[3], ("PUT".to_string(), address.clone()));
        assert!(requests.iter().all(|(_, id)| id.len() == 64));
    }

    /// Sealed, uploaded, remembered: the same fields are not written twice,
    /// a changed field is, and what was written opens with the words.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_escrow_is_written_when_a_field_changed_and_opens_with_the_words() {
        let (vstore, store) = store().await;
        let boxed = MemoryBox::default();
        let rk = RecoveryKey::from_bytes(RK).expect("rk");
        let first = escrow(NSEC, 1);

        assert!(ensure_uploaded(&store, &boxed, &rk, &Plain::v1(first.clone())).await.expect("upload"));
        let state = load_state(&boxed).await.expect("state").expect("written");
        assert_eq!(state.address, rk.escrow_auth().expect("auth").escrow_address());
        assert_eq!(state.generation, 1);
        let mut same = first.clone();
        same.created_at += 1;
        assert!(!ensure_uploaded(&store, &boxed, &rk, &Plain::v1(same)).await.expect("upload"));
        let mut changed = first.clone();
        changed.lock = None;
        assert!(ensure_uploaded(&store, &boxed, &rk, &Plain::v1(changed.clone())).await.expect("upload"));
        let puts = vstore
            .requests
            .lock()
            .expect("requests")
            .iter()
            .filter(|(m, _)| m == "PUT")
            .count();
        assert_eq!(puts, 2);

        let bytes = store.get(&rk.escrow_auth().expect("auth")).await.expect("get");
        let opened = open(&rk, bytes).await.expect("open");
        assert_eq!(opened, changed);
        let wrong = RecoveryKey::generate().expect("rk");
        let bytes = store.get(&rk.escrow_auth().expect("auth")).await.expect("get");
        assert_eq!(
            open(&wrong, bytes).await.err().map(|e| e.code).as_deref(),
            Some(words::ESCROW_INVALID)
        );
    }

    #[tokio::test]
    async fn the_box_keeps_the_key_and_its_generation() {
        let boxed = MemoryBox::default();
        assert!(load_rk(&boxed).await.expect("rk").is_none());
        assert_eq!(load_generation(&boxed).await.expect("generation"), 0);
        let rk = RecoveryKey::from_bytes(RK).expect("rk");
        save_rk(&boxed, &rk, 3).await.expect("save");
        assert_eq!(load_rk(&boxed).await.expect("rk").expect("kept"), rk);
        assert_eq!(load_generation(&boxed).await.expect("generation"), 3);
        *boxed.locked.lock().expect("locked") = true;
        assert_eq!(
            load_rk(&boxed).await.err().map(|e| e.code).as_deref(),
            Some(code::LOCKED)
        );
    }
}
