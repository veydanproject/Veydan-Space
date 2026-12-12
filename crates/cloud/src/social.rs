// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Social Recovery, the owner's side (internal/cloud-recovery.md §8.1,
//! §8.3): the trusted people chosen among the approved contacts, the
//! Recovery Key split into their shares (crates/recovery, §8.2) and
//! delivered silently as `recovery.share`, their acks, the ping every 90
//! days and its pong, the revoke when the key is reissued or a person
//! replaced, and `PUT /cloud/v1/recovery/config` with the numbers.
//!
//! The list of the trusted people and the state of their acks and pongs
//! live in the box `cloud` of the lock on this device alone ([`Trustees`]
//! under [`KEY_TRUSTEES`]); the escrow carries the numbers (`k`, `n`) and
//! never a name (§8.3). The notes travel through the seam `PeerNotes`; the
//! module never goes to the relays itself. What comes back (`ack`, `pong`)
//! is heard by [`listen`], which also hands the trustee's notes to
//! `trustee.rs` and the owner's `recovery.cancel` to `cancel.rs`.
//!
//! Step 5 of a reissue (`reissue.rs`) goes through [`Social`] as its
//! [`ShareDelivery`]: the shares of the new generation go out, and the
//! reissue waits for `k` acks for as long as [`Social::ack_patience`]
//! says; with fewer the reissue is rolled back, the new generation revoked
//! and the shares of the generation in force sent once more.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use veydan_recovery::{shamir, RecoveryKey};
use veydan_shell::seams::{
    code, ApprovedContact, CloudError, Contacts, LockBox, Note, PeerNotes, PqAccount, PqHeld, SeamFuture, Signer,
};

use crate::api::{now, CloudApi};
use crate::escrow;
use crate::reissue::ShareDelivery;

/// The key of the box `cloud`: the trusted people of this device, JSON of
/// [`Trustees`].
pub const KEY_TRUSTEES: &str = "recovery.trustees";
/// The key of the box: the writes of the config a setup asked while no set
/// stood on this device, JSON of a list of [`Intent`] (row 123 of the
/// plan). With a set in place they are kept in it
/// ([`Trustees::unanswered_writes`]).
pub const KEY_INTENTS: &str = "recovery.trustees.intents";
/// The event to the screens when the trusted people or their state
/// changed, with a [`TrusteesStatus`].
pub const EVENT_TRUSTEES: &str = "cloud://trustees";

/// The bounds of §8.1: 3 to 7 people, `2 <= k <= n`.
pub const MIN_PEOPLE: u8 = 3;
pub const MAX_PEOPLE: u8 = 7;
/// The default of §8.1: 3 of 5.
pub const DEFAULT_K: u8 = 3;
pub const DEFAULT_N: u8 = 5;
/// No ack within a day: «не доставлено» (§8.3).
pub const ACK_WAIT_SECS: u64 = 24 * 3600;
/// A ping to every trusted person every 90 days (§8.3).
pub const PING_EVERY_SECS: u64 = 90 * 86_400;
/// After a rollback dealt the key in force anew, its share goes once more
/// to whoever did not ack it after so long (round 7 of the review, 6).
pub const CHASE_AFTER_SECS: u64 = 6 * 3600;
/// No pong a week after a ping: «доля не подтверждена», the share sent again.
pub const PONG_WAIT_SECS: u64 = 7 * 86_400;
/// How long a reissue waits for the acks of the new shares before it is
/// rolled back; the screen shows the count meanwhile.
pub const DEFAULT_ACK_PATIENCE: Duration = Duration::from_secs(90);
/// The outer `expiration` of an ack, a ping and a pong (messenger-wire.md §3).
pub const WEEK_SECS: u64 = 7 * 86_400;

/// The types of the notes (messenger-wire.md §3).
pub const T_SHARE: &str = "recovery.share";
pub const T_ACK: &str = "recovery.share.ack";
pub const T_PING: &str = "recovery.share.ping";
pub const T_PONG: &str = "recovery.share.pong";
pub const T_REVOKE: &str = "recovery.share.revoke";

/// The words of the refusals of this side.
pub mod words {
    /// Fewer than 3 or more than 7 people, or one twice.
    pub const TRUSTEES_COUNT: &str = "trustees_count";
    /// `k` out of `2 <= k <= n`.
    pub const THRESHOLD: &str = "threshold";
    /// A person chosen is not an approved contact.
    pub const NOT_APPROVED: &str = "not_approved";
    /// No Recovery Key of the cloud is issued on this device yet.
    pub const RK_NOT_ISSUED: &str = "rk_not_issued";
    /// No trusted people are set up on this device.
    pub const NOT_SET_UP: &str = "not_set_up";
    /// Fewer than `k` people confirmed the new shares in time.
    pub const SHARES_NOT_ACKED: &str = "shares_not_acked";
    /// Another device of the owner wrote the config under a higher
    /// generation twice while this one set the people up: nothing was
    /// sent, and the set of this device is stale (round 8 of the review).
    pub const GENERATION_STALE: &str = "generation_stale";
    /// No relay answered whether a trusted person has a key record: how
    /// their share would leave is not known, and nothing was sent
    /// (cloud-recovery.md 8.7). Asked again later.
    pub const TRUSTEE_KEY_UNKNOWN: &str = "trustee_key_unknown";
    /// The account has the protection ([`super::Social::strict`]) and a
    /// person chosen has no key record — every home relay answered so to
    /// its end: an app from before the protection. Their share would leave
    /// in a NIP-44 wrap, and whoever recorded it could rebuild the twelve
    /// words, and reach the key of the vault, without the protection key.
    /// They are not made a trusted person until they update (the owner's
    /// variant A, 2026-12-12; cloud-recovery.md 8.7). Who they are, the
    /// screen asks before ([`super::Social::need_update`]); the message
    /// names their keys for the log. Nothing was sent and nothing written.
    pub const TRUSTEE_NEEDS_UPDATE: &str = "trustee_needs_update";
}

/// One trusted person as this device keeps them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trustee {
    /// 64 hex.
    pub pubkey: String,
    /// The name as the picker showed it, for this device's screens alone.
    pub name: String,
    /// `x` of the share, 1..=n.
    pub index: u8,
    /// When the share of the current generation went, unix seconds.
    pub sent_at: u64,
    /// The first ack of the current generation, by any device of theirs.
    pub acked_at: Option<u64>,
    /// The last ping sent.
    pub pinged_at: Option<u64>,
    /// The last pong with `have: true`.
    pub ponged_at: Option<u64>,
    /// A pong with `have: false` came after the last share: the share was
    /// sent again at this time.
    pub resent_at: Option<u64>,
    /// The wrap the last share to them left in: `true` hybrid, `false`
    /// NIP-44; `None` for a share of a build from before the count
    /// (cloud-recovery.md 8.7).
    #[serde(default)]
    pub hybrid: Option<bool>,
    /// The share dealt after a rollback went to them once more, six hours
    /// on, without an ack (round 7 of the review, 6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chased: bool,
    /// Their share of the generation of the set, as dealt: every share sent
    /// to them again is these bytes, never a new split (round 7, 2). `None`
    /// in a set of a build before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<DealtShare>,
    /// Their share did not leave yet (a seal that failed, a contact no
    /// longer approved, the network): the pass sends it (round 7, 4).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owed: bool,
}

/// A share as dealt, base64 of its 88 bytes; wiped when dropped, never
/// printed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DealtShare(String);

impl DealtShare {
    fn of(share: &shamir::Share) -> Self {
        Self(B64.encode(share.to_bytes().as_slice()))
    }

    /// hex SHA-256 of the 88 bytes: what an ack, a pong and a revoke name
    /// the share by (round 8 of the review, 7).
    fn digest(&self) -> Option<String> {
        let bytes = zeroize::Zeroizing::new(B64.decode(&self.0).ok()?);
        Some(escrow::sha256_hex(&bytes))
    }
}

/// The hash of the deal of `trustees`: hex SHA-256 of the digests of its
/// shares in the order of its people — what makes a write of its config
/// sent again (an answer lost, the next host asked) the same write (round
/// 10 of the review, 1). `None` for a set of a build that kept no shares.
fn deal_of(trustees: &Trustees) -> Option<String> {
    let mut digests = String::new();
    for p in &trustees.people {
        digests.push_str(&p.share.as_ref()?.digest()?);
    }
    Some(escrow::sha256_hex(digests.as_bytes()))
}

/// The text of the statement of the deal of `trustees`
/// ([`crate::statement::Stated`]): the fingerprints of its shares as they
/// were dealt, for the account to sign. `None` for a set of a build that
/// kept no shares, or whose shares are not the one deal the set names.
fn statement_of(trustees: &Trustees) -> Option<String> {
    let mut shares = Vec::with_capacity(trustees.people.len());
    for p in &trustees.people {
        let bytes = zeroize::Zeroizing::new(B64.decode(&p.share.as_ref()?.0).ok()?);
        shares.push(shamir::Share::from_bytes(&bytes).ok()?);
    }
    let stated = crate::statement::Stated::of(&shares)?;
    let of_the_set = stated.generation == trustees.generation && stated.k == trustees.k && stated.n == trustees.n;
    stated.text().ok().filter(|_| of_the_set)
}

/// What vcloud keeps of a set after a write of its config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kept {
    /// The hash of the set.
    hashed: bool,
    /// The statement of the set.
    stated: bool,
}

impl Trustees {
    /// Whether a pass has something of this set to write to vcloud: its
    /// hash, or the statement of its shares when it kept them.
    fn lacks_record(&self) -> bool {
        !self.hashed || (!self.stated && statement_of(self).is_some())
    }
}

/// The digest of a share a note names; `None` from a build before it.
fn digest_in(fields: &Map<String, Value>) -> Option<&str> {
    fields.get("digest").and_then(Value::as_str)
}

impl Trustee {
    /// Whether `fields` name another share than the one dealt to this
    /// person: a digest that is not of it. No digest (a build before it),
    /// or no share kept (a set of a build before round 7): as before.
    fn other_share(&self, fields: &Map<String, Value>) -> bool {
        match (digest_in(fields), self.share.as_ref().and_then(DealtShare::digest)) {
            (Some(named), Some(dealt)) => named != dealt,
            _ => false,
        }
    }
}

impl std::fmt::Debug for DealtShare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DealtShare(..)")
    }
}

impl Drop for DealtShare {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

/// The trusted people of this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trustees {
    pub k: u8,
    pub n: u8,
    /// The generation of the shares out there.
    pub generation: u32,
    pub people: Vec<Trustee>,
    pub updated_at: u64,
    /// vcloud keeps the hash of this set (cloud-api 5.1, third review, 3);
    /// `false` for a set made before 0.4.2 or on an older vcloud: the
    /// health round writes it.
    #[serde(default)]
    pub hashed: bool,
    /// vcloud keeps the statement of this set, signed by the account
    /// (cloud-api 5.1, [`crate::statement`]); `false` for a set made by a
    /// build before it or on a vcloud that keeps none: the passes that
    /// write the hash write it.
    #[serde(default)]
    pub stated: bool,
    /// A deal of the key in force is owed: a reissue rolled back revoked
    /// the shares out there and the key could not be dealt anew yet (review
    /// of the branch, 9; round 7). [`Social::check`] and [`Social::settle`]
    /// deal it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resend_owed: bool,
    /// Every share of this deal carries `"set": "hybrid"` (R2).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub set_hybrid: bool,
    /// When a rollback dealt the key in force anew: who has not acked six
    /// hours on gets their share once more (round 7, 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redealt_at: Option<u64>,
    /// Another device of the owner dealt above this set (vcloud refused its
    /// config as `generation_stale`, records a generation above all this
    /// device knows, or the escrow brought a higher one): this device deals
    /// and sends nothing of it again until the people are set up here anew
    /// (round 8 of the review, 1 and 8).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// Why the set is stale, for the screen (round 11 of the review, 2);
    /// none from a build before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<StaleReason>,
    /// Every write of the config since the last deal made whose answer
    /// came from no host (round 11, 1; round 12 of the review, 1): vcloud's
    /// record above the set is this device's own only when its generation
    /// and its deal are of one of them ([`Trustees::own`]). At most
    /// [`UNANSWERED_KEPT`], the oldest dropped; a deal made and a new set
    /// forget them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unanswered_writes: Vec<UnansweredWrite>,
    /// The generation of a `DELETE` of the config whose answer came from no
    /// host (round 11, 4): the config gone is then this device's deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_sent: Option<u32>,
}

/// A write of the config whose answer came from no host (round 12 of the
/// review, 1): it may stand on vcloud or not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnansweredWrite {
    pub generation: u32,
    /// The deal written ([`deal_of`]), as vcloud names it in
    /// `recovery.deal` of the account.
    pub deal: String,
}

/// How many writes without an answer a set keeps (round 12, 1).
pub const UNANSWERED_KEPT: usize = 16;

/// Why a set is stale: what the screen tells apart (round 11 of the
/// review, 2; the words are the task 2е).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaleReason {
    /// Another device of the owner set the people up, or dealt, above it.
    Superseded,
    /// The config of the trusted people is gone on vcloud: another device
    /// turned the recovery off.
    TurnedOff,
    /// The config is gone by this device's own `DELETE` whose answer was
    /// lost: «Выключить» here is not finished (round 12 of the review, 4).
    TurnedOffHere,
}

impl Trustees {
    /// The set goes stale for `why` (round 8, 8; round 11, 2).
    fn go_stale(&mut self, why: StaleReason) {
        self.stale = true;
        self.stale_reason = Some(why);
    }

    /// Whether vcloud's `record` is another device's: any but the write
    /// of this very set — its generation and its deal both — and this
    /// device's own writes whose answer never came ([`Self::own`]; round
    /// 11, 1; round 12, 1 and 3). The counter `top` says nothing of it: an
    /// attempt that took a generation and wrote nothing raises it too.
    ///
    /// The generation alone says nothing either (row 123 of the plan): a
    /// `DELETE` of the config drops vcloud's floor, and another device
    /// then sets its people up at or below the generation of this set. A
    /// record at or below the set with another deal is that device's — a
    /// second «Выключить» here must not delete it, nor the hash of this
    /// set be written over it. A record without a deal (a vcloud before
    /// 0.4.2, or a write of a build before it) is judged by its generation
    /// as before: above the set, another device's.
    fn superseded_by(&self, record: &Record) -> bool {
        if self.own(record) {
            return false;
        }
        match (record.deal.as_deref(), deal_of(self)) {
            (Some(there), Some(mine)) => record.generation != self.generation || there != mine,
            // A set of a build that kept no shares never wrote a deal.
            (Some(_), None) => true,
            (None, _) => record.generation > self.generation,
        }
    }

    /// Whether vcloud's `record` is one of this device's writes whose
    /// answer never came: its generation and its deal both (round 12, 1
    /// and 3) — another device may write the very generation of a write of
    /// this one that never reached vcloud, never its deal. A record without
    /// a deal (a vcloud before 0.4.2) is never this device's own: the set
    /// then goes stale, or is turned off here alone, and nothing of another
    /// device is deleted or written over; at worst a false «устарел», which
    /// a setup ends.
    fn own(&self, record: &Record) -> bool {
        record.deal.as_deref().is_some_and(|deal| {
            self.unanswered_writes.iter().any(|w| w.generation == record.generation && w.deal == deal)
        })
    }

    /// A write of the config of `dealt` is kept as this device's, the
    /// oldest dropped past [`UNANSWERED_KEPT`] (round 12, 1). Written down
    /// before the write is asked (row 123 of the plan): the answer may
    /// never be read — the process dies, the gateway fails after the
    /// server wrote, the request is replayed on another route — and the
    /// record on vcloud must still be known as this device's own.
    fn unanswered(&mut self, dealt: &Trustees) {
        let Some(deal) = deal_of(dealt) else {
            return;
        };
        if self.unanswered_writes.iter().any(|w| w.generation == dealt.generation && w.deal == deal) {
            return;
        }
        if self.unanswered_writes.len() >= UNANSWERED_KEPT {
            self.unanswered_writes.remove(0);
        }
        self.unanswered_writes.push(UnansweredWrite { generation: dealt.generation, deal });
    }

    /// vcloud compared and refused the write of `dealt`
    /// (`generation_stale`): nothing of it was written, it is forgotten.
    fn refused(&mut self, dealt: &Trustees) {
        if let Some(deal) = deal_of(dealt) {
            self.unanswered_writes.retain(|w| !(w.generation == dealt.generation && w.deal == deal));
        }
    }

    /// vcloud's `record` above this set is a write of this device whose
    /// answer was never read ([`Self::own`]): it stands there with the
    /// numbers, and maybe the hash of a key, of a deal no share of which
    /// left — the key in force is owed a deal above it (row 123 of the
    /// plan). Whether the set changed.
    fn landed(&mut self, record: &Record) -> bool {
        if self.stale || self.resend_owed || record.gone || record.generation <= self.generation || !self.own(record) {
            return false;
        }
        self.owe_deal();
        true
    }

    /// Why the set is stale when its config is gone on vcloud: this
    /// device's own `DELETE` whose answer was lost, or another device's
    /// turning off (round 12, 4).
    fn gone_reason(&self) -> StaleReason {
        if self.delete_sent.is_some() {
            StaleReason::TurnedOffHere
        } else {
            StaleReason::TurnedOff
        }
    }

    /// A rollback revoked the shares out there and the key in force is to
    /// be dealt anew: nobody holds anything of it, so no ack, ping or pong
    /// stands (round 8 of the review, 3).
    fn owe_deal(&mut self) {
        self.resend_owed = true;
        for p in &mut self.people {
            p.acked_at = None;
            p.pinged_at = None;
            p.ponged_at = None;
        }
    }
}

/// The set of this device marked stale for its config gone on vcloud,
/// from a reissue that holds the lane ([`ShareDelivery::hold`]); why, as
/// the check says it (round 12, 4); nothing without a set (round 11 of the
/// review, 2). The reissue tells the screen ([`ShareDelivery::changed`]).
pub(crate) async fn mark_gone(boxed: &dyn LockBox) -> Result<Option<StaleReason>, CloudError> {
    let Some(mut trustees) = load(boxed).await? else {
        return Ok(None);
    };
    let why = trustees.gone_reason();
    trustees.go_stale(why);
    save(boxed, &trustees).await?;
    Ok(Some(why))
}

/// A write of the config a setup asked while no set stood on this device
/// ([`KEY_INTENTS`], row 123 of the plan): written down before the request.
/// A set that is saved forgets it; a write that stands on vcloud with no
/// set here is deleted by the pass ([`Social::settle_intents`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub generation: u32,
    /// [`deal_of`] the set written.
    pub deal: String,
    /// When it was asked, by this device's clock.
    pub asked_at: u64,
}

/// How long a write asked may still land on vcloud: its signature lives a
/// minute there (cloud-api 2.2); ten for the clocks and the timeouts.
const INTENT_LIVES_SECS: u64 = 600;

/// `auth_replay` of vcloud (cloud-api 2.2): the signature of the request
/// was seen already. The request was carried twice — a route that changed
/// under it — and the first copy was served: the answer read is of the
/// second, and says nothing of what the first did.
const AUTH_REPLAY: &str = "auth_replay";
/// vcloud's refusal of a statement of a set it does not take (cloud-api
/// 5.1); nothing of the config was written.
const STATEMENT_INVALID: &str = "statement_invalid";

/// [`KEY_INTENTS`]; none before any, and none of what does not read.
async fn load_intents(boxed: &dyn LockBox) -> Result<Vec<Intent>, CloudError> {
    Ok(match boxed.get(KEY_INTENTS).await? {
        Some(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        None => Vec::new(),
    })
}

async fn save_intents(boxed: &dyn LockBox, intents: &[Intent]) -> Result<(), CloudError> {
    if intents.is_empty() {
        return boxed.delete(KEY_INTENTS).await;
    }
    let bytes = serde_json::to_vec(intents).map_err(crypto)?;
    boxed.put(KEY_INTENTS, &bytes).await
}

/// vcloud's record of the owner's config, as `GET /account` says it.
struct Record {
    /// `configured: false`: no config there (another device turned the
    /// recovery off, or none was ever written).
    gone: bool,
    /// The generation recorded; 0 without a record.
    generation: u32,
    /// The deal recorded with it (0.4.2); none from an older vcloud or a
    /// write without it.
    deal: Option<String>,
}

/// A vcloud before 0.4.2 answers the config without `set_hash`: it knows
/// neither `expect_generation` nor `deal`, and writes without the
/// compare-and-set (vcloud goes before the apps, round 10, 9).
fn older_vcloud(config: &crate::api::RecoveryConfig) {
    if config.set_hash.is_none() {
        eprintln!("cloud: vcloud before 0.4.2 wrote the config of the trusted people without the compare-and-set");
    }
}

/// No real answer of the relays about a person's key record: `transport`,
/// or `no_relay` as the app's seam says the runtime's transport error
/// (`cloud_link::from_runtime`; merge of 5б, 4.3). The share is then
/// `trustee_key_unknown`, never classical.
fn relays_silent(e: &CloudError) -> bool {
    e.is(code::TRANSPORT) || e.is(code::NO_RELAY)
}

/// What [`Social::ask_forms`] learnt of the people of a set.
struct Asked {
    /// How the share of each would leave, in their order: `true` hybrid.
    forms: Vec<bool>,
    /// Who of them has no key record, as every home relay answered on an
    /// account with the protection; nobody when nothing was asked.
    without_key: Vec<String>,
}

/// Variant A of the owner (2026-12-12): on an account with the protection
/// nobody without a key record is made a trusted person
/// ([`words::TRUSTEE_NEEDS_UPDATE`]); `without_key` in the order of the set.
fn refuse_without_key(without_key: &[String]) -> Result<(), CloudError> {
    if without_key.is_empty() {
        return Ok(());
    }
    Err(CloudError::new(
        words::TRUSTEE_NEEDS_UPDATE,
        format!(
            "no key record of {}: their app is before the protection, and they are added once they update; nothing was sent",
            without_key.join(", ")
        ),
    ))
}

/// A write whose answer did not come (the network, a gateway; `no_host`
/// when every host failed so), or came for a second copy of the request
/// (`auth_replay`, row 123 of the plan): it may stand on vcloud or not
/// (round 9 of the review, 8). The record was read a moment before, so
/// the client has a host.
fn answer_unknown(e: &CloudError) -> bool {
    e.is(code::TRANSPORT) || e.is(code::NO_HOST) || e.is(AUTH_REPLAY)
}

/// The hash of the set of `rk` vcloud keeps: hex SHA-256 of the commit
/// every share of it carries (cloud-api 5.1).
pub fn set_hash_of(rk: &veydan_recovery::RecoveryKey) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(rk.share_commit()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The state of a share at one person, for the screen (§8.3, §11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    /// Sent less than a day ago, no ack yet.
    Waiting,
    /// No ack a day after the share went: «не доставлено».
    NotDelivered,
    /// Acked; no ping asked since.
    Delivered,
    /// The last ping was answered «have».
    Alive,
    /// A week after a ping, no pong: «доля не подтверждена».
    Unconfirmed,
}

/// One trusted person as the screen shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrusteeView {
    pub pubkey: String,
    pub name: String,
    pub index: u8,
    pub health: Health,
    pub acked_at: Option<u64>,
    /// The last pong with `have`, unix seconds: «проверено N дней назад».
    pub checked_at: Option<u64>,
    /// The wrap their last share left in: `true` hybrid, `false` without
    /// the post-quantum seal (they had no key record); `None` not known
    /// (a share of a build from before the count).
    pub hybrid: Option<bool>,
    /// Their share has not left yet (round 8 of the review, 11).
    pub owed: bool,
}

/// What «Доверенные люди» shows (§11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrusteesStatus {
    /// Trusted people are set up on this device.
    pub configured: bool,
    pub k: u8,
    pub n: u8,
    pub generation: u32,
    pub people: Vec<TrusteeView>,
    /// How many acked the current generation.
    pub acked: u8,
    /// How many answered the last ping with `have`: «доли живы: 5 из 5».
    pub alive: u8,
    /// The earliest of the last pongs: «проверено N дней назад».
    pub checked_at: Option<u64>,
    /// Another device of the owner set people up above this set: nothing
    /// of it is sent from here (round 8 of the review, 8).
    pub stale: bool,
    /// Why: `superseded`, `turned_off` (round 11, 2) or `turned_off_here`
    /// (round 12, 4); none when not stale or not known.
    pub stale_reason: Option<StaleReason>,
}

/// The clock of the side, unix seconds; a fake one in the tests.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_now() -> u64 {
    now().unwrap_or(0)
}

/// The one lane of the set in the box: a command and a note that came
/// (an ack while the people are being changed) read and write it in turn,
/// never over each other.
static LANE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn crypto(e: impl std::fmt::Display) -> CloudError {
    CloudError::new(code::CRYPTO, e.to_string())
}

/// 64 hex, lower case, as 32 bytes.
pub fn unhex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The trusted people kept in the box, if any.
pub async fn load(boxed: &dyn LockBox) -> Result<Option<Trustees>, CloudError> {
    let Some(bytes) = boxed.get(KEY_TRUSTEES).await? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| crypto(format!("the trusted people in the box: {e}")))
}

async fn save(boxed: &dyn LockBox, trustees: &Trustees) -> Result<(), CloudError> {
    // The shares dealt are in it: wiped when written (round 8, 12).
    let json = zeroize::Zeroizing::new(serde_json::to_vec(trustees).map_err(crypto)?);
    boxed.put(KEY_TRUSTEES, &json).await
}

/// The health of one person at `now` (§8.3).
pub fn health_of(t: &Trustee, now: u64) -> Health {
    match (t.acked_at, t.pinged_at) {
        (None, _) if now.saturating_sub(t.sent_at) >= ACK_WAIT_SECS => Health::NotDelivered,
        (None, _) => Health::Waiting,
        (Some(_), None) => Health::Delivered,
        (Some(_), Some(pinged)) => match t.ponged_at {
            Some(ponged) if ponged >= pinged => Health::Alive,
            _ if now.saturating_sub(pinged) >= PONG_WAIT_SECS => Health::Unconfirmed,
            // Acked, pinged, the week not over: still as delivered.
            _ => Health::Delivered,
        },
    }
}

/// The status of a set at `now`.
pub fn status_of(trustees: Option<&Trustees>, now: u64) -> TrusteesStatus {
    let Some(t) = trustees else {
        return TrusteesStatus {
            configured: false,
            k: DEFAULT_K,
            n: DEFAULT_N,
            generation: 0,
            people: Vec::new(),
            acked: 0,
            alive: 0,
            checked_at: None,
            stale: false,
            stale_reason: None,
        };
    };
    let people: Vec<TrusteeView> = t
        .people
        .iter()
        .map(|p| TrusteeView {
            pubkey: p.pubkey.clone(),
            name: p.name.clone(),
            index: p.index,
            // A deal owed after a rollback: nobody holds the key in force.
            health: if t.resend_owed { Health::NotDelivered } else { health_of(p, now) },
            acked_at: p.acked_at,
            checked_at: p.ponged_at.filter(|at| p.pinged_at.is_some_and(|pinged| *at >= pinged)),
            hybrid: p.hybrid,
            owed: p.owed || t.resend_owed,
        })
        .collect();
    let acked = people.iter().filter(|p| p.acked_at.is_some()).count() as u8;
    let alive = people.iter().filter(|p| p.health == Health::Alive).count() as u8;
    let checked_at = people.iter().filter_map(|p| p.checked_at).min();
    TrusteesStatus {
        configured: true,
        k: t.k,
        n: t.n,
        generation: t.generation,
        people,
        acked,
        alive,
        checked_at,
        stale: t.stale,
        stale_reason: if t.stale { t.stale_reason } else { None },
    }
}

/// The owner's side over the seams of the messenger.
#[derive(Clone)]
pub struct Social {
    notes: Arc<dyn PeerNotes>,
    boxed: Arc<dyn LockBox>,
    api: Arc<dyn CloudApi>,
    /// My key, 64 hex: the `npub` of every share.
    me: String,
    clock: Clock,
    /// How long a reissue waits for `k` acks.
    pub ack_patience: Duration,
    /// Told when the state changed; the app sends [`EVENT_TRUSTEES`].
    changed: Option<Arc<dyn Fn(TrusteesStatus) + Send + Sync>>,
    /// The post-quantum secret of the account, the messenger's: whether
    /// the wrap of a share is asked of the relays before it leaves
    /// ([`Self::set_form`]). `None` in a product whose messenger keeps none.
    pq: Option<Arc<dyn PqAccount>>,
    /// vcloud said in this run that it keeps no hash of the set (before
    /// 0.4.2): the hourly pass no longer asks it; the daily round does
    /// (second review of the branch, F9). Shared by every side of a run.
    no_hash: Arc<AtomicBool>,
    /// Told when the generation of the key in force changed here (a deal
    /// anew): the app writes the escrow again.
    escrow_changed: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// [`Social::no_hash`] of the run, kept by the app.
#[derive(Default)]
pub(crate) struct NoHash(Arc<AtomicBool>);

impl Social {
    /// A side with the clock of the system and the patience of production.
    pub fn new(
        notes: Arc<dyn PeerNotes>,
        boxed: Arc<dyn LockBox>,
        api: Arc<dyn CloudApi>,
        me: String,
    ) -> Self {
        Self {
            notes,
            boxed,
            api,
            me,
            clock: Arc::new(system_now),
            ack_patience: DEFAULT_ACK_PATIENCE,
            changed: None,
            pq: None,
            no_hash: Arc::default(),
            escrow_changed: None,
        }
    }

    /// Told when the generation of the key in force changed here.
    pub fn on_escrow_change(mut self, changed: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.escrow_changed = Some(changed);
        self
    }

    /// The memory of the run that vcloud keeps no hash of the set.
    pub(crate) fn with_no_hash(mut self, no_hash: Arc<AtomicBool>) -> Self {
        self.no_hash = no_hash;
        self
    }

    /// The seam of the post-quantum secret of the account.
    pub fn with_pq(mut self, pq: Option<Arc<dyn PqAccount>>) -> Self {
        self.pq = pq;
        self
    }

    /// The same side that waits for no ack: the pass of the start and
    /// of every hour sends what is owed and counts the acks that came,
    /// and leaves the rest to the next pass — it holds the lane of the
    /// commands, and the person's «Show the words» or «Cancel» must not
    /// wait behind it for [`DEFAULT_ACK_PATIENCE`].
    pub fn impatient(mut self) -> Self {
        self.ack_patience = Duration::ZERO;
        self
    }

    /// The same with another clock and patience: the tests.
    pub fn with(mut self, clock: Clock, ack_patience: Duration) -> Self {
        self.clock = clock;
        self.ack_patience = ack_patience;
        self
    }

    /// Told of every change of the state.
    pub fn on_change(mut self, changed: Arc<dyn Fn(TrusteesStatus) + Send + Sync>) -> Self {
        self.changed = Some(changed);
        self
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    async fn tell(&self) {
        if let Some(changed) = &self.changed {
            if let Ok(trustees) = load(self.boxed.as_ref()).await {
                changed(status_of(trustees.as_ref(), self.now()));
            }
        }
    }

    /// What the screen shows now.
    pub async fn status(&self) -> Result<TrusteesStatus, CloudError> {
        Ok(status_of(load(self.boxed.as_ref()).await?.as_ref(), self.now()))
    }

    fn my_npub(&self) -> Result<[u8; 32], CloudError> {
        unhex32(&self.me).ok_or_else(|| crypto("my key is not 64 hex"))
    }

    /// Whether the wraps of the shares of the key at `address` are asked of
    /// the relays before they leave: the account has a post-quantum secret
    /// (this device holds it, or is to be confirmed), or an escrow with it
    /// stood under the key. An account without the protection goes the way
    /// of before: what the messenger holds, nothing asked, nothing waited
    /// for (cloud-recovery.md 8.7, decision S1).
    async fn strict(&self, address: &str) -> Result<bool, CloudError> {
        if escrow::carried_at(self.boxed.as_ref(), address).await? {
            return Ok(true);
        }
        Ok(match &self.pq {
            Some(pq) => !matches!(pq.held().await?, PqHeld::None),
            None => false,
        })
    }

    /// How the share of each of `people` would leave under the key at
    /// `address`, in their order: `true` in a hybrid wrap. Decided before
    /// any share leaves; strictly after a real answer of the relays
    /// ([`Self::strict`]): none answering is
    /// [`words::TRUSTEE_KEY_UNKNOWN`], and nothing is sent. A messenger that
    /// cannot tell is NIP-44.
    async fn forms_at(&self, address: &str, people: &[ApprovedContact]) -> Result<Vec<bool>, CloudError> {
        Ok(self.ask_forms(address, people).await?.forms)
    }

    /// [`Self::forms_at`], and who of `people` the relays answered has no
    /// key record, on an account with the protection.
    async fn ask_forms(&self, address: &str, people: &[ApprovedContact]) -> Result<Asked, CloudError> {
        let wait = self.strict(address).await?;
        let mut asked = Asked { forms: Vec::with_capacity(people.len()), without_key: Vec::new() };
        for person in people {
            let hybrid = match self.notes.seal_form(&person.pubkey, wait).await {
                // `false` with `wait` is the relays' real answer «no
                // record» (cloud-recovery.md 8.7, the seam's `seal_form`);
                // without it nothing was asked, and nobody is named.
                Ok(hybrid) => {
                    if wait && !hybrid {
                        asked.without_key.push(person.pubkey.clone());
                    }
                    hybrid
                }
                // This messenger cannot tell: nothing is known of the person.
                Err(e) if e.is(code::NOT_SUPPORTED) => false,
                Err(e) if relays_silent(&e) => {
                    return Err(CloudError::new(
                        words::TRUSTEE_KEY_UNKNOWN,
                        format!("no relay answered whether {} has a key record: nothing was sent", person.pubkey),
                    ))
                }
                Err(e) => return Err(e),
            };
            asked.forms.push(hybrid);
        }
        Ok(asked)
    }

    /// How the shares of the key in force would leave for `people`, in
    /// their order (`true`: hybrid); the setup takes it to the escrow
    /// before any share leaves (`recovery::announce_shares`). Refused with
    /// [`words::TRUSTEE_NEEDS_UPDATE`] when the account has the protection
    /// and someone of them has no key record: nothing is announced.
    pub async fn set_form(&self, people: &[ApprovedContact]) -> Result<Vec<bool>, CloudError> {
        let rk = escrow::load_rk(self.boxed.as_ref())
            .await?
            .ok_or_else(|| CloudError::new(words::RK_NOT_ISSUED, "issue the Recovery Key first"))?;
        let asked = self.ask_forms(&escrow::address_of_key(&rk)?, people).await?;
        refuse_without_key(&asked.without_key)?;
        Ok(asked.forms)
    }

    /// The forms of the shares of a set chosen now, under the key at
    /// `address`, once nobody in it is someone who cannot be a trusted
    /// person of this account ([`words::TRUSTEE_NEEDS_UPDATE`]): asked here
    /// when not `given`; of forms given ([`Self::set_form`] decided them),
    /// a share decided classical on an account with the protection is
    /// asked once more — the refusal stands behind every way to a set,
    /// whatever decided its forms. Nothing is sent or written.
    async fn chosen_forms(
        &self,
        address: &str,
        people: &[ApprovedContact],
        given: Option<Vec<bool>>,
    ) -> Result<Vec<bool>, CloudError> {
        let Some(forms) = given.filter(|f| f.len() == people.len()) else {
            let asked = self.ask_forms(address, people).await?;
            refuse_without_key(&asked.without_key)?;
            return Ok(asked.forms);
        };
        if forms.iter().all(|h| *h) || !self.strict(address).await? {
            return Ok(forms);
        }
        let classical: Vec<ApprovedContact> =
            people.iter().zip(&forms).filter(|(_, hybrid)| !**hybrid).map(|(p, _)| p.clone()).collect();
        refuse_without_key(&self.ask_forms(address, &classical).await?.without_key)?;
        Ok(forms)
    }

    /// Of `pubkeys` (64 hex), who cannot be a trusted person of this
    /// account until they update their app (variant A,
    /// [`words::TRUSTEE_NEEDS_UPDATE`]): the account has the protection
    /// ([`Self::strict`] of the key in force) and every home relay answered,
    /// to its end, that they have no key record. Not named: someone the
    /// relays did not answer for — not known is not «none», and the setup
    /// says it of them ([`words::TRUSTEE_KEY_UNKNOWN`]) — or whose wrap
    /// this messenger cannot tell. Nobody on an account without the
    /// protection, and then nothing is asked of the relays. In their order;
    /// nothing is sent or written.
    pub async fn need_update(&self, pubkeys: &[String]) -> Result<Vec<String>, CloudError> {
        if pubkeys.iter().any(|p| unhex32(p).is_none()) {
            return Err(CloudError::new(code::BAD_REQUEST, "a key is 64 hex in lower case"));
        }
        let address = match escrow::load_rk(self.boxed.as_ref()).await? {
            Some(rk) => escrow::address_of_key(&rk)?,
            None => String::new(),
        };
        if !self.strict(&address).await? {
            return Ok(Vec::new());
        }
        let mut named = Vec::new();
        for pubkey in pubkeys {
            match self.notes.seal_form(pubkey, true).await {
                Ok(false) => named.push(pubkey.clone()),
                Ok(true) => {}
                Err(e) if e.is(code::NOT_SUPPORTED) || relays_silent(&e) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(named)
    }

    /// A new deal of `rk` under `generation` for the people of `trustees`,
    /// in their order, `k` of them enough: how each share leaves is decided
    /// before the first does (`forms`, or asked here) and the key is marked
    /// with it; every share is kept in the set, owed until it leaves
    /// ([`Self::send_owed`]). None in a NIP-44 wrap of a key under which an
    /// escrow with the post-quantum secret of the account ever stood
    /// (decision D25, `recovery_reissue_first`). Nothing is sent here, and
    /// on an error nothing of the set is changed.
    async fn deal(
        &self,
        trustees: &mut Trustees,
        rk: &RecoveryKey,
        generation: u32,
        forms: Option<Vec<bool>>,
    ) -> Result<(), CloudError> {
        let people = contacts_of(trustees);
        let n = u8::try_from(people.len()).unwrap_or(u8::MAX);
        let address = escrow::address_of_key(rk)?;
        let forms = match forms.filter(|f| f.len() == people.len()) {
            Some(forms) => forms,
            None => self.forms_at(&address, &people).await?,
        };
        let hybrid = forms.iter().all(|h| *h);
        if !hybrid {
            escrow::refuse_shares_of_a_key_that_carried(self.boxed.as_ref(), &address).await?;
        }
        // Written down before the first share leaves: from here on the
        // escrow under this key carries the post-quantum secret only when
        // every share of it went hybrid (`escrow::plain_of`), and a set all
        // hybrid is one under way until its last share left.
        // The word to the trusted people that no classical answer of this
        // set is to leave (R2): a set all hybrid of an account with the
        // protection only — without it an asking app of an older build
        // still restores from the version 1 escrow. The first send of the
        // key's set decides for good whether its escrow may carry the
        // secret (`escrow::WITHHELD_SET_BEFORE_PROTECTION`).
        let set_hybrid = hybrid && self.strict(&address).await?;
        escrow::mark_set_as(self.boxed.as_ref(), &address, hybrid, set_hybrid).await?;
        let shares = shamir::split(rk, &self.my_npub()?, generation, trustees.k, n).map_err(crypto)?;
        let now = self.now();
        trustees.generation = generation;
        trustees.n = n;
        trustees.set_hybrid = set_hybrid;
        trustees.hashed = false;
        trustees.stated = false;
        trustees.resend_owed = false;
        trustees.redealt_at = None;
        trustees.stale = false;
        trustees.stale_reason = None;
        trustees.unanswered_writes.clear();
        trustees.delete_sent = None;
        for ((p, share), form) in trustees.people.iter_mut().zip(shares.iter()).zip(forms) {
            p.share = Some(DealtShare::of(share));
            p.hybrid = Some(form);
            p.owed = true;
            p.sent_at = now;
            p.acked_at = None;
            p.pinged_at = None;
            p.ponged_at = None;
            p.resent_at = None;
            p.chased = false;
        }
        trustees.updated_at = now;
        Ok(())
    }

    /// Every share owed in `trustees` leaves now, as it was dealt
    /// (`address`: the escrow of its key): one that left hybrid once leaves
    /// hybrid or not at all, a classical one never under a key whose escrow
    /// carried the secret (D25). One that does not leave stays owed and the
    /// others go all the same (round 7 of the review, 4). Once the whole
    /// set is out and every share went hybrid the key is marked so (R7).
    /// How many are still owed.
    async fn send_owed(&self, trustees: &mut Trustees, address: &str) -> usize {
        let now = self.now();
        let set_hybrid = trustees.set_hybrid;
        let mut classical: Option<bool> = None;
        let mut went = false;
        for p in trustees.people.iter_mut().filter(|p| p.owed) {
            let Some(share) = p.share.as_ref() else {
                continue;
            };
            let hybrid_only = p.hybrid == Some(true);
            if !hybrid_only {
                let allowed = match classical {
                    Some(allowed) => allowed,
                    None => {
                        let allowed = escrow::refuse_shares_of_a_key_that_carried(self.boxed.as_ref(), address).await.is_ok();
                        classical = Some(allowed);
                        allowed
                    }
                };
                if !allowed {
                    continue;
                }
            }
            let mut fields = Map::new();
            fields.insert("share".into(), Value::String(share.0.clone()));
            if set_hybrid {
                fields.insert("set".into(), Value::String(crate::trustee::SET_HYBRID.into()));
            }
            match self.notes.send_sealed(Note::new(T_SHARE, fields), &p.pubkey, hybrid_only).await {
                Ok(sealed) => {
                    p.owed = false;
                    p.hybrid = Some(sealed);
                    p.sent_at = now;
                    went = true;
                }
                Err(e) => eprintln!("cloud: the share of a trusted person did not leave, it is owed: {e}"),
            }
        }
        let owed = trustees.people.iter().filter(|p| p.owed).count();
        if went && owed == 0 && trustees.people.iter().all(|p| p.hybrid == Some(true)) {
            // The whole set is out, every share hybrid: only now may the
            // escrow get a secret it did not carry (R7). A key `mark_set`
            // found unproven stays a classical one (R1).
            if let Err(e) = escrow::mark_sent_hybrid(self.boxed.as_ref(), address).await {
                eprintln!("cloud: the set was not marked as all hybrid: {e}");
            }
        }
        owed
    }

    /// The escrow of the key in force, when this set is of it.
    async fn in_force_address(&self, trustees: &Trustees) -> Result<Option<String>, CloudError> {
        if escrow::load_generation(self.boxed.as_ref()).await? != trustees.generation {
            return Ok(None);
        }
        match escrow::load_rk(self.boxed.as_ref()).await? {
            Some(rk) => Ok(Some(escrow::address_of_key(&rk)?)),
            None => Ok(None),
        }
    }

    /// The key in force dealt anew to everyone of `trustees` under the next
    /// generation, above every one used (cloud-recovery.md §3, round 7):
    /// after a rollback (`rollback`: who does not ack is chased once), or
    /// for a set of a build that kept no shares. The config is written
    /// first over the record read (round 9 of the review, 3); then the
    /// generation in force becomes it and the app writes the escrow again;
    /// a share that does not leave is owed. vcloud's record above all this
    /// device knows, or no config there, or a refused write: the set is
    /// stale. On an error the set is as it was. The caller saves the set.
    async fn redeal(&self, trustees: &mut Trustees, rollback: bool) -> Result<(), CloudError> {
        let Some(rk) = escrow::load_rk(self.boxed.as_ref()).await? else {
            // No key in force: nothing of it is owed.
            trustees.resend_owed = false;
            return Ok(());
        };
        // No deal without vcloud's record; one above all this device knows
        // is another device's set, and this one stops (round 8, 1 and 8);
        // so does a config gone (round 9, 2б).
        let record = self.record().await?;
        if record.gone {
            trustees.go_stale(trustees.gone_reason());
            return Ok(());
        }
        if trustees.superseded_by(&record) {
            trustees.go_stale(StaleReason::Superseded);
            return Ok(());
        }
        let generation = escrow::take_generation(self.boxed.as_ref(), record.generation, trustees.generation).await?;
        let mut dealt = trustees.clone();
        self.deal(&mut dealt, &rk, generation, None).await?;
        // The write is written down before it is asked (row 123): kept as
        // this device's whatever becomes of its answer (round 12, 1 and 2).
        trustees.unanswered(&dealt);
        save(self.boxed.as_ref(), trustees).await?;
        match self.write_config(&dealt, &rk, record.generation).await {
            Ok(kept) => (dealt.hashed, dealt.stated) = (kept.hashed, kept.stated),
            Err(e) if e.is(words::GENERATION_STALE) => {
                trustees.refused(&dealt);
                trustees.go_stale(StaleReason::Superseded);
                return Ok(());
            }
            Err(e) => {
                // It may stand: the deal is owed.
                if answer_unknown(&e) {
                    trustees.owe_deal();
                }
                return Err(e);
            }
        }
        // vcloud took the write: its generation is used for good.
        escrow::note_top(self.boxed.as_ref(), generation).await?;
        escrow::save_rk(self.boxed.as_ref(), &rk, generation).await?;
        if rollback {
            dealt.redealt_at = Some(self.now());
        }
        *trustees = dealt;
        // The set first, the shares after: an ack that comes at once finds
        // the generation it is for.
        save(self.boxed.as_ref(), trustees).await?;
        let address = escrow::address_of_key(&rk)?;
        self.send_owed(trustees, &address).await;
        if let Some(changed) = &self.escrow_changed {
            changed();
        }
        Ok(())
    }

    /// The generation vcloud records for the owner (`GET /account`): the
    /// floor of every deal on every device (round 8 of the review, 1).
    async fn floor(&self) -> Result<u32, CloudError> {
        Ok(self.record().await?.generation)
    }

    /// vcloud's record of the owner's config (`GET /account`): its
    /// generation (0: none) and whether the config is gone.
    async fn record(&self) -> Result<Record, CloudError> {
        let recovery = self.api.account().await?.recovery;
        Ok(Record {
            gone: recovery.as_ref().is_some_and(|r| !r.configured),
            generation: recovery.as_ref().and_then(|r| r.generation).unwrap_or(0),
            deal: recovery.and_then(|r| r.deal),
        })
    }

    /// `PUT …/recovery/config` of the deal `trustees` of `rk`, written only
    /// over the record `expect` read as its floor (round 9 of the review,
    /// 3): `generation_stale` when another device wrote since. With it the
    /// statement of the deal, which the client signs with the account
    /// (cloud-recovery.md §8.5). What vcloud keeps of the set.
    async fn write_config(&self, trustees: &Trustees, rk: &RecoveryKey, expect: u32) -> Result<Kept, CloudError> {
        let hash = set_hash_of(rk);
        let (config, set) = self.put_config(trustees, &hash, expect).await;
        let config = config?;
        older_vcloud(&config);
        // An answer of another generation is no write of this deal (round
        // 11, 3).
        if config.generation != trustees.generation {
            return Err(CloudError::new(
                words::GENERATION_STALE,
                format!("vcloud answered generation {} for {}", config.generation, trustees.generation),
            ));
        }
        Ok(Kept {
            hashed: config.set_hash.as_deref() == Some(hash.as_str()),
            stated: set.is_some() && config.statement.map(|s| s.set) == set,
        })
    }

    /// One `PUT` of the config of `trustees` with the hash of its set and
    /// the statement of its shares, over the record of generation `expect`.
    /// A statement vcloud refuses (`statement_invalid`: nothing was
    /// written) never keeps a set from being written: the config is asked
    /// again without it, and the set stays without a statement there. With
    /// the answer, the text of the statement that went with the write
    /// answered.
    async fn put_config(&self, trustees: &Trustees, hash: &str, expect: u32) -> (Result<crate::api::RecoveryConfig, CloudError>, Option<String>) {
        let put = |set: Option<String>| {
            let (k, n, generation) = (trustees.k, trustees.n, trustees.generation);
            self.api.recovery_config_put(k, n, generation, Some(hash.to_string()), Some(expect), deal_of(trustees), set)
        };
        let set = statement_of(trustees);
        match put(set.clone()).await {
            Err(e) if set.is_some() && e.is(STATEMENT_INVALID) => {
                eprintln!("cloud: vcloud refused the statement of the set, the config is written without it: {e}");
                (put(None).await, None)
            }
            answer => (answer, set),
        }
    }

    /// The write of the config of `dealt` is about to be asked: written
    /// down first (row 123 of the plan), in the set in place (`before`) or,
    /// when no set stands on this device, in [`KEY_INTENTS`].
    async fn intend(&self, before: Option<&mut Trustees>, dealt: &Trustees) -> Result<(), CloudError> {
        if let Some(before) = before {
            before.unanswered(dealt);
            return save(self.boxed.as_ref(), before).await;
        }
        let Some(deal) = deal_of(dealt) else {
            return Ok(());
        };
        let mut intents = load_intents(self.boxed.as_ref()).await?;
        if intents.len() >= UNANSWERED_KEPT {
            intents.remove(0);
        }
        intents.push(Intent { generation: dealt.generation, deal, asked_at: self.now() });
        save_intents(self.boxed.as_ref(), &intents).await
    }

    /// vcloud compared and refused the write of `dealt`: what
    /// [`Self::intend`] wrote down of it is forgotten.
    async fn not_written(&self, before: Option<&mut Trustees>, dealt: &Trustees) -> Result<(), CloudError> {
        if let Some(before) = before {
            before.refused(dealt);
            return save(self.boxed.as_ref(), before).await;
        }
        let Some(deal) = deal_of(dealt) else {
            return Ok(());
        };
        let mut intents = load_intents(self.boxed.as_ref()).await?;
        intents.retain(|i| !(i.generation == dealt.generation && i.deal == deal));
        save_intents(self.boxed.as_ref(), &intents).await
    }

    /// The pass of a device without a set (row 123 of the plan): a first
    /// setup whose write stands on vcloud while its answer was never read
    /// left a config there and nothing here — no set, and no share with
    /// anybody (the shares leave after the answer and the set). vcloud
    /// would promise a recovery through trusted people that nobody can
    /// give, and the screen has no set to turn off. The record that is
    /// this device's write, its generation and deal both, is deleted
    /// (expecting it: another device's write since is left alone), and
    /// what was written down forgotten. A write asked long ago that is not
    /// there cannot land any more ([`INTENT_LIVES_SECS`]). Under the lane.
    async fn settle_intents(&self) -> Result<(), CloudError> {
        let intents = load_intents(self.boxed.as_ref()).await?;
        if intents.is_empty() {
            return Ok(());
        }
        let record = self.record().await?;
        let mine = !record.gone
            && record
                .deal
                .as_deref()
                .is_some_and(|deal| intents.iter().any(|i| i.generation == record.generation && i.deal == deal));
        if mine {
            match self.api.recovery_config_delete(Some(record.generation)).await {
                Ok(()) => {}
                Err(e) if e.is(words::GENERATION_STALE) => {}
                Err(e) => return Err(e),
            }
            // vcloud forgets its record with the config: the next deal
            // here still goes above the generation spent.
            escrow::note_top(self.boxed.as_ref(), record.generation).await?;
            return self.boxed.delete(KEY_INTENTS).await;
        }
        let now = self.now();
        let live: Vec<Intent> =
            intents.iter().filter(|i| i.asked_at <= now && now - i.asked_at < INTENT_LIVES_SECS).cloned().collect();
        if live.len() != intents.len() {
            save_intents(self.boxed.as_ref(), &live).await?;
        }
        Ok(())
    }

    /// The people of `trustees` whose shares are kept in it (a set of this
    /// build); else a share sent again is a deal anew.
    fn kept_shares(trustees: &Trustees) -> bool {
        trustees.people.iter().all(|p| p.share.is_some())
    }

    /// `recovery.share.revoke` of `generation` to `pubkey`, as best it goes;
    /// naming the share by its digest when it is known here (round 8, 7).
    async fn send_revoke(&self, pubkey: &str, generation: u32, digest: Option<String>) -> bool {
        let mut fields = Map::new();
        fields.insert("npub".into(), Value::String(self.me.clone()));
        fields.insert("generation".into(), Value::from(generation));
        if let Some(digest) = digest {
            fields.insert("digest".into(), Value::String(digest));
        }
        self.notes.send(Note::new(T_REVOKE, fields), pubkey).await.is_ok()
    }

    /// §8.1: `people` (3 to 7 approved contacts, each once) hold the shares
    /// of the key in force, any `k` of them enough. A set in place is
    /// replaced: everyone chosen gets a fresh share of the same generation,
    /// whoever is no longer chosen a revoke; this is also «Заменить» one
    /// person. Then `PUT /cloud/v1/recovery/config`. The escrow is written
    /// again by the caller (its `recovery` numbers changed).
    pub async fn setup(
        &self,
        k: u8,
        people: Vec<ApprovedContact>,
        approved: &[ApprovedContact],
    ) -> Result<TrusteesStatus, CloudError> {
        self.setup_formed(k, people, approved, None).await
    }

    /// [`Self::setup`] with the wraps of the shares decided already
    /// ([`Self::set_form`], in the order of `people`): the escrow was
    /// written by them before, and the shares leave as it says.
    pub async fn setup_formed(
        &self,
        k: u8,
        people: Vec<ApprovedContact>,
        approved: &[ApprovedContact],
        forms: Option<Vec<bool>>,
    ) -> Result<TrusteesStatus, CloudError> {
        self.check_set(k, &people, approved)?;
        let n = u8::try_from(people.len()).unwrap_or(u8::MAX);
        let _lane = LANE.lock().await;
        self.set_up(k, n, people, forms).await
    }

    /// Whether `people` with the threshold `k` are a set of §8.1: 3 to 7
    /// approved contacts, each once and not myself, `2 ≤ k ≤ n`. Nothing
    /// is changed and nothing sent.
    pub fn check_set(&self, k: u8, people: &[ApprovedContact], approved: &[ApprovedContact]) -> Result<(), CloudError> {
        let n = u8::try_from(people.len()).unwrap_or(u8::MAX);
        if !(MIN_PEOPLE..=MAX_PEOPLE).contains(&n) {
            return Err(CloudError::new(
                words::TRUSTEES_COUNT,
                "choose from 3 to 7 trusted people",
            ));
        }
        for (i, p) in people.iter().enumerate() {
            if unhex32(&p.pubkey).is_none() {
                return Err(CloudError::new(code::BAD_REQUEST, "a key is 64 hex in lower case"));
            }
            if p.pubkey == self.me || people[..i].iter().any(|q| q.pubkey == p.pubkey) {
                return Err(CloudError::new(
                    words::TRUSTEES_COUNT,
                    "every trusted person is chosen once, and not yourself",
                ));
            }
            if !approved.iter().any(|a| a.pubkey == p.pubkey) {
                return Err(CloudError::new(
                    words::NOT_APPROVED,
                    format!("{} is not an approved contact", p.pubkey),
                ));
            }
        }
        if !(shamir::MIN_THRESHOLD <= k && k <= n) {
            return Err(CloudError::new(words::THRESHOLD, "2 ≤ k ≤ n"));
        }
        Ok(())
    }

    /// The rest of [`Self::setup`], under its lane, once the set is known
    /// to be a set.
    async fn set_up(
        &self,
        k: u8,
        n: u8,
        people: Vec<ApprovedContact>,
        forms: Option<Vec<bool>>,
    ) -> Result<TrusteesStatus, CloudError> {
        // A reissue the person confirmed deals to the people in place
        // itself, and is waited for. New words that only wait for the
        // person's word never stand in the way: they are given up below,
        // once the setup can no longer fail before its write.
        if crate::reissue::load_pending(self.boxed.as_ref()).await?.is_some_and(|p| !p.waits()) {
            return Err(CloudError::new(
                escrow::words::REISSUE_PENDING,
                "new words are being put in force on this device; the people are set up after it",
            ));
        }
        let rk = escrow::load_rk(self.boxed.as_ref())
            .await?
            .ok_or_else(|| CloudError::new(words::RK_NOT_ISSUED, "issue the Recovery Key first"))?;
        // Nobody without a key record joins a set of an account with the
        // protection (variant A, `trustee_needs_update`): decided before
        // the floor is read and a generation taken — a refusal leaves the
        // box, vcloud and the set in place as they were.
        let forms = Some(self.chosen_forms(&escrow::address_of_key(&rk)?, &people, forms).await?);
        let mut before = load(self.boxed.as_ref()).await?;
        let now = self.now();
        // Every setup is a new deal under a new generation, above vcloud's
        // record (§8.1, round 8, 1): dealt in memory, the config written
        // over the record read (round 9, 3), and only then the shares.
        // Another device that wrote the config a moment before (`409`) is
        // dealt above once more; twice, nothing leaves and the set of this
        // device is stale. A write whose answer did not come may stand: the
        // set in place owes a deal of the key in force, which the next pass
        // makes above it (round 9, 8).
        let mut raced = false;
        let (mut trustees, kept) = loop {
            let floor = self.floor().await?;
            let generation =
                escrow::take_generation(self.boxed.as_ref(), floor, before.as_ref().map_or(0, |b| b.generation)).await?;
            let mut trustees = Trustees {
                k,
                n,
                generation,
                people: people
                    .iter()
                    .enumerate()
                    .map(|(i, p)| Trustee {
                        pubkey: p.pubkey.clone(),
                        name: p.name.clone(),
                        index: i as u8 + 1,
                        sent_at: now,
                        acked_at: None,
                        pinged_at: None,
                        ponged_at: None,
                        resent_at: None,
                        hybrid: None,
                        chased: false,
                        share: None,
                        owed: false,
                    })
                    .collect(),
                updated_at: now,
                hashed: false,
                stated: false,
                resend_owed: false,
                set_hybrid: false,
                redealt_at: None,
                stale: false,
                stale_reason: None,
                unanswered_writes: Vec::new(),
                delete_sent: None,
            };
            self.deal(&mut trustees, &rk, generation, forms.clone()).await?;
            // New words that only wait for the person's word are given
            // up (row 134 of the plan, `reissue::drop_waiting`): the set
            // is made of the key in force, and a set must never be
            // blocked by words the person left on a card. Only here,
            // right before the write: a setup refused above — no key, no
            // answer of vcloud, someone without a key record, a key whose
            // escrow carried the secret — leaves them waiting. Under the
            // lane all along, which a confirmation takes before it writes
            // the person's word.
            crate::reissue::drop_waiting(self.boxed.as_ref()).await?;
            // The write is written down before it is asked (row 123 of the
            // plan): in the set in place, or beside it when none stands
            // yet — the answer may never be read (the process dies, a
            // gateway fails after the server wrote, the request is
            // replayed), and the record is still known as this device's.
            self.intend(before.as_mut(), &trustees).await?;
            match self.write_config(&trustees, &rk, floor).await {
                Ok(kept) => break (trustees, kept),
                Err(e) if e.is(words::GENERATION_STALE) => {
                    // vcloud compared and refused: nothing was written.
                    self.not_written(before.as_mut(), &trustees).await?;
                    if !raced {
                        raced = true;
                        continue;
                    }
                    if let Some(before) = before.as_mut() {
                        before.go_stale(StaleReason::Superseded);
                        save(self.boxed.as_ref(), before).await?;
                        self.tell().await;
                    }
                    return Err(e);
                }
                Err(e) => {
                    // It may stand: the set in place owes a deal of the
                    // key in force at once when no answer came; any other
                    // failure leaves the write kept, and the pass looks
                    // whether it stands ([`Trustees::landed`]).
                    if let Some(before) = before.as_mut().filter(|_| answer_unknown(&e)) {
                        before.owe_deal();
                        save(self.boxed.as_ref(), before).await?;
                        self.tell().await;
                    }
                    return Err(e);
                }
            }
        };
        // vcloud took the write: its generation is used for good.
        escrow::note_top(self.boxed.as_ref(), trustees.generation).await?;
        escrow::save_rk(self.boxed.as_ref(), &rk, trustees.generation).await?;
        (trustees.hashed, trustees.stated) = (kept.hashed, kept.stated);
        // The set first, the shares after: an ack that comes at once finds
        // the person it is for. A share that does not leave is owed; the
        // set is not taken back (round 7, 4).
        save(self.boxed.as_ref(), &trustees).await?;
        // The set stands: what a first setup wrote down is its own now.
        self.boxed.delete(KEY_INTENTS).await?;
        self.send_owed(&mut trustees, &escrow::address_of_key(&rk)?).await;
        save(self.boxed.as_ref(), &trustees).await?;
        if let Some(before) = before {
            for gone in before
                .people
                .iter()
                .filter(|p| !people.iter().any(|q| q.pubkey == p.pubkey))
            {
                self.send_revoke(&gone.pubkey, before.generation, gone.share.as_ref().and_then(DealtShare::digest)).await;
            }
        }
        self.tell().await;
        Ok(status_of(Some(&trustees), now))
    }

    /// «Выключить восстановление» of the trusted people: a revoke to every
    /// one of them, the config deleted on the server, the set forgotten. A
    /// set that is stale, or whose config on vcloud is gone or another
    /// device's (its record above the set), is turned off on this device
    /// alone: the revokes only of the shares known by their digests, no
    /// config deleted and the numbers of the escrow left as they are
    /// (round 9 of the review, 2б).
    ///
    /// «Another device's» is judged as the check judges it: a record above
    /// the set is this device's own only when it is the generation of its
    /// write whose answer never came (round 11, 1; `top` says nothing: an
    /// attempt that wrote nothing raises it). The config is deleted first,
    /// expecting the record read (round 10, 5 and 12): an error leaves the
    /// set and its shares as they were, and `409` (another device wrote a
    /// moment ago) turns the set off here alone. A `DELETE` is marked on
    /// the set before it is asked (`delete_sent`; row 123 of the plan: an
    /// answer never read — the process died, no host answered — is
    /// remembered too); the config gone then is this device's deletion,
    /// finished with the numbers off (round 11, 4). A record with another
    /// deal than this set's, at any generation, is another device's
    /// ([`Trustees::superseded_by`]): the deletion dropped vcloud's floor,
    /// and a set made since may stand at or below this one.
    pub async fn disable(&self) -> Result<u32, CloudError> {
        let _lane = LANE.lock().await;
        let Some(mut trustees) = load(self.boxed.as_ref()).await? else {
            return Err(CloudError::new(words::NOT_SET_UP, "no trusted people on this device"));
        };
        let alone = if trustees.stale && trustees.delete_sent.is_none() {
            true
        } else {
            let record = self.record().await?;
            if record.gone {
                trustees.delete_sent.is_none()
            } else if trustees.superseded_by(&record) {
                true
            } else {
                // Written down before the request (row 123 of the plan):
                // the answer may never be read, and the config gone then
                // is still this device's deletion. An answer that did
                // not come leaves the mark; `409` is vcloud's own
                // comparison, and the set goes with it below; any other
                // refusal is settled by a second read (below).
                trustees.delete_sent = Some(record.generation);
                save(self.boxed.as_ref(), &trustees).await?;
                match self.api.recovery_config_delete(Some(record.generation)).await {
                    Ok(()) => false,
                    Err(e) if e.is(words::GENERATION_STALE) => true,
                    Err(e) if answer_unknown(&e) => return Err(e),
                    Err(e) => {
                        // A refusal vcloud answered. It may be the answer
                        // of a second host after the first took the
                        // request and lost its answer, so the record is
                        // read again: gone — the deletion is this
                        // device's and the set goes on below; still there
                        // — nothing was deleted and the mark goes, or a
                        // config another device removes later would be
                        // read as this device's deletion. A read that
                        // fails leaves the mark.
                        match self.record().await {
                            Ok(after) if after.gone => false,
                            Ok(_) => {
                                trustees.delete_sent = None;
                                save(self.boxed.as_ref(), &trustees).await?;
                                return Err(e);
                            }
                            Err(_) => return Err(e),
                        }
                    }
                }
            }
        };
        let revoked = self.revoke_everyone(&trustees, alone).await;
        // vcloud forgets its record with the config: the next deal here
        // still goes above this set (round 8, 1).
        escrow::note_top(self.boxed.as_ref(), trustees.generation).await?;
        self.boxed.delete(KEY_TRUSTEES).await?;
        if !alone {
            // The next escrow says 0 of 0 on this device's word, whatever
            // another device left at the address.
            escrow::numbers_off(self.boxed.as_ref()).await?;
        }
        self.tell().await;
        Ok(revoked)
    }

    /// A revoke of the generation in force to every trusted person, best
    /// effort (plan 4.6, the deletion of the account); how many went.
    pub async fn revoke_all(&self) -> Result<u32, CloudError> {
        match load(self.boxed.as_ref()).await? {
            Some(trustees) => Ok(self.revoke_everyone(&trustees, false).await),
            None => Ok(0),
        }
    }

    /// [`Self::revoke_all`] of `trustees`, read before the box of the
    /// account was erased (the deletion of the account revokes after the
    /// server deleted it; merge of 5б, Fable 2.3); how many went.
    pub async fn revoke_set(&self, trustees: &Trustees) -> u32 {
        self.revoke_everyone(trustees, false).await
    }

    /// A revoke of the set's generation to each of its people, naming the
    /// share dealt to them when it is kept; with `by_digest`, only those:
    /// a revoke by the generation alone could drop another device's share
    /// (round 9, 2б). How many went.
    async fn revoke_everyone(&self, trustees: &Trustees, by_digest: bool) -> u32 {
        let mut revoked = 0;
        for p in &trustees.people {
            let digest = p.share.as_ref().and_then(DealtShare::digest);
            if by_digest && digest.is_none() {
                continue;
            }
            if self.send_revoke(&p.pubkey, trustees.generation, digest).await {
                revoked += 1;
            }
        }
        revoked
    }

    /// `recovery.share.ack` from `from`: counted by the person, not the
    /// device; `npub` must be mine and `generation` the one out there.
    pub async fn on_ack(&self, from: &str, fields: &Map<String, Value>) -> Result<bool, CloudError> {
        let _lane = LANE.lock().await;
        let Some(mut trustees) = load(self.boxed.as_ref()).await? else {
            return Ok(false);
        };
        // A deal owed after a rollback: the generation of the set is revoked
        // (round 8, 3).
        if trustees.resend_owed
            || fields.get("npub").and_then(Value::as_str) != Some(self.me.as_str())
            || fields.get("generation").and_then(Value::as_u64) != Some(u64::from(trustees.generation))
        {
            return Ok(false);
        }
        let index = fields.get("index").and_then(Value::as_u64);
        let now = self.now();
        let Some(person) = trustees
            .people
            .iter_mut()
            .find(|p| p.pubkey == from && index.is_none_or(|i| i == u64::from(p.index)))
        else {
            return Ok(false);
        };
        // An ack of another share than the one dealt to them (round 8, 7).
        if person.acked_at.is_some() || person.other_share(fields) {
            return Ok(false);
        }
        person.acked_at = Some(now);
        person.owed = false;
        trustees.updated_at = now;
        save(self.boxed.as_ref(), &trustees).await?;
        self.tell().await;
        Ok(true)
    }

    /// `recovery.share.pong` from `from`: «have» marks the share alive;
    /// «have: false» after the last share sends it again, to them alone and
    /// the same bytes (round 7 of the review, 5).
    pub async fn on_pong(&self, from: &str, fields: &Map<String, Value>) -> Result<bool, CloudError> {
        let _lane = LANE.lock().await;
        let Some(mut trustees) = load(self.boxed.as_ref()).await? else {
            return Ok(false);
        };
        if trustees.resend_owed
            || fields.get("npub").and_then(Value::as_str) != Some(self.me.as_str())
            || fields.get("generation").and_then(Value::as_u64) != Some(u64::from(trustees.generation))
        {
            return Ok(false);
        }
        let now = self.now();
        let Some(person) = trustees.people.iter_mut().find(|p| p.pubkey == from) else {
            return Ok(false);
        };
        // «Have» another share than theirs is as good as none (round 8, 7).
        let have = fields.get("have").and_then(Value::as_bool).unwrap_or(false) && !person.other_share(fields);
        let mut lost = Vec::new();
        if have {
            person.ponged_at = Some(now);
            if person.acked_at.is_none() {
                person.acked_at = Some(now);
            }
            person.owed = false;
        } else if person.resent_at.is_none_or(|at| at < person.sent_at) {
            // One device of theirs lost the share: it goes again to them.
            lost.push(person.pubkey.clone());
        }
        if !lost.is_empty() {
            self.send_what_is_owed(&mut trustees, &lost).await;
        }
        trustees.updated_at = now;
        save(self.boxed.as_ref(), &trustees).await?;
        self.tell().await;
        Ok(true)
    }

    /// The health round (§8.3): a ping to everyone whose last ping is 90
    /// days old (or who was never pinged, with `force`), the shares sent
    /// again to whoever did not answer a ping within a week. Once a day,
    /// and «Проверить» on the screen with `force`.
    pub async fn check(&self, force: bool) -> Result<TrusteesStatus, CloudError> {
        let _lane = LANE.lock().await;
        let Some(mut trustees) = load(self.boxed.as_ref()).await? else {
            self.without_a_set().await;
            return Ok(status_of(None, self.now()));
        };
        let now = self.now();
        // vcloud records a generation above all this device knows: another
        // device set the people up since, and this set is no longer sent
        // anything from here (round 8, 8); so with no config there at all
        // (another device turned the recovery off, round 9, 2б). Asked once
        // a round; no answer leaves the round as it was.
        if !trustees.stale {
            if let Ok(record) = self.record().await {
                let why = if record.gone {
                    Some(trustees.gone_reason())
                } else if trustees.superseded_by(&record) {
                    Some(StaleReason::Superseded)
                } else {
                    None
                };
                if let Some(why) = why {
                    trustees.go_stale(why);
                    save(self.boxed.as_ref(), &trustees).await?;
                    self.tell().await;
                } else if trustees.landed(&record) {
                    // This device's own write stands above the set: the
                    // deal owed is made below (row 123).
                    save(self.boxed.as_ref(), &trustees).await?;
                }
            }
        }
        if trustees.stale {
            return Ok(status_of(Some(&trustees), now));
        }
        let mut changed = false;
        // Whoever acked and did not answer a ping within a week.
        let lost: Vec<String> = trustees
            .people
            .iter()
            .filter(|p| p.acked_at.is_some() && health_of(p, now) == Health::Unconfirmed)
            .map(|p| p.pubkey.clone())
            .collect();
        for p in trustees.people.iter_mut() {
            let due = match p.pinged_at {
                None => force || now.saturating_sub(p.sent_at) >= PING_EVERY_SECS,
                Some(at) => force || now.saturating_sub(at) >= PING_EVERY_SECS,
            };
            if due && p.acked_at.is_some() {
                let mut fields = Map::new();
                fields.insert("generation".into(), Value::from(trustees.generation));
                let mut note = Note::new(T_PING, fields);
                note.expires_at = Some(now + WEEK_SECS);
                if self.notes.send(note, &p.pubkey).await.is_ok() {
                    p.pinged_at = Some(now);
                    changed = true;
                }
            }
        }
        if self.send_what_is_owed(&mut trustees, &lost).await {
            changed = true;
        }
        if trustees.lacks_record() && self.write_hash(&mut trustees).await {
            changed = true;
        }
        if changed {
            trustees.updated_at = now;
            save(self.boxed.as_ref(), &trustees).await?;
            self.tell().await;
        }
        Ok(status_of(Some(&trustees), now))
    }

    /// The hourly pass, and the open of the lock (review of the branch, 5
    /// and 9): the shares owed after a rollback go, and vcloud gets the
    /// hash of a set it does not keep yet.
    pub async fn settle(&self) -> Result<(), CloudError> {
        let _lane = LANE.lock().await;
        let Some(mut trustees) = load(self.boxed.as_ref()).await? else {
            self.without_a_set().await;
            return Ok(());
        };
        // A write of this device whose answer was never read may stand on
        // vcloud above the set (row 123 of the plan): asked only while one
        // is written down; no answer leaves the pass as it was.
        let mut changed = false;
        if !trustees.stale && !trustees.resend_owed && !trustees.unanswered_writes.is_empty() {
            if let Ok(record) = self.record().await {
                changed = trustees.landed(&record);
            }
        }
        if self.send_what_is_owed(&mut trustees, &[]).await {
            changed = true;
        }
        if trustees.lacks_record() && !trustees.stale && !self.no_hash.load(Ordering::Relaxed) && self.write_hash(&mut trustees).await {
            changed = true;
        }
        if changed {
            save(self.boxed.as_ref(), &trustees).await?;
            self.tell().await;
        }
        Ok(())
    }

    /// [`Self::settle_intents`] at a pass, its failure said in the journal
    /// (the lock closed, no host: the next pass).
    async fn without_a_set(&self) {
        if let Err(e) = self.settle_intents().await {
            if !e.is(code::LOCKED) && !e.is(code::NO_HOST) {
                eprintln!("cloud: a first setup whose answer was lost was not looked at: {e}");
            }
        }
    }

    /// What is owed to the trusted people, never while a reissue is under
    /// way (its own shares go, or it rolls back and deals these — F8): the
    /// deal of the key in force after a rollback, the shares of `lost`
    /// (their devices lost them, or they did not answer a ping) sent to
    /// them again, the chase six hours after a rollback, and every share
    /// owed — each the bytes dealt, to its person alone (round 7 of the
    /// review). A set of a build that kept no shares is dealt anew instead.
    /// Whether the set changed; the caller saves it.
    async fn send_what_is_owed(&self, trustees: &mut Trustees, lost: &[String]) -> bool {
        if trustees.stale || self.reissue_under_way().await {
            return false;
        }
        if !trustees.resend_owed && escrow::load_rk(self.boxed.as_ref()).await.ok().flatten().is_some() {
            match escrow::load_generation(self.boxed.as_ref()).await {
                // A set above the key in force with no reissue under way: a
                // rollback whose revoke never reached it. Its generation is
                // dead; the deal of the key in force is owed (round 8, 4).
                Ok(in_force) if trustees.generation > in_force => trustees.owe_deal(),
                // Below it: another device with the same words dealt above
                // (the escrow brought its generation, round 8, 6).
                Ok(in_force) if trustees.generation < in_force => {
                    trustees.go_stale(StaleReason::Superseded);
                    return true;
                }
                _ => {}
            }
        }
        if trustees.resend_owed {
            if let Err(e) = self.redeal(trustees, true).await {
                eprintln!("cloud: the key in force was not dealt anew after a rollback: {e}");
            }
            // Dealt, stale, or still owed: the set is saved either way.
            return true;
        }
        let address = match self.in_force_address(trustees).await {
            Ok(Some(address)) => address,
            _ => return false,
        };
        let now = self.now();
        let mut changed = false;
        if !lost.is_empty() {
            if !Self::kept_shares(trustees) {
                let before = trustees.clone();
                return match self.redeal(trustees, false).await {
                    Ok(()) => true,
                    Err(e) => {
                        eprintln!("cloud: the shares of an older set were not dealt anew: {e}");
                        // A write whose answer did not come left the deal
                        // owed and the write kept: the set is saved (round
                        // 12 of the review, 2).
                        *trustees != before
                    }
                };
            }
            for p in trustees.people.iter_mut().filter(|p| lost.contains(&p.pubkey)) {
                p.owed = true;
                p.sent_at = now;
                p.resent_at = Some(now);
                p.acked_at = None;
                p.pinged_at = None;
            }
            changed = true;
        }
        if trustees.redealt_at.is_some_and(|at| now >= at.saturating_add(CHASE_AFTER_SECS)) {
            for p in trustees
                .people
                .iter_mut()
                .filter(|p| p.acked_at.is_none() && !p.chased && !p.owed && p.share.is_some())
            {
                p.owed = true;
                p.chased = true;
                changed = true;
            }
        }
        if trustees.people.iter().any(|p| p.owed) {
            self.send_owed(trustees, &address).await;
            trustees.updated_at = now;
            changed = true;
        }
        changed
    }

    /// The end of step 5 of a reissue: the shares of `trustees` (the set
    /// of the new key, saved) that are still owed are sent under `lane`,
    /// then — the lane let go — the acks of `k` of the people are waited
    /// for, [`Self::ack_patience`] long.
    async fn send_and_wait<G>(&self, lane: G, trustees: &mut Trustees, rk: &RecoveryKey) -> Result<(), CloudError> {
        let owed = self.send_owed(trustees, &escrow::address_of_key(rk)?).await;
        save(self.boxed.as_ref(), trustees).await?;
        let left = trustees.people.len().saturating_sub(owed);
        drop(lane);
        self.tell().await;
        if left < usize::from(trustees.k) {
            return Err(CloudError::new(
                words::SHARES_NOT_ACKED,
                format!("{left} of {} shares left, {} needed", trustees.people.len(), trustees.k),
            ));
        }
        let deadline = tokio::time::Instant::now() + self.ack_patience;
        loop {
            let (acked, k) = self.acked().await?;
            if acked >= k {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CloudError::new(
                    words::SHARES_NOT_ACKED,
                    format!("{acked} of {k} trusted people confirmed the new shares"),
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// A reissue is under way on this device, or the box cannot tell.
    /// New words that only wait for the person's word are none (row 134
    /// of the plan): the key in force is the old one, its shares stand,
    /// and what is owed of them goes as ever.
    async fn reissue_under_way(&self) -> bool {
        match crate::reissue::load_pending(self.boxed.as_ref()).await {
            Ok(None) => false,
            Ok(Some(pending)) => !pending.waits(),
            Err(_) => true,
        }
    }

    /// The config written again with the hash of the set in force and the
    /// statement of its shares, for a set made before vcloud kept them
    /// (third review, 3; cloud-recovery.md §8.5); whether what vcloud keeps
    /// of it changed. Only while the key of this device is the set's, and
    /// only over the record of this set (round 9, 3). The hash written:
    /// `hashed` set; vcloud records another generation (`409`): the set is
    /// stale (round 8, 8). Whether the set changed.
    /// Never while a deal is owed or the set is stale (round 10, 3): the
    /// record may be this device's own write whose answer was lost, and the
    /// set's generation under it would be refused as another device's.
    async fn write_hash(&self, trustees: &mut Trustees) -> bool {
        if trustees.resend_owed || trustees.stale {
            return false;
        }
        let rk = match escrow::load_rk(self.boxed.as_ref()).await {
            Ok(Some(rk)) => rk,
            _ => return false,
        };
        if escrow::load_generation(self.boxed.as_ref()).await.ok() != Some(trustees.generation) {
            return false;
        }
        // Only over the record of this very set, its deal too (row 123 of
        // the plan): vcloud compares the generation alone, and another
        // device's set made after a deletion may stand at this one's.
        match self.record().await {
            Ok(record) if record.gone => {
                trustees.go_stale(trustees.gone_reason());
                return true;
            }
            Ok(record) if trustees.superseded_by(&record) => {
                trustees.go_stale(StaleReason::Superseded);
                return true;
            }
            // This device's own write above the set: the pass deals.
            Ok(record) if record.generation != trustees.generation => return false,
            Ok(_) => {}
            Err(e) => {
                eprintln!("cloud: the hash of the set was not written, the record was not read: {e}");
                return false;
            }
        }
        let hash = set_hash_of(&rk);
        let stated = statement_of(trustees).is_some();
        let (put, set) = self.put_config(trustees, &hash, trustees.generation).await;
        match put {
            Ok(config) => {
                older_vcloud(&config);
                let of_the_set = config.generation == trustees.generation;
                let hashed = config.set_hash.as_deref() == Some(hash.as_str()) && of_the_set;
                let kept = set.is_some() && config.statement.as_ref().map(|s| &s.set) == set.as_ref() && of_the_set;
                // No hash at all: a vcloud before 0.4.2; a hash, and the
                // statement this set has is not the one kept: a vcloud that
                // keeps none, or refused it — beside another one it keeps
                // too. The hourly pass asks neither again in this run.
                self.no_hash.store(config.set_hash.is_none() || (stated && !kept), Ordering::Relaxed);
                let changed = (hashed, kept) != (trustees.hashed, trustees.stated);
                (trustees.hashed, trustees.stated) = (hashed, kept);
                changed
            }
            Err(e) if e.is(words::GENERATION_STALE) => {
                trustees.go_stale(StaleReason::Superseded);
                true
            }
            Err(e) => {
                eprintln!("cloud: the hash of the set was not written: {e}");
                false
            }
        }
    }

    /// How many people acked the generation out there.
    async fn acked(&self) -> Result<(u8, u8), CloudError> {
        Ok(match load(self.boxed.as_ref()).await? {
            Some(t) => (t.people.iter().filter(|p| p.acked_at.is_some()).count() as u8, t.k),
            None => (0, 0),
        })
    }
}

impl ShareDelivery for Social {
    /// How the shares of a new key would leave for the trusted people in
    /// place: `Some(true)` when each of them has a key record, `Some(false)`
    /// when one has none, `None` without trusted people. Asked of the
    /// relays, with a real answer, as a set asks ([`Self::strict`] of the
    /// key in force): an account without the protection goes by what the
    /// messenger holds and waits for nothing (R5). Asked by a reissue
    /// before the escrow of the new key is sealed (cloud-recovery.md 8.7).
    fn form(&self) -> SeamFuture<'_, Option<bool>> {
        Box::pin(async move {
            let Some(trustees) = load(self.boxed.as_ref()).await? else {
                return Ok(None);
            };
            if trustees.people.is_empty() {
                return Ok(None);
            }
            let address = match escrow::load_rk(self.boxed.as_ref()).await? {
                Some(rk) => escrow::address_of_key(&rk)?,
                None => String::new(),
            };
            let wait = self.strict(&address).await?;
            let people = contacts_of(&trustees);
            let mut all = true;
            for person in &people {
                let hybrid = match self.notes.seal_form(&person.pubkey, wait).await {
                    Ok(hybrid) => hybrid,
                    Err(e) if e.is(code::NOT_SUPPORTED) => false,
                    Err(e) if relays_silent(&e) => {
                        return Err(CloudError::new(
                            words::TRUSTEE_KEY_UNKNOWN,
                            format!("no relay answered whether {} has a key record", person.pubkey),
                        ))
                    }
                    Err(e) => return Err(e),
                };
                all &= hybrid;
            }
            Ok(Some(all))
        })
    }

    /// vcloud's record, the floor of the generation of a reissue with
    /// trusted people (round 8, 1), and whether their config is gone
    /// (round 10, 6).
    fn floor(&self) -> SeamFuture<'_, crate::reissue::Floor> {
        Box::pin(async move {
            let record = self.record().await?;
            Ok(crate::reissue::Floor { generation: record.generation, gone: record.gone })
        })
    }

    /// The lane of the set, held by a reissue from its floor to its
    /// pending (round 10, 2).
    fn hold(&self) -> SeamFuture<'_, Option<crate::reissue::Held>> {
        Box::pin(async move { Ok(Some(Box::new(LANE.lock().await) as crate::reissue::Held)) })
    }

    /// The screen told that a reissue changed the set (marked it stale,
    /// round 12 of the review, 5): the event of [`Social::check`]. Reads the
    /// box only, so the lane may be held.
    fn changed(&self) -> SeamFuture<'_, ()> {
        Box::pin(async move {
            self.tell().await;
            Ok(())
        })
    }

    /// Step 5 of a reissue: the config of `generation` written over the
    /// record `floor` the reissue read (round 9 of the review, 3), the
    /// shares of `generation` under `rk` to the trusted people in place,
    /// then the wait for `k` acks. Nothing without trusted people.
    fn deliver<'a>(&'a self, rk: &'a RecoveryKey, generation: u32, floor: u32) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let lane = LANE.lock().await;
            let Some(before) = load(self.boxed.as_ref()).await? else {
                return Ok(());
            };
            // Nothing is sent and nothing changed when the deal or its
            // config is refused: another device wrote the config since
            // (`409`), and the set of this device is stale; a write whose
            // answer did not come may stand with the hash of a key the
            // rollback drops, and the key in force is owed a deal above it
            // (round 9, 8). From here the new set stands as it went — who
            // got their share, whose is owed — so that a rollback revokes it
            // and deals the key in force anew (round 7 of the review, 4).
            // The new deal takes over what a rollback owed (F8).
            let mut before = before;
            let mut trustees = before.clone();
            self.deal(&mut trustees, rk, generation, None).await?;
            // The write is written down before it is asked (row 123 of the
            // plan): the set in place knows it as this device's whatever
            // becomes of the answer, and the pass deals the key in force
            // above it when it stands ([`Trustees::landed`]).
            before.unanswered(&trustees);
            save(self.boxed.as_ref(), &before).await?;
            match self.write_config(&trustees, rk, floor).await {
                Ok(kept) => (trustees.hashed, trustees.stated) = (kept.hashed, kept.stated),
                Err(e) => {
                    if e.is(words::GENERATION_STALE) {
                        before.refused(&trustees);
                        before.go_stale(StaleReason::Superseded);
                    } else if answer_unknown(&e) {
                        before.owe_deal();
                    } else {
                        return Err(e);
                    }
                    save(self.boxed.as_ref(), &before).await?;
                    drop(lane);
                    self.tell().await;
                    return Err(e);
                }
            }
            // vcloud took the write: its generation is used for good.
            escrow::note_top(self.boxed.as_ref(), generation).await?;
            save(self.boxed.as_ref(), &trustees).await?;
            self.send_and_wait(lane, &mut trustees, rk).await
        })
    }

    /// Step 5 of a confirmation carried on: the set in place is the one
    /// [`Self::deliver`] dealt of `generation` at an earlier try, whose
    /// acks did not all come. Nothing is dealt and no config written: the
    /// shares still owed are sent and the acks waited for. A share nobody
    /// acked in [`CHASE_AFTER_SECS`] goes again, the bytes dealt: a relay
    /// keeps a note for days, a person may be away for longer, and nothing
    /// else sends while the confirmation is under way.
    fn again<'a>(&'a self, rk: &'a RecoveryKey, generation: u32) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let lane = LANE.lock().await;
            let Some(mut trustees) = load(self.boxed.as_ref()).await? else {
                return Ok(());
            };
            if trustees.generation != generation {
                return Err(CloudError::new(
                    words::SHARES_NOT_ACKED,
                    "the set in place is not the one this reissue dealt",
                ));
            }
            let now = self.now();
            for p in trustees.people.iter_mut().filter(|p| {
                p.acked_at.is_none() && !p.owed && p.share.is_some() && now.saturating_sub(p.sent_at) >= CHASE_AFTER_SECS
            }) {
                p.owed = true;
            }
            self.send_and_wait(lane, &mut trustees, rk).await
        })
    }

    /// `recovery.share.revoke` of `generation` to everyone. A generation
    /// newer than the key in force is a reissue rolled back: the key in
    /// force is dealt anew after the revoke under a generation above it, so
    /// that the people who replaced theirs hold a share again whatever
    /// order they read the notes in (round 7 of the review, 1 and 3).
    fn revoke(&self, generation: u32) -> SeamFuture<'_, ()> {
        Box::pin(async move {
            let _lane = LANE.lock().await;
            let Some(mut trustees) = load(self.boxed.as_ref()).await? else {
                return Ok(());
            };
            // The shares of the set are named when it is of that generation.
            let own = trustees.generation == generation;
            if !own && generation > trustees.generation {
                // A reissue whose deal or config was refused: no share of
                // it left this device, and a revoke by the generation alone
                // could drop another device's share of it (round 9, 3).
                return Ok(());
            }
            for p in &trustees.people {
                let digest = if own { p.share.as_ref().and_then(DealtShare::digest) } else { None };
                self.send_revoke(&p.pubkey, generation, digest).await;
            }
            let in_force = escrow::load_generation(self.boxed.as_ref()).await?;
            if generation > in_force && own {
                // A rollback: the key in force is dealt anew under a
                // generation above the revoked one (§3, round 7), owed
                // before it is tried — the people hold nothing of it now
                // (review of the branch, 9; round 8, 3).
                trustees.owe_deal();
                save(self.boxed.as_ref(), &trustees).await?;
                let dealt = self.redeal(&mut trustees, true).await;
                save(self.boxed.as_ref(), &trustees).await?;
                self.tell().await;
                dealt?;
            }
            let in_force = escrow::load_generation(self.boxed.as_ref()).await?;
            // The key of the set is in force (a reissue took, or was rolled
            // back): vcloud keeps its hash from now (third review, 3).
            if trustees.generation == in_force && trustees.lacks_record() && !trustees.stale && self.write_hash(&mut trustees).await {
                save(self.boxed.as_ref(), &trustees).await?;
            }
            Ok(())
        })
    }
}

/// The trusted people of `trustees` as contacts, in their order.
fn contacts_of(trustees: &Trustees) -> Vec<ApprovedContact> {
    trustees
        .people
        .iter()
        .map(|p| ApprovedContact {
            pubkey: p.pubkey.clone(),
            name: p.name.clone(),
        })
        .collect()
}

// ── The app ──────────────────────────────────────────────────────────────

fn stopped(what: &str) -> CloudError {
    CloudError::new(
        code::MESSENGER_STOPPED,
        format!("the messenger gives no {what} in this product"),
    )
}

/// The box `cloud` of the lock, through a seam in a test.
pub(crate) fn box_of<R: Runtime>(app: &AppHandle<R>) -> Arc<dyn LockBox> {
    crate::account::boxed(app)
}

/// The owner's side of the app: the seams of the messenger, the client of
/// the cloud, the box; the screens hear [`EVENT_TRUSTEES`].
pub async fn social_of<R: Runtime>(app: &AppHandle<R>) -> Result<Social, CloudError> {
    let notes = veydan_shell::seam::<dyn PeerNotes, _, _>(app).ok_or_else(|| stopped("notes"))?;
    let signer = veydan_shell::seam::<dyn Signer, _, _>(app).ok_or_else(|| stopped("signer"))?;
    let me = signer.pubkey().await?;
    let api = crate::client(app);
    let emitter = app.clone();
    let pq = veydan_shell::seam::<dyn PqAccount, _, _>(app);
    if app.try_state::<NoHash>().is_none() {
        app.manage(NoHash::default());
    }
    let no_hash = app.try_state::<NoHash>().map(|n| n.0.clone()).unwrap_or_default();
    let written = app.clone();
    Ok(Social::new(notes, box_of(app), api, me)
        .with_pq(pq)
        .with_no_hash(no_hash)
        .on_escrow_change(Arc::new(move || refresh_escrow_later(&written)))
        .on_change(Arc::new(move |status| {
            let _ = emitter.emit(EVENT_TRUSTEES, &status);
        })))
}

/// The approved contacts of the messenger, for the picker.
pub async fn approved_of<R: Runtime>(app: &AppHandle<R>) -> Result<Vec<ApprovedContact>, CloudError> {
    let contacts =
        veydan_shell::seam::<dyn Contacts, _, _>(app).ok_or_else(|| stopped("address book"))?;
    contacts.approved().await
}

/// What «Доверенные люди» shows; an empty, unconfigured status without the
/// messenger's seams or while the lock is closed.
#[tauri::command]
pub async fn cloud_trustees_status<R: Runtime>(
    app: AppHandle<R>,
) -> Result<TrusteesStatus, CloudError> {
    social_of(&app).await?.status().await
}

/// The contacts the picker offers (§8.1: `full_chat`).
#[tauri::command]
pub async fn cloud_contacts_approved<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Vec<ApprovedContact>, CloudError> {
    approved_of(&app).await
}

/// «Доверенные люди» → the chosen `people` with the threshold `k`: the
/// shares go, the config is written, the escrow carries the numbers.
/// `trustee_needs_update`: the account has the protection and someone
/// chosen has no key record (an app before it): nobody is added, the
/// screen names them ([`cloud_trustees_need_update`]) and asks them to
/// update (variant A, 2026-12-12). Nothing was sent and nothing written.
/// `recovery_reissue_first`: an escrow under the twelve words in force
/// carried the post-quantum secret of the account, and a share would
/// leave without the hybrid seal all the same — only where the messenger
/// cannot tell the wrap (`not_supported`): the screen issues new words
/// «for the trusted people» (`cloud_recovery_key_reissue` with
/// `for_shares`), the person writes them down, and the setup is asked
/// again. Nothing was sent.
#[tauri::command]
pub async fn cloud_trustees_setup<R: Runtime>(
    k: u8,
    people: Vec<ApprovedContact>,
    app: AppHandle<R>,
) -> Result<TrusteesStatus, CloudError> {
    let approved = approved_of(&app).await?;
    let social = social_of(&app).await?;
    social.check_set(k, &people, &approved)?;
    // A reissue under way deals to the people in place itself: refused
    // before the escrow is written with the numbers of this set (round 9
    // of the review, 10); the setup checks again under its lane.
    // Words that only wait for the person's word do not stand in the
    // way: the setup gives them up under its lane (row 134 of the plan).
    if crate::reissue::load_pending(box_of(&app).as_ref()).await?.is_some_and(|p| !p.waits()) {
        return Err(CloudError::new(
            escrow::words::REISSUE_PENDING,
            "new words are being put in force on this device; the people are set up after it",
        ));
    }
    // Before the first share leaves: the escrow of the twelve words is
    // looked at and names the numbers, and the key is marked as one whose
    // shares are out — or nothing is sent. The wraps are asked first
    // (cloud-recovery.md 8.7), and on an account with the protection
    // someone without a key record refuses the set here, before the
    // escrow is looked at (`trustee_needs_update`, variant A): every share
    // of such a set leaves hybrid, and a key whose escrow carried the
    // secret keeps it. A share that would still leave classically under
    // such a key gets none (`recovery_reissue_first`, decision D25).
    let forms = match social.set_form(&people).await {
        Ok(forms) => Some(forms),
        // No words yet: the setup says so.
        Err(e) if e.is(words::RK_NOT_ISSUED) => None,
        Err(e) => return Err(e),
    };
    let hybrid = forms.as_ref().is_some_and(|f| f.iter().all(|h| *h));
    crate::recovery::announce_shares(&app, k, people.len() as u8, hybrid).await?;
    let status = social.setup_formed(k, people, &approved, forms).await?;
    refresh_escrow_later(&app);
    Ok(status)
}

/// Of the keys `people` (64 hex), those the picker of the trusted people
/// names as not to be added yet: the account has the protection and the
/// relays answered that they have no key record ([`Social::need_update`],
/// `trustee_needs_update`). Asked when a person is chosen, before the
/// setup; nothing is sent or written.
#[tauri::command]
pub async fn cloud_trustees_need_update<R: Runtime>(
    people: Vec<String>,
    app: AppHandle<R>,
) -> Result<Vec<String>, CloudError> {
    social_of(&app).await?.need_update(&people).await
}

/// «Выключить» the trusted people: revokes, the config deleted, the set
/// forgotten; how many revokes went.
#[tauri::command]
pub async fn cloud_trustees_disable<R: Runtime>(app: AppHandle<R>) -> Result<u32, CloudError> {
    let revoked = social_of(&app).await?.disable().await?;
    refresh_escrow_later(&app);
    carry_on_later(&app);
    Ok(revoked)
}

/// The trusted people were turned off while new words the person
/// confirmed are being put in force — they may have waited for the acks
/// of those very people: the pass of the hour is made now, in the
/// background ([`crate::recovery::settle`]), so the words are in force,
/// or the row says what is left for the person, when the screen looks
/// next and not an hour later. Nothing without such words.
fn carry_on_later<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let confirmed = crate::reissue::load_pending(box_of(&app).as_ref()).await;
        if !matches!(confirmed, Ok(Some(pending)) if pending.confirmed()) {
            return;
        }
        if let Err(e) = crate::recovery::settle(&app).await {
            if !e.is(code::LOCKED) && !e.is(code::NO_HOST) {
                eprintln!("cloud: the confirmed words after the trusted people were turned off: {e}");
            }
        }
    });
}

/// «Проверить»: a ping to everyone now; the status as it stands.
#[tauri::command]
pub async fn cloud_trustees_check<R: Runtime>(
    app: AppHandle<R>,
) -> Result<TrusteesStatus, CloudError> {
    social_of(&app).await?.check(true).await
}

/// The escrow written again in the background: its `recovery` numbers
/// changed (§4).
pub(crate) fn refresh_escrow_later<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = crate::recovery::refresh_escrow(&app).await {
            if !e.is(code::LOCKED) && !e.is(code::NO_HOST) {
                eprintln!("cloud: the escrow was not written after the trusted people changed: {e}");
            }
        }
    });
}

/// Hears the service notes of the module for the whole run of the app:
/// acks and pongs to this side, shares, pings and revokes to the trustee's
/// side, `recovery.cancel` to the cards. Nothing without the seam.
pub fn listen<R: Runtime>(app: AppHandle<R>) {
    let Some(notes) = veydan_shell::seam::<dyn PeerNotes, _, _>(&app) else {
        return;
    };
    tauri::async_runtime::spawn(async move {
        let Ok(mut rx) = notes.incoming().await else {
            return;
        };
        while let Some(note) = rx.recv().await {
            if let Err(e) = dispatch(&app, &note).await {
                if !e.is(code::LOCKED) {
                    eprintln!("cloud: a note {} was not applied: {e}", note.t);
                }
            }
        }
    });
}

/// One note to the side it belongs to.
pub async fn dispatch<R: Runtime>(app: &AppHandle<R>, note: &Note) -> Result<bool, CloudError> {
    let Some(from) = note.from.as_deref() else {
        return Ok(false);
    };
    match note.t.as_str() {
        T_ACK => social_of(app).await?.on_ack(from, &note.fields).await,
        T_PONG => social_of(app).await?.on_pong(from, &note.fields).await,
        T_SHARE | T_PING | T_REVOKE => crate::trustee::side_of(app).await?.on_note(note).await,
        crate::cancel::T_CANCEL => crate::cancel::on_cancel_note(app, &note.fields).await,
        _ => Ok(false),
    }
}

/// The daily round of the health (§8.3), an hour after the start and then
/// once a day.
pub fn start_daily<R: Runtime>(app: AppHandle<R>) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            match social_of(&app).await {
                Ok(social) => {
                    if let Err(e) = social.check(false).await {
                        if !e.is(code::LOCKED) {
                            eprintln!("cloud: the check of the trusted people: {e}");
                        }
                    }
                }
                Err(_) => continue,
            }
            tokio::time::sleep(Duration::from_secs(23 * 3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(acked: Option<u64>, pinged: Option<u64>, ponged: Option<u64>) -> Trustee {
        Trustee {
            pubkey: "ab".repeat(32),
            name: "Ann".into(),
            index: 1,
            sent_at: 1_000,
            acked_at: acked,
            pinged_at: pinged,
            ponged_at: ponged,
            resent_at: None,
            hybrid: None,
            chased: false,
            share: None,
            owed: false,
        }
    }

    #[test]
    fn the_health_follows_the_acks_and_the_pongs() {
        let soon = 1_000 + 60;
        let later = 1_000 + ACK_WAIT_SECS;
        assert_eq!(health_of(&person(None, None, None), soon), Health::Waiting);
        assert_eq!(health_of(&person(None, None, None), later), Health::NotDelivered);
        assert_eq!(health_of(&person(Some(1_100), None, None), later), Health::Delivered);
        assert_eq!(health_of(&person(Some(1_100), Some(2_000), Some(2_500)), later), Health::Alive);
        assert_eq!(health_of(&person(Some(1_100), Some(2_000), Some(1_900)), 2_100), Health::Delivered);
        assert_eq!(
            health_of(&person(Some(1_100), Some(2_000), None), 2_000 + PONG_WAIT_SECS),
            Health::Unconfirmed
        );
        let status = status_of(None, 5);
        assert!(!status.configured && status.k == 3 && status.n == 5);
        let json = serde_json::to_value(Health::NotDelivered).expect("json");
        assert_eq!(json, "not_delivered");
    }

    #[test]
    fn the_status_counts_by_person() {
        let t = Trustees {
            k: 2,
            n: 3,
            generation: 1,
            people: vec![
                person(Some(1_100), Some(2_000), Some(2_500)),
                person(Some(1_100), Some(2_000), Some(2_600)),
                person(None, None, None),
            ],
            updated_at: 1_000,
            hashed: true,
            stated: true,
            resend_owed: false,
            set_hybrid: false,
            redealt_at: None,
            stale: false,
            stale_reason: None,
            unanswered_writes: Vec::new(),
            delete_sent: None,
        };
        let s = status_of(Some(&t), 3_000);
        assert_eq!((s.acked, s.alive, s.checked_at), (2, 2, Some(2_500)));
        assert_eq!(s.people[2].health, Health::Waiting);
        assert_eq!(unhex32(&"ab".repeat(32)), Some([0xab; 32]));
        assert_eq!(unhex32("AB"), None);
    }

    #[tokio::test]
    async fn without_the_seams_the_commands_say_the_messenger_is_stopped() {
        let app = tauri::test::mock_app();
        let e = cloud_trustees_status(app.handle().clone()).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::MESSENGER_STOPPED));
        let e = cloud_contacts_approved(app.handle().clone()).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::MESSENGER_STOPPED));
        let e = cloud_trustees_setup(2, Vec::new(), app.handle().clone()).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::MESSENGER_STOPPED));
        let e = cloud_trustees_disable(app.handle().clone()).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::MESSENGER_STOPPED));
        let e = cloud_trustees_check(app.handle().clone()).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::MESSENGER_STOPPED));
    }
}
