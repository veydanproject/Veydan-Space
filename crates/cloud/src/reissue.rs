// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The Recovery Key of the account on this device: its first issue when
//! the recovery of the cloud is set up, and its reissue — all or nothing,
//! in the order of internal/cloud-recovery.md §3 (platform-spec 8.1):
//!
//! 1. the secret of the lock, the confirmation of the owner;
//! 2. a new key RK′ in memory, `generation′` above every one used (never twice);
//! 3. the wrap of version 2 of the key of the lock under RK′, kept
//!    without the words until step 6;
//! 4. the new escrow under RK′ at its new address; the old one stays;
//! 5. the shares of `generation′` to the trusted people, their acks;
//! 6. only now the wrap goes into the key row, and the row to sync;
//! 7. the words, once; the old escrow deleted, the old shares revoked.
//!
//! The steps are made in two calls (row 134 of the plan).
//! [`prepare`] makes steps 1 to 4 and hands the words out: the escrow
//! under the new words is written, so they open it, while the old words,
//! the old escrow, the row of the lock and the shares out there are as
//! they were. Only the person's word that the new ones are written down
//! ([`confirm`], naming them by their token) makes steps 5 to 7. An
//! answer of [`prepare`] that is lost therefore loses nothing: the old
//! words are in force, and the words prepared are shown again
//! ([`prepare`] once more) or given up ([`cancel`]). Between the calls
//! the reissue waits in the box as [`Stage::Prepared`], through any
//! restart of the app.
//!
//! The person's word is [`Stage::Confirming`], written before anything is
//! made of it, and from it the way is forward only: a confirmation that
//! cannot end at once (acks that did not come, the network, a process
//! that died) is carried on by the next start, the hourly pass and the
//! call made again ([`resume`], [`confirm`]) until step 6 is made. Only
//! the person takes it back ([`cancel`]). Step 6 is the point of no
//! return: after it the new key is in force, and the rest of step 7 — the
//! key into the box, the old escrow and shares gone — is finished by
//! [`resume`] at the next start. A reissue the box still calls «being
//! made» (its words were never handed out) is undone at the next start.
//!
//! One set of words per account, the last one confirmed. Words issued
//! anew on the person's word ([`prepare_anyway`]) take the place of every
//! other set by one write of their confirmation ([`replace`]), made after
//! step 5 and before step 6: until the shares are with the people nothing
//! of another set is touched and a cancel leaves the account as it was;
//! from that write on the words are never given up ([`cancel`] is
//! refused), for the account would be left without words that open it,
//! and only the lock is left to follow. A confirmation that waited — for
//! the people, for the network, for the secret of the lock — never
//! removes words confirmed after it on another device: it finds its own
//! escrow gone beside theirs and ends ([`ended_elsewhere`]).
//!
//! The state lives in the box `cloud` of the lock ([`Pending`], with the
//! mark of the point of no return and the wrap of step 3), so a start
//! after a crash can tell what to do. An escrow that leaves — the old one
//! of a reissue that ended, the new one of words given up — is written
//! down as [`Retired`] before the state forgets it and stays so until its
//! delete and revoke went ([`retire`], at every start and hourly): its
//! words open nothing once that is done, however the first try ended.
//! vstore keeps two escrows of an account, so none is prepared while a
//! retired one is not deleted, and every write beside the escrow in force
//! names it as the one to keep. Step 5 goes through [`ShareDelivery`];
//! without trusted people ([`NoShares`]) nothing is delivered.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use veydan_lock::RecoveryWrapV2;
use veydan_recovery::RecoveryKey;
use veydan_shell::seams::{code, CloudError, LockBox, SeamFuture};
use zeroize::Zeroizing;

use crate::api::now;
use crate::escrow::{self, words, EscrowState, EscrowStore, PutWords, Sources, Was};
use crate::restore::lock_error;

/// The key of the box: a reissue under way, JSON of [`Pending`].
pub const KEY_PENDING: &str = "reissue.pending";
/// The key of the box: the escrows a reissue retired that are not gone
/// yet, JSON of a list of [`Retired`].
pub const KEY_RETIRED: &str = "escrow.retired";

/// An escrow of an older key, retired by a reissue: it is deleted and its
/// shares revoked until both are done ([`retire`]), so that the old words
/// stop opening anything even when the first try at step 7 failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retired {
    pub address: String,
    pub generation: u32,
    /// The shares of `generation` are revoked already: the trusted people
    /// are told once, however many times the delete is tried.
    #[serde(default)]
    pub revoked: bool,
    /// Its `DELETE` was answered: nothing of it stands in vstore, and the
    /// entry waits for its revoke alone. While one is not deleted no new
    /// words are prepared ([`prepare`]): vstore keeps two escrows of an
    /// account, and a third would push one out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
    /// The escrow of words given up before they were in force ([`cancel`],
    /// a setup of the trusted people), not of older words: it is deleted
    /// only once its revoke went. Until then the trusted people may hold
    /// shares of those words alone, and what they rebuild must still open
    /// the account.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub given_up: bool,
}

fn ser_secret<S: Serializer>(value: &Zeroizing<String>, s: S) -> Result<S::Ok, S::Error> {
    value.as_str().serialize(s)
}

fn de_secret<'de, D: Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(d).map(Zeroizing::new)
}

/// Where a reissue under way stands between its two calls (row 134 of the
/// plan).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Being made: the escrow of the new words is not known written yet.
    /// A start that finds it rolls it back. Also every reissue a build
    /// before the two steps left under way.
    #[default]
    UnderWay,
    /// Steps 1 to 4 are done and the words were handed out: the escrow
    /// under them is written (or, for words issued anew where vstore
    /// had no room, left to the confirmation: [`Pending::no_room`]);
    /// the old words, the old escrow, every escrow of another device,
    /// the row of the lock and the shares are untouched. It waits for
    /// the person's word ([`confirm`]) or for [`cancel`]; a start
    /// leaves it as it is.
    Prepared,
    /// The person confirmed: steps 5 and 6 are under way and are carried
    /// on until they are done — by the call itself, by the same call said
    /// again, by every start and every hourly pass ([`resume`]). Only
    /// [`cancel`] takes it back, and not once the words took the place
    /// of every other set ([`Pending::replaces`]); words confirmed since
    /// on another device end it ([`ended_elsewhere`]).
    Confirming,
}

impl Stage {
    fn is_under_way(&self) -> bool {
        *self == Stage::UnderWay
    }
}

/// A reissue under way, as the box keeps it: from step 4 on, and with
/// `committed` from step 6 on.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// The 16 bytes of RK′, hex; wiped when dropped.
    #[serde(serialize_with = "ser_secret", deserialize_with = "de_secret")]
    pub rk_hex: Zeroizing<String>,
    pub generation: u32,
    /// The address of the new escrow.
    pub address: String,
    /// [`escrow::fingerprint`] of what was sealed into it.
    pub fingerprint: String,
    /// [`EscrowState::base_fingerprint`] of it. None from an older build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_fingerprint: Option<String>,
    /// `hex sha256` of the sealed object.
    pub sealed_sha256: String,
    /// `created_at` of what was sealed, unix seconds.
    pub written_at: u64,
    /// Unix seconds.
    pub started_at: u64,
    /// Step 6 is done: the new key is in force, the rest is finished, never
    /// undone.
    #[serde(default)]
    pub committed: bool,
    /// The generation of the post-quantum secret sealed into it, 0 for none
    /// ([`EscrowState::pq_generation`]).
    #[serde(default)]
    pub pq_generation: u32,
    /// Why the secret this device holds was left out
    /// ([`EscrowState::pq_withheld`]).
    #[serde(default)]
    pub pq_withheld: Option<String>,
    /// Where it stands between [`prepare`] and [`confirm`]; absent from a
    /// build before the two steps, whose reissue was one call.
    #[serde(default, skip_serializing_if = "Stage::is_under_way")]
    pub stage: Stage,
    /// The words were prepared «for the trusted people» ([`reissue`]):
    /// asked again so, the same words are shown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub for_shares: bool,
    /// The wrap of step 3 as the key row will store it, without the words
    /// (the lock's [`RecoveryWrapV2`]): made with the secret of the lock
    /// when the words are prepared or shown again, written at step 6. Kept
    /// here so that a confirmation is finished after a restart without
    /// the secret. `None` on a device without a lock, and once the key
    /// row changed under it (the secret is asked again).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap: Option<RecoveryWrapV2>,
    /// The code the last try to put confirmed words in force ended with
    /// ([`carry_on`]): what the screen tells apart from «it finishes by
    /// itself» — a secret to ask again, a refusal that needs the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stuck: Option<String>,
    /// The escrow of words that wait is not in vstore, and no pass
    /// writes it ([`tend`]): there was no room for it when the words
    /// were issued anew ([`prepare_anyway`] — nothing of another set is
    /// replaced before the person confirms), or the pass could not keep
    /// it beside the one in force. It is left to the confirmation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_room: bool,
    /// Issued anew on the person's word ([`prepare_anyway`]): one set of
    /// words per account, the last one confirmed. Once confirmed, and
    /// once their shares are with the trusted people (step 5), their
    /// escrow is written as the account's — every escrow of another
    /// device goes with that write, and none before it ([`replace`]).
    /// They are not given up for the escrow in force of this device
    /// being gone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub anyway: bool,
    /// The escrow in force of this device when the person confirmed
    /// ([`confirm`]), unless its words were replaced on another device
    /// by then: every write of the confirmed words names it as the one
    /// to keep — it goes only once the lock is under the new words
    /// ([`finish`]) —, and a later try that finds it replaced knows that
    /// other words were confirmed since ([`taken_over`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
    /// The escrow of the confirmed words was seen to stand after the
    /// person's word: while it stands no other set was confirmed since
    /// (a confirmation elsewhere removes it), and gone beside another
    /// escrow it says that one was ([`taken_over`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub anchored: bool,
    /// `hex sha256` of the body of the replacing write whose answer is
    /// not known ([`replace`]): written down before the request leaves.
    /// A later try asks vstore what stands at the address
    /// ([`settle_replacing`]) before anything else is made of the words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacing: Option<String>,
    /// The replacing write is known stored: these words are the
    /// account's, the escrows of the other sets went or are going. From
    /// here the words are never given up ([`cancel`]) and their escrow
    /// is written only with the word that replaces nothing
    /// ([`hold_replaced`]); what is left is the lock (step 6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replaced: bool,
    /// The storage answered the replacing write: every other escrow
    /// went. `false` beside `replaced` when the write was only seen
    /// stored (its answer was an error or was lost): it is made again
    /// while the escrow stands.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub swept: bool,
    /// Since when the tries of this confirmation end with the code in
    /// [`Pending::stuck`], unix seconds: what «finishes by itself» for
    /// longer than a day is shown as a thing for the person to look at.
    /// The wait for the trusted people has a count of its own
    /// ([`Pending::people_since`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stuck_since: Option<u64>,
    /// Since when the trusted people do not answer, unix seconds: the
    /// first try of this confirmation that ended at step 5 for want of
    /// their acks (`shares_not_acked`). Kept whatever the tries between
    /// end with — a start without the network says nothing of the
    /// people — and forgotten only when step 5 passes: the acks came,
    /// or there is no set any more ([`note_people`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub people_since: Option<u64>,
    /// The latest try that ended so: the people are known not to have
    /// answered from [`Pending::people_since`] to here. A day between
    /// the two, and the screen names what helps without them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub people_last: Option<u64>,
    /// The other escrows of the account as this device saw them at its
    /// look before the replacing write ([`replace`]), the one to keep
    /// left out: what that write is sent to remove — and all that its
    /// repeat removes. A record that came since is not removed unseen
    /// ([`words::ESCROW_UNSEEN`]). `None`: the host did not tell what the
    /// account holds (vstore before 0.4.2), or the replace was sent by a
    /// build before this field — every other escrow goes, as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over: Option<Vec<String>>,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pending")
            .field("generation", &self.generation)
            .field("address", &self.address)
            .field("committed", &self.committed)
            .field("stage", &self.stage)
            .finish_non_exhaustive()
    }
}

impl Pending {
    /// The words are handed out and wait for the person's word: nothing
    /// of the key in force is touched, and its trusted people are kept as
    /// if no reissue were under way.
    pub fn waits(&self) -> bool {
        self.stage == Stage::Prepared && !self.committed
    }

    /// The person confirmed the words and they are not in force yet:
    /// steps 5 and 6 are carried on until they are done ([`resume`]).
    pub fn confirmed(&self) -> bool {
        self.stage == Stage::Confirming && !self.committed
    }

    /// The confirmed words took the place of every other set, or the
    /// write that does so left and its answer is not known: they are
    /// not given up any more ([`cancel`]) — after it the account would
    /// be left without words that open it.
    pub fn replaces(&self) -> bool {
        self.replaced || self.replacing.is_some()
    }

    /// The words shown for this reissue are named by it ([`Issued::token`]).
    pub fn token(&self) -> &str {
        &self.address
    }

    /// RK′ itself.
    fn rk(&self) -> Result<RecoveryKey, CloudError> {
        let text = self.rk_hex.as_str();
        let mut bytes = Zeroizing::new([0u8; 16]);
        if text.len() != 32 {
            return Err(crypto("the reissue under way holds no key of 16 bytes"));
        }
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = text
                .get(2 * i..2 * i + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| crypto("the reissue under way holds a key that is not hex"))?;
        }
        RecoveryKey::from_bytes(*bytes).map_err(crypto)
    }
}

/// Step 5 and the revoke of step 7: the shares of the trusted people
/// (cloud-recovery.md §8.3). Stage C5 fills it; [`NoShares`] until then.
pub trait ShareDelivery: Send + Sync {
    /// The shares of `generation` under `rk` to every trusted person, and
    /// the wait for k acks; an error undoes the reissue. `floor`: vcloud's
    /// record read before `generation` was taken ([`Self::floor`]), the
    /// one the config of the new set is written over (round 9 of the
    /// review, 3).
    fn deliver<'a>(&'a self, rk: &'a RecoveryKey, generation: u32, floor: u32) -> SeamFuture<'a, ()>;
    /// Step 5 once more, for a confirmation carried on: the set in place
    /// is the one [`Self::deliver`] dealt of `generation` at an earlier
    /// try. Nothing is dealt anew: the shares that did not leave are sent,
    /// and the k acks are waited for.
    fn again<'a>(&'a self, rk: &'a RecoveryKey, generation: u32) -> SeamFuture<'a, ()> {
        let _ = (rk, generation);
        Box::pin(async { Ok(()) })
    }
    /// `recovery.share.revoke` for `generation`.
    fn revoke(&self, generation: u32) -> SeamFuture<'_, ()>;
    /// How the shares of a new key would leave for the trusted people in
    /// place, asked before its escrow is sealed: `Some(true)` every one in
    /// a hybrid wrap, `Some(false)` not every one, `None` no trusted
    /// people (cloud-recovery.md 8.7). An error refuses the reissue before
    /// anything is made.
    fn form(&self) -> SeamFuture<'_, Option<bool>> {
        Box::pin(async { Ok(None) })
    }
    /// The generation vcloud records for the owner: the floor of the next
    /// deal on every device (round 8 of the review, 1), and whether the
    /// config of the trusted people is gone there (round 10, 6). An error
    /// refuses the reissue before anything is made; 0 without trusted
    /// people.
    fn floor(&self) -> SeamFuture<'_, Floor> {
        Box::pin(async { Ok(Floor::default()) })
    }
    /// The lane of the trusted people, held by a reissue from the read of
    /// the floor to the write of `reissue.pending`: no deal of the hourly
    /// pass slips between them (round 10 of the review, 2). `None`: no
    /// lane to hold.
    fn hold(&self) -> SeamFuture<'_, Option<Held>> {
        Box::pin(async { Ok(None) })
    }
    /// The set of the trusted people changed here (a reissue marked it
    /// stale): the screen is told (round 12 of the review, 5). Nothing
    /// without a screen.
    fn changed(&self) -> SeamFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// vcloud's record as a reissue reads it ([`ShareDelivery::floor`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Floor {
    /// The generation recorded; 0 without a record.
    pub generation: u32,
    /// No config of the trusted people there: another device turned the
    /// recovery off.
    pub gone: bool,
}

/// A lane held ([`ShareDelivery::hold`]), released when dropped.
pub type Held = Box<dyn Send>;

/// No trusted people yet: nothing to deliver, nothing to revoke.
pub struct NoShares;

impl ShareDelivery for NoShares {
    fn deliver<'a>(&'a self, _rk: &'a RecoveryKey, _generation: u32, _floor: u32) -> SeamFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn revoke(&self, _generation: u32) -> SeamFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// What an issue works with on this device.
pub struct Env<'a> {
    pub sources: Sources<'a>,
    pub store: &'a dyn EscrowStore,
    /// The box `cloud` of the lock.
    pub boxed: &'a dyn LockBox,
    pub shares: &'a dyn ShareDelivery,
}

/// What an issue hands out, once.
pub struct Issued {
    /// The 12 words, one space between; wiped when dropped.
    pub words: Zeroizing<String>,
    pub generation: u32,
    /// The set of trusted people of this device went stale in this issue,
    /// and why: its config is gone on vcloud, so the new words leave
    /// without shares (round 11 of the review, 2). The screen says so now.
    pub trustees_stale: Option<crate::social::StaleReason>,
    /// Names these words to [`confirm`] and [`cancel`]: the address of
    /// their escrow. The screen gives back the token of the words it
    /// showed, so that a confirmation never puts other words in force
    /// than the ones the person wrote down.
    pub token: String,
}

impl std::fmt::Debug for Issued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// What [`confirm`] leaves: the new words are in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Confirmed {
    /// The generation the key is in force under.
    pub generation: u32,
    /// As [`Issued::trustees_stale`], found at the confirmation.
    pub trustees_stale: Option<crate::social::StaleReason>,
}

fn crypto(e: impl std::fmt::Display) -> CloudError {
    CloudError::new(code::CRYPTO, e.to_string())
}

/// The reissue under way, from the box.
pub async fn load_pending(boxed: &dyn LockBox) -> Result<Option<Pending>, CloudError> {
    let Some(bytes) = boxed.get(KEY_PENDING).await? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| crypto(format!("the reissue under way in the box: {e}")))
}

async fn save_pending(boxed: &dyn LockBox, pending: &Pending) -> Result<(), CloudError> {
    let json = Zeroizing::new(serde_json::to_vec(pending).map_err(crypto)?);
    boxed.put(KEY_PENDING, &json).await
}

/// A reissue that did not reach step 6 is given up — one that failed
/// while it was made, words the person gave up, a confirmation taken
/// back: its escrow is written down as retired before the box forgets
/// the reissue, so that its `DELETE` and the revoke of whatever share of
/// it left are tried until they are answered ([`retire`]) and the words
/// open nothing in the end. The mark of its key goes with it (finding 9
/// of the re-review). The key in force is untouched; when shares of the
/// reissue left, their revoke deals the key in force anew above them
/// ([`ShareDelivery::revoke`]).
async fn give_up(env: &Env<'_>, pending: &Pending) -> Result<(), CloudError> {
    // No share of words that only waited ever left (step 5 is made after
    // the person's word): nothing to revoke, and their escrow goes at once.
    give_up_as(env, pending, pending.waits()).await
}

/// [`give_up`]; `unsent`: no share of the words ever left this device.
async fn give_up_as(env: &Env<'_>, pending: &Pending, unsent: bool) -> Result<(), CloudError> {
    forget(env.boxed, pending, unsent).await?;
    if let Err(e) = retire(env).await {
        eprintln!("cloud: the escrow of the words given up is deleted at the next pass: {e}");
    }
    Ok(())
}

/// The box forgets a reissue and keeps its escrow as retired; nothing is
/// asked of the network. `revoked`: no share of it ever left.
async fn forget(boxed: &dyn LockBox, pending: &Pending, revoked: bool) -> Result<(), CloudError> {
    let mut retired = load_retired(boxed).await?;
    if !retired.iter().any(|r| r.address == pending.address) {
        retired.push(Retired {
            address: pending.address.clone(),
            generation: pending.generation,
            revoked,
            deleted: false,
            given_up: true,
        });
        save_retired(boxed, &retired).await?;
    }
    escrow::forget_mark(boxed, &pending.address).await?;
    boxed.delete(KEY_PENDING).await
}

/// Words that only wait for the person's word are given up by a setup of
/// the trusted people (`Social::set_up`, under its lane): the set is made
/// of the key in force, and the words prepared before it knew nothing of
/// these people — their key was marked, and its escrow sealed, for the
/// set that was or was not there then (decision D25), so they cannot
/// follow. The old words stay in force as they were; the escrow of the
/// words given up is deleted by the next pass. `false`: nothing waited.
/// A reissue the person confirmed is not given up here.
pub async fn drop_waiting(boxed: &dyn LockBox) -> Result<bool, CloudError> {
    match load_pending(boxed).await? {
        Some(pending) if pending.waits() => {
            forget(boxed, &pending, true).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// The escrows retired and not gone yet, from the box.
pub async fn load_retired(boxed: &dyn LockBox) -> Result<Vec<Retired>, CloudError> {
    let Some(bytes) = boxed.get(KEY_RETIRED).await? else {
        return Ok(Vec::new());
    };
    serde_json::from_slice(&bytes)
        .map_err(|e| crypto(format!("the retired escrows in the box: {e}")))
}

async fn save_retired(boxed: &dyn LockBox, retired: &[Retired]) -> Result<(), CloudError> {
    if retired.is_empty() {
        return boxed.delete(KEY_RETIRED).await;
    }
    let json = serde_json::to_vec(retired).map_err(crypto)?;
    boxed.put(KEY_RETIRED, &json).await
}

/// The escrows retired by a reissue deleted and their shares revoked: an
/// entry leaves the box only when its `DELETE` was answered — `204`, or
/// `404` when nothing of this npub is at the address (vstore knows the
/// owner on every host, spec/vstore.md §8) — and its revoke went. How
/// many are left for the next try (the daily pass of the app, `recovery`).
pub async fn retire(env: &Env<'_>) -> Result<usize, CloudError> {
    let retired = load_retired(env.boxed).await?;
    if retired.is_empty() {
        return Ok(0);
    }
    // Never the escrow in force, whatever the list says, nor the one of
    // a reissue under way.
    let state = escrow::load_state(env.boxed).await?;
    let current = state.as_ref().map(|s| s.address.clone());
    let under_way = load_pending(env.boxed).await?.map(|p| p.address);
    let waiting = retired.iter().filter(|old| !old.deleted).count();
    // Asked once, and only when an older escrow is to be deleted.
    let mut in_force_stands: Option<bool> = None;
    let mut left = Vec::new();
    for mut old in retired {
        if current.as_deref() == Some(old.address.as_str()) || under_way.as_deref() == Some(old.address.as_str()) {
            continue;
        }
        if !old.revoked {
            old.revoked = env.shares.revoke(old.generation).await.is_ok();
        }
        if !old.deleted {
            let may = if old.given_up {
                // Words given up: their shares may be all the trusted
                // people hold until the revoke went.
                old.revoked
            } else {
                // Older words: their escrow goes only once the one in
                // force is seen stored — the last thing they open.
                match in_force_stands {
                    Some(stands) => stands,
                    None => {
                        let stands = waiting > 1 || seen_in_force(env, state.as_ref()).await;
                        in_force_stands = Some(stands);
                        stands
                    }
                }
            };
            if may {
                old.deleted = env.store.delete(&old.address).await.is_ok();
            }
        }
        if !(old.deleted && old.revoked) {
            left.push(old);
        }
    }
    save_retired(env.boxed, &left).await?;
    Ok(left.len())
}

/// Whether the escrow in force is in vstore, before an older one is
/// deleted ([`retire`]): seen by a `HEAD`, or written again now. A
/// device without one, or one whose words were replaced on another
/// device, has nothing to wait for. What cannot be asked is a no: the
/// older escrow stays for the next pass.
async fn seen_in_force(env: &Env<'_>, state: Option<&EscrowState>) -> bool {
    let Some(state) = state else {
        return true;
    };
    if state.replaced_at.is_some() {
        return true;
    }
    match env.store.head(&state.address).await {
        Ok(Some(_)) => true,
        Ok(None) => {
            let written = match escrow::write_once_more(env.boxed, &state.address).await {
                Ok(()) => crate::overwritten::refresh(&env.sources, env.store, env.boxed, true).await,
                Err(e) => Err(e),
            };
            match written {
                Ok(true) => true,
                Ok(false) => escrow::replaced_elsewhere(env.boxed).await.unwrap_or(false),
                Err(e) => {
                    eprintln!("cloud: the escrow in force is gone and was not written again; the older one stays: {e}");
                    false
                }
            }
        }
        Err(e) => {
            eprintln!("cloud: the escrow in force was not seen; the older one stays: {e}");
            false
        }
    }
}

/// Step 7 after the point of no return: the old escrow written down as
/// retired, the new key and the state of its escrow into the box, the box
/// forgets the reissue, then the retired escrows deleted and their shares
/// revoked ([`retire`]; what fails there stays retired for the next try).
/// Made again from the start by [`resume`] when a step failed: every step
/// stands being made twice.
async fn finish(env: &Env<'_>, pending: &Pending) -> Result<(), CloudError> {
    let rk = pending.rk()?;
    let previous = escrow::load_state(env.boxed).await?;
    // The generation the old key is in force under: a rollback dealt it
    // anew above the one its escrow was last written with (§3).
    let in_force = escrow::load_generation(env.boxed).await?;
    // Before the state forgets the old address: a finish made again after
    // a failure finds only the new escrow in the state.
    if let Some(old) = previous.filter(|old| old.address != pending.address) {
        // An escrow under the words before these that a device read as
        // written over by an older build: that build does not know the
        // new words, so the sign of the old address is lifted, by this
        // device, which issues them (`vault::words_issued_anew`).
        crate::vault::words_issued_anew(env.sources.db, &old.address).await;
        let mut retired = load_retired(env.boxed).await?;
        if !retired.iter().any(|r| r.address == old.address) {
            retired.push(Retired {
                address: old.address,
                generation: if in_force < pending.generation { in_force.max(old.generation) } else { old.generation },
                revoked: false,
                deleted: false,
                given_up: false,
            });
            save_retired(env.boxed, &retired).await?;
        }
    }
    escrow::save_rk(env.boxed, &rk, pending.generation).await?;
    // Whose the key in the box is: the identity that issued it.
    crate::second_wrap::own(env.boxed, &env.sources.signer.pubkey().await?, &pending.address).await?;
    // The words in force are the new ones, in the box now: whether their
    // shares are out is what the remedy of the vault status reads
    // (eleventh review, 2). Told only once the box holds them, so that the
    // look it wakes reads the new words (thirteenth review, C); a finish
    // made again at the next start tells it then. Shares that all went
    // hybrid hold nothing back (`escrow::shares_reach`, №12 of the review
    // of 2026-12-12).
    let out = escrow::shares_reach(env.boxed, &pending.address).await?;
    crate::vault::note_shares(env.sources.db, &pending.address, out).await;
    escrow::save_state(
        env.boxed,
        &EscrowState {
            address: pending.address.clone(),
            fingerprint: pending.fingerprint.clone(),
            generation: pending.generation,
            written_at: pending.written_at,
            sealed_sha256: Some(pending.sealed_sha256.clone()),
            pq_generation: pending.pq_generation,
            pq_withheld: pending.pq_withheld.clone(),
            // Step 4 seals 0 of 0; the numbers of the trusted people of
            // this device follow with the next write.
            recovery_k: 0,
            recovery_n: 0,
            numbers_off: false,
            pq_refused_at: None,
            pq_stale_at: None,
            pq_tried_at: None,
            pq_tried_record: None,
            pq_tried_times: 0,
            write_pending: false,
            unopened_sha256: None,
            replaced_at: None,
            base_fingerprint: pending.base_fingerprint.clone(),
            // The words were issued here, with the first write of their
            // escrow: what the screen calls «issued» from now on, whatever
            // writes follow at this address.
            issued_at: Some(pending.written_at),
            noted_in: None,
        },
    )
    .await?;
    env.boxed.delete(KEY_PENDING).await?;
    escrow::note(&env.sources, env.boxed).await;
    if let Err(e) = retire(env).await {
        eprintln!("cloud: the retired escrow is deleted at the next pass: {e}");
    }
    Ok(())
}

/// Whether a reissue found being made passed its point of no return: the
/// box says so, or — for a reissue of a build before the two steps, whose
/// mark may not have been written — the key row opens with RK′ already.
/// Words that wait, and words confirmed, are never tried on the lock (a
/// try that fails counts against its recovery words): the first never
/// reached step 6, and the steps of the second stand being made twice.
/// Only «the words do not open it» is a no: a lock that cannot tell is an
/// error, and nothing is undone on it.
async fn in_force(env: &Env<'_>, pending: &Pending) -> Result<bool, CloudError> {
    if pending.committed {
        return Ok(true);
    }
    if pending.stage != Stage::UnderWay {
        return Ok(false);
    }
    opens_the_row(env, pending).await
}

/// Whether the key row opens with RK′ (step 6 was made).
async fn opens_the_row(env: &Env<'_>, pending: &Pending) -> Result<bool, CloudError> {
    let lock = env.sources.lock;
    if !lock.enabled().await {
        return Ok(false);
    }
    let words = pending.rk()?.words();
    match lock.recovery_check(&words).await {
        Ok(()) => Ok(true),
        Err(veydan_lock::Error::RecoveryInvalid) => Ok(false),
        Err(e) => Err(lock_error(e)),
    }
}

/// Before a command of the app: a reissue past step 6 is finished, one
/// that was being made is given up. Words that wait and a confirmation
/// under way are left to the command. Whether anything was done.
pub async fn tidy(env: &Env<'_>) -> Result<bool, CloudError> {
    let Some(pending) = load_pending(env.boxed).await? else {
        return Ok(false);
    };
    if in_force(env, &pending).await? {
        finish(env, &pending).await?;
        return Ok(true);
    }
    if pending.stage == Stage::UnderWay {
        // The process may have died between the `PUT` of this escrow and
        // the look at the one in force, which a storage that does not
        // know the word «keep» may have dropped for it: its write is
        // owed, and the next look writes it again if it is gone. Owed
        // before the reissue is forgotten: a death between the two
        // leaves the reissue to be found again, never an escrow in
        // force that nothing looks at until the daily pass.
        if let Some(state) = escrow::load_state(env.boxed).await?.filter(|s| s.replaced_at.is_none()) {
            escrow::write_once_more(env.boxed, &state.address).await?;
        }
        give_up(env, &pending).await?;
        return Ok(true);
    }
    Ok(false)
}

/// At the start of the app and every hour: [`tidy`], and a confirmation
/// under way is carried on to its end — the person said the words are
/// written down, so they are put in force, never taken back, whatever
/// became of the process that heard it (see the module). Words prepared
/// wait for the person. Whether anything was done; the error of a
/// confirmation that still cannot end.
pub async fn resume(env: &Env<'_>) -> Result<bool, CloudError> {
    if tidy(env).await? {
        return Ok(true);
    }
    match load_pending(env.boxed).await? {
        Some(mut pending) if pending.confirmed() => {
            carry_on(env, &mut pending, Word::Pass).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// The hourly pass while words wait: their escrow is looked at, and
/// written again when it is not the one vstore holds (another device's
/// write pushed it out: vstore keeps two escrows of an account) or when
/// what it seals changed since (the vault of sync was made anew, the
/// post-quantum secret changed). The words the person wrote down open
/// the account as it is now, whenever they are confirmed. `true` when a
/// `PUT` was made.
///
/// Never beside an escrow in force that another one replaced (B2):
/// another device confirmed its words, and the words that wait here
/// were made to replace what is no longer in force. They are given up
/// ([`give_up`]) and nothing is written ([`in_force_gone`]). And never
/// twice into a storage with no room: a write that was refused, or that
/// cost the escrow in force, leaves the words to their confirmation.
/// Never with the word that replaces: only a confirmation says it.
pub async fn tend(env: &Env<'_>) -> Result<bool, CloudError> {
    let Some(mut pending) = load_pending(env.boxed).await? else {
        return Ok(false);
    };
    if !pending.waits() {
        return Ok(false);
    }
    if in_force_gone(env, &pending).await? {
        eprintln!("cloud: the escrow in force is gone while new words wait: they are given up");
        give_up(env, &pending).await?;
        return Ok(false);
    }
    if pending.no_room {
        return Ok(false);
    }
    let rk = pending.rk()?;
    let plaintext = plain_now(env, &pending).await?;
    let same = escrow::fingerprint_of(&plaintext) == pending.fingerprint;
    if same && escrow::stands(env.store, &pending.address, &pending.sealed_sha256).await? == Some(true) {
        return Ok(false);
    }
    if let Err(e) = write_prepared(env, &mut pending, &rk, &plaintext, Write::Beside).await {
        if e.is(words::ESCROW_FULL) || e.is(words::ESCROW_NOT_STORED) {
            pending.no_room = true;
            save_pending(env.boxed, &pending).await?;
        }
        return Err(e);
    }
    Ok(true)
}

/// The words in force of this device — the ones the words of `pending`
/// are to replace — were replaced on another device: the device learnt
/// so before, or its escrow is not in vstore and another one of the
/// account stands in its place. `false` on a device without an escrow
/// (a first issue), and for words issued anew ([`Pending::anyway`]).
///
/// An escrow that is merely not there says nothing of the kind (one
/// answer of a `HEAD`: a storage that lost it, a host that does not
/// see it): its write is owed first — so that whatever becomes of this
/// call the next look writes it — and the look is made now
/// ([`escrow::refresh`]): it writes the escrow again, or learns that
/// another one took its place. What cannot be asked is an error, and
/// nothing is given up for it.
async fn in_force_gone(env: &Env<'_>, pending: &Pending) -> Result<bool, CloudError> {
    if pending.anyway {
        return Ok(false);
    }
    let Some(state) = escrow::load_state(env.boxed).await?.filter(|s| s.address != pending.address) else {
        return Ok(false);
    };
    if state.replaced_at.is_some() {
        return Ok(true);
    }
    if env.store.head(&state.address).await?.is_some() {
        return Ok(false);
    }
    escrow::write_once_more(env.boxed, &state.address).await?;
    crate::overwritten::refresh(&env.sources, env.store, env.boxed, true).await?;
    escrow::replaced_elsewhere(env.boxed).await
}

/// What the escrow of the words of `pending` seals now, under its
/// generation.
async fn plain_now(env: &Env<'_>, pending: &Pending) -> Result<escrow::Plain, CloudError> {
    let recovery = veydan_recovery::RecoveryParams {
        k: 0,
        n: 0,
        generation: pending.generation,
    };
    let base = escrow::gather(&env.sources, pending.generation, recovery).await?;
    // Nothing of another device stands at the address of these words.
    match escrow::plain_of(&env.sources, env.boxed, &pending.address, base.clone(), false).await {
        // The account has not settled on the secret of this device.
        // Words whose escrow carries a secret — the one of this device
        // when it was settled, or the one of the escrow in force
        // ([`escrow::in_force_for_new_words`]) — are never written again
        // without it (round 4 of pq/enable, A): they stand as they are
        // until the account settled (`pq_unsettled`), and the escrow in
        // force, which a confirmation deletes, stands with them.
        Err(e) if e.is(veydan_shell::seams::pq_code::UNSETTLED) && pending.pq_generation > 0 => {
            Err(e)
        }
        // Words without a secret carry none until the account settled.
        Err(e) if e.is(veydan_shell::seams::pq_code::UNSETTLED) => escrow::plain_unsettled(env.boxed, &pending.address, base, None).await,
        plain => plain,
    }
}

/// How the escrow of the words of a reissue is written
/// ([`write_prepared`]). None of them replaces an escrow: only
/// [`replace`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Write {
    /// Beside the escrow in force, which must stand after the write
    /// (words that wait, [`tend`]).
    Beside,
    /// Naming the escrow to keep ([`EscrowStore::put_keeping`]): refused
    /// with [`words::ESCROW_FULL`] beside two that stand.
    Keeping,
    /// With the word `alone` ([`EscrowStore::put_alone_keeping`]): an
    /// escrow that is gone is not put back beside another one but the
    /// kept — [`words::ESCROW_EXISTS`] says that other words took its
    /// place. Every write of confirmed words once their escrow was seen
    /// to stand ([`Pending::anchored`]), and every one after the replace.
    Alone,
}

/// The escrow the writes of `pending` name as the one to keep: the one
/// in force of this device, unless its words were replaced on another
/// one — as the box says now for words that wait, as it said when the
/// person confirmed for words confirmed ([`Pending::kept`]).
async fn kept_of(env: &Env<'_>, pending: &Pending) -> Result<Option<String>, CloudError> {
    if pending.stage == Stage::Confirming {
        return Ok(pending.kept.clone());
    }
    in_force_of(env, pending).await
}

/// The address of the escrow in force of this device, unless its words
/// were replaced on another one.
async fn in_force_of(env: &Env<'_>, pending: &Pending) -> Result<Option<String>, CloudError> {
    Ok(escrow::load_state(env.boxed)
        .await?
        .filter(|s| s.replaced_at.is_none())
        .map(|s| s.address)
        .filter(|a| *a != pending.address))
}

/// The escrow of the words of `pending` sealed for a write, and its
/// sha256.
async fn seal_prepared(
    env: &Env<'_>,
    pending: &Pending,
    rk: &RecoveryKey,
    plaintext: &escrow::Plain,
) -> Result<(Vec<u8>, String), CloudError> {
    if plaintext.pq.is_some() {
        // Before the object leaves: no share of this key from here on.
        escrow::mark_carried(env.boxed, &pending.address).await?;
    }
    let sealed = escrow::seal_plain(rk, plaintext).await?;
    let sha = escrow::sha256_hex(&sealed);
    Ok((sealed, sha))
}

/// The reissue names the object vstore was seen to hold.
fn written(pending: &mut Pending, plaintext: &escrow::Plain, sha: String) {
    pending.no_room = false;
    pending.fingerprint = escrow::fingerprint_of(plaintext);
    pending.base_fingerprint = Some(escrow::fingerprint(&plaintext.base));
    pending.sealed_sha256 = sha;
    pending.written_at = plaintext.base.created_at;
    pending.pq_generation = plaintext.pq_generation();
    pending.pq_withheld = plaintext.withheld.map(str::to_string);
}

/// The escrow of the words of `pending` sealed and written, and seen to
/// stand: vstore holds the very bytes ([`escrow::stands`]) before the box
/// says so — the state of a reissue names only an object that is stored.
/// Beside the escrow to keep ([`kept_of`]), which is named to vstore:
/// such a write replaces nothing, and is refused when there is no room
/// for it ([`Write`]). A storage that does not know the words may have
/// dropped the escrow in force for this one: for words that wait
/// ([`Write::Beside`]) it is looked at after the write, written again
/// when it is gone, and the call fails — the words wait for the next
/// try. A confirmation asks no such thing: the person said the new words
/// are theirs, and the escrow in force is the one they replace.
async fn write_prepared(
    env: &Env<'_>,
    pending: &mut Pending,
    rk: &RecoveryKey,
    plaintext: &escrow::Plain,
    how: Write,
) -> Result<(), CloudError> {
    let (sealed, sha) = seal_prepared(env, pending, rk, plaintext).await?;
    let in_force = kept_of(env, pending).await?;
    // Without an escrow to keep the write names its own address.
    let keep = in_force.as_deref().unwrap_or(pending.address.as_str());
    match how {
        Write::Alone => env.store.put_alone_keeping(&pending.address, &sealed, keep).await?,
        Write::Beside | Write::Keeping => env.store.put_keeping(&pending.address, &sealed, keep).await?,
    }
    if escrow::stands(env.store, &pending.address, &sha).await? != Some(true) {
        return Err(not_stored());
    }
    written(pending, plaintext, sha);
    save_pending(env.boxed, pending).await?;
    if let Some(keep) = in_force.as_ref().filter(|_| how == Write::Beside) {
        if env.store.head(keep).await?.is_none() {
            return Err(restore_in_force(env, keep).await);
        }
    }
    Ok(())
}

fn not_stored() -> CloudError {
    CloudError::new(
        words::ESCROW_NOT_STORED,
        "the storage does not hold the escrow of the new words as it was written",
    )
}

/// Whether a refusal of a write says for certain that nothing was
/// written: the storage answered before it stored anything. A request
/// the network lost, and an error of the server itself or of its bucket,
/// say nothing either way — the object may be stored, or be on its way.
fn nothing_written(e: &CloudError) -> bool {
    !(e.is(code::TRANSPORT) || e.is(code::STORAGE) || e.is("internal") || e.is("busy"))
}

/// The replacing write of words the person confirmed after asking to
/// issue anew ([`Pending::anyway`]): their escrow is written as the
/// account's, and every escrow of another set goes with it but the one
/// in force of this device ([`Pending::kept`]), which stays until the
/// lock is under the new words ([`finish`]). One set of words per
/// account, the last one confirmed. Made after step 5 — until the shares
/// are with the people nothing of another set is touched, and the person
/// may still take the confirmation back — and never before the box says
/// that it is being made ([`Pending::replacing`]): from that write on
/// the words are not given up ([`cancel`]).
///
/// What a failure leaves: an escrow seen stored is the account's all the
/// same ([`Pending::replaced`] without [`Pending::swept`]: the write is
/// made again while the escrow stands, which removes what the first
/// could not); a refusal that says nothing was written takes the mark
/// back; anything else leaves the mark for the next try
/// ([`settle_replacing`]).
///
/// Made again for words that are the account's already (`replaced`):
/// only while their escrow stands — a set confirmed since would have
/// removed it —, so that the second request removes nothing the first
/// was not sent to remove.
///
/// What it is sent to remove is what the device sees at its look right
/// before it ([`EscrowStore::held`], [`Pending::over`]), and the storage
/// removes nothing else: a record that came between the look and the
/// write — other words confirmed, or waiting, on another device —
/// refuses the write, and nothing is written or removed
/// ([`words::ESCROW_UNSEEN`]). Words whose escrow stood are tried again
/// by the next pass, which looks anew ([`words::ESCROW_NOT_STORED`]);
/// words whose escrow never stood wait for the person's word once more
/// ([`words::REISSUE_CONFIRM_AGAIN`]). The repeat removes what the
/// first was sent to remove, one by one, and leaves what came since
/// ([`unseen`]). A storage that does not tell what the account holds
/// (vstore before 0.4.2) is written as before the look.
///
/// The write is made over what the same look saw at the address of the
/// words themselves ([`PutWords::was`], round 8, H): their escrow as it
/// stood, or none. Other words confirmed in between remove it, and may
/// be among what this write was sent to remove — it would put the escrow
/// back and remove theirs, the last write in place of the last word of
/// the person. The storage refuses it ([`words::ESCROW_CHANGED`],
/// nothing written), and the device looks again, [`LOOKS`] times before
/// the next pass does.
async fn replace(env: &Env<'_>, pending: &mut Pending, rk: &RecoveryKey) -> Result<(), CloudError> {
    let mut made = replace_seen(env, pending, rk).await;
    for _ in 1..LOOKS {
        match &made {
            Err(e) if e.is(words::ESCROW_CHANGED) => made = replace_seen(env, pending, rk).await,
            _ => break,
        }
    }
    made
}

/// How often a replacing write that found the escrow of its words
/// changed since its look ([`words::ESCROW_CHANGED`]) looks again.
const LOOKS: usize = 3;

/// One look and the replacing write over it ([`replace`]).
async fn replace_seen(env: &Env<'_>, pending: &mut Pending, rk: &RecoveryKey) -> Result<(), CloudError> {
    let keep = pending.kept.clone().unwrap_or_else(|| pending.address.clone());
    // An escrow that stood — since the person's word, or as the
    // account's already — and is gone: the next try asks why, and this
    // write does not put it back.
    let seen = env.store.head(&pending.address).await?;
    if seen.is_none() && (pending.anchored || pending.replaced) {
        return Err(not_stored());
    }
    let seen = seen.map(|etag| etag.trim_start_matches("W/").trim_matches('"').to_string());
    let was = match seen.as_deref() {
        None => Some(Was::Nothing),
        // A server that names no `ETag`: nothing to hold the write to.
        Some("") => None,
        Some(sha) => Some(Was::Record(sha)),
    };
    let held = match pending.replaced {
        true => None,
        false => {
            let held = env.store.held().await?;
            if held.as_ref().is_some_and(|held| pending.anchored && !held.ids.contains(&pending.address)) {
                return Err(not_stored());
            }
            Some(held)
        }
    };
    let plaintext = plain_now(env, pending).await?;
    let (sealed, sha) = seal_prepared(env, pending, rk, &plaintext).await?;
    if let Some(held) = held {
        pending.over =
            held.map(|held| held.ids.into_iter().filter(|id| *id != pending.address && *id != keep).collect());
        pending.replacing = Some(sha.clone());
        save_pending(env.boxed, pending).await?;
    }
    let said = PutWords { keep: Some(&keep), replace: true, over: pending.over.as_deref(), was, ..PutWords::default() };
    let put = env.store.put_with(&pending.address, &sealed, said).await;
    if let Err(e) = put {
        if e.is(words::ESCROW_UNSEEN) {
            return unseen(env, pending, &keep).await;
        }
        if !pending.replaced {
            match escrow::stands(env.store, &pending.address, &sha).await {
                Ok(Some(true)) => {
                    written(pending, &plaintext, sha);
                    pending.replacing = None;
                    pending.replaced = true;
                    pending.swept = false;
                    save_pending(env.boxed, pending).await?;
                }
                Ok(_) if nothing_written(&e) => {
                    pending.replacing = None;
                    save_pending(env.boxed, pending).await?;
                }
                _ => {}
            }
        }
        return Err(e);
    }
    if escrow::stands(env.store, &pending.address, &sha).await? != Some(true) {
        return Err(not_stored());
    }
    written(pending, &plaintext, sha);
    pending.replacing = None;
    pending.replaced = true;
    pending.swept = true;
    save_pending(env.boxed, pending).await
}

/// The storage refused a replacing write for a record this device did
/// not see ([`words::ESCROW_UNSEEN`]): nothing was written, nothing
/// removed.
///
/// - The first one: the mark of the write is taken back. Words whose
///   escrow stood go on at the next try — a pass, or the person —,
///   which looks anew: their escrow gone beside another one ends the
///   confirmation, and one that stands is the account's still. Words
///   whose escrow never stood prove nothing of what was confirmed
///   since: the person says the word once more.
/// - The repeat, for words that are the account's already: what the
///   first write was sent to remove and could not is removed one by one
///   ([`Pending::over`]), and the record that came since is left — it
///   was not there when the person confirmed.
async fn unseen(env: &Env<'_>, pending: &mut Pending, keep: &str) -> Result<(), CloudError> {
    if pending.replaced {
        for address in pending.over.clone().unwrap_or_default() {
            if address != pending.address && address != keep {
                env.store.delete(&address).await?;
            }
        }
        pending.swept = true;
        return save_pending(env.boxed, pending).await;
    }
    pending.replacing = None;
    pending.over = None;
    save_pending(env.boxed, pending).await?;
    if pending.anchored {
        return Err(not_stored());
    }
    Err(CloudError::new(
        words::REISSUE_CONFIRM_AGAIN,
        "another escrow of the account came since the words were confirmed: they are confirmed once more",
    ))
}

/// A replacing write left this device and its answer is not known (the
/// process died, the network lost it): what became of it is asked of
/// vstore before anything else is made of the words. `sha`: of the body
/// it carried ([`Pending::replacing`]).
///
/// - The escrow stands with that body: the write was stored, the words
///   are the account's ([`Pending::replaced`]). Whether every other
///   escrow went is not known: [`hold_replaced`] makes the write again.
/// - It stands with another body — the one written before the replace:
///   the request never arrived. Nothing was replaced; the mark is taken
///   back and the confirmation goes on as before its replace.
/// - Nothing stands there: it is written with the word `alone`. Written,
///   no other set stands: the words are the account's. Refused, another
///   escrow stands and this one does not: the replace is not in effect —
///   it never arrived, or words confirmed since on another device
///   removed what it wrote. The mark is taken back, and `true` is
///   answered: the caller ends the confirmation when the escrow had
///   stood ([`Pending::anchored`]); one that never did (there was no
///   room for it) is left to the person's own word, and no pass makes
///   the replace a second time for it.
async fn settle_replacing(
    env: &Env<'_>,
    pending: &mut Pending,
    rk: &RecoveryKey,
    sha: &str,
) -> Result<bool, CloudError> {
    match escrow::stands(env.store, &pending.address, sha).await? {
        Some(true) => {
            pending.sealed_sha256 = sha.to_string();
            pending.no_room = false;
            pending.replacing = None;
            pending.replaced = true;
            pending.swept = false;
            save_pending(env.boxed, pending).await?;
            Ok(false)
        }
        Some(false) => {
            pending.replacing = None;
            save_pending(env.boxed, pending).await?;
            Ok(false)
        }
        None => {
            let plaintext = plain_now(env, pending).await?;
            match write_prepared(env, pending, rk, &plaintext, Write::Alone).await {
                Ok(()) => {
                    pending.replacing = None;
                    pending.replaced = true;
                    pending.swept = true;
                    save_pending(env.boxed, pending).await?;
                    Ok(false)
                }
                Err(e) if e.is(words::ESCROW_EXISTS) => {
                    pending.replacing = None;
                    save_pending(env.boxed, pending).await?;
                    Ok(true)
                }
                Err(e) => Err(e),
            }
        }
    }
}

/// After the replace ([`Pending::replaced`]): the escrow of the words is
/// seen to stand before the lock changes. A replace whose answer was an
/// error is made again while the escrow stands ([`replace`]), and the
/// escrow looked at after it. An escrow
/// that is gone is written with the word `alone`, never with the one
/// that replaces: refused, words confirmed since on another device took
/// its place — `true`, and the confirmation ends ([`Before::Elsewhere`]).
async fn hold_replaced(env: &Env<'_>, pending: &mut Pending, rk: &RecoveryKey) -> Result<bool, CloudError> {
    let mut there = escrow::stands(env.store, &pending.address, &pending.sealed_sha256).await?;
    if there.is_some() && !pending.swept {
        replace(env, pending, rk).await?;
        // A repeat the storage refused for a record that came since
        // wrote nothing ([`unseen`]): whether the escrow stands is asked
        // once more — the words that came may have been confirmed
        // meanwhile, and theirs removed this one (round 8, H).
        there = escrow::stands(env.store, &pending.address, &pending.sealed_sha256).await?;
    }
    if there == Some(true) {
        return Ok(false);
    }
    let plaintext = plain_now(env, pending).await?;
    match write_prepared(env, pending, rk, &plaintext, Write::Alone).await {
        Ok(()) => {
            if there.is_none() && !pending.swept {
                // Written as the only one: nothing is left to remove.
                pending.swept = true;
                save_pending(env.boxed, pending).await?;
            }
            Ok(false)
        }
        Err(e) if e.is(words::ESCROW_EXISTS) => Ok(true),
        Err(e) => Err(e),
    }
}

/// Whether the words in force of this device when the person confirmed
/// ([`Pending::kept`]) were replaced on another device since: the device
/// learnt so, or their escrow is not in vstore and another one of the
/// account stands in its place — looked at as for words that wait
/// ([`in_force_gone`]). Other words were confirmed after these.
async fn kept_replaced(env: &Env<'_>, pending: &Pending) -> Result<bool, CloudError> {
    let Some(kept) = pending.kept.as_deref() else {
        return Ok(false);
    };
    let Some(state) = escrow::load_state(env.boxed).await?.filter(|s| s.address == kept) else {
        return Ok(false);
    };
    if state.replaced_at.is_some() {
        return Ok(true);
    }
    if env.store.head(kept).await?.is_some() {
        return Ok(false);
    }
    escrow::write_once_more(env.boxed, kept).await?;
    crate::overwritten::refresh(&env.sources, env.store, env.boxed, true).await?;
    escrow::replaced_elsewhere(env.boxed).await
}

/// Other words were confirmed for the account after these were, on
/// another device: the last confirmed are the account's, and this
/// confirmation ends — its words are given up ([`give_up`]), the device
/// knows its own were replaced ([`escrow::mark_replaced`]), and nothing
/// of the other set is touched. The refusal the try ends with. Never for
/// a confirmation whose step 6 was made ([`step_6_made`]).
async fn ended_elsewhere(env: &Env<'_>, pending: &Pending) -> CloudError {
    eprintln!("cloud: other words were confirmed for the account since: the confirmation of this device ends");
    if let Err(e) = escrow::mark_replaced(env.boxed).await {
        return e;
    }
    // What the messenger was told of the escrow of these words is of words
    // no longer in force (`escrow::note`).
    escrow::note(&env.sources, env.boxed).await;
    if let Err(e) = give_up(env, pending).await {
        return e;
    }
    CloudError::new(
        words::ISSUED_ELSEWHERE,
        "other words were confirmed for the account on another device since: the words of this device are given up",
    )
}

/// What a try of a confirmation found before step 6.
enum Before {
    /// Step 6 is next; what became of the set of the trusted people.
    Go(Option<crate::social::StaleReason>),
    /// Other words were confirmed for the account since the person's
    /// word: the confirmation ends ([`ended_elsewhere`]), unless its
    /// step 6 was made already ([`step_6_made`]).
    Elsewhere,
}

/// Whether an earlier try of this confirmation made step 6 and died
/// before its mark ([`Pending::committed`]): the key row opens with
/// these words. Asked of the lock once, when the confirmation is about
/// to end because other words were confirmed since (round 6 of the
/// review of row 134 of the plan): the words the lock is under are not
/// given up. Not asked where step 6 cannot have been made — the first
/// try, words issued anew before their replace —, since a try that
/// fails counts against the recovery words of the lock.
async fn step_6_made(env: &Env<'_>, pending: &Pending, word: Word) -> Result<bool, CloudError> {
    if word == Word::First || (pending.anyway && !pending.replaced) {
        return Ok(false);
    }
    opens_the_row(env, pending).await
}

/// A confirmation whose step 6 was made, found when other words were
/// confirmed for the account since ([`step_6_made`]): the lock is under
/// these words, so the reissue is finished as any one past step 6 —
/// the box holds them as the words of this device —, and the device
/// knows at once that another set took their place in the storage
/// ([`escrow::mark_replaced`]): the screen offers to issue anew, and
/// nothing of the other set is touched.
async fn finish_replaced(env: &Env<'_>, pending: &mut Pending) -> Result<Confirmed, CloudError> {
    eprintln!("cloud: other words were confirmed for the account since, and the lock is under the words of this device: the reissue is finished");
    pending.committed = true;
    save_pending(env.boxed, pending).await?;
    finish(env, pending).await?;
    if let Err(e) = escrow::mark_replaced(env.boxed).await {
        eprintln!("cloud: that the words were replaced elsewhere is found by the next look: {e}");
    }
    // `finish` told the messenger what the escrow of these words carries:
    // other words took their place, and it is told so (`escrow::note`).
    escrow::note(&env.sources, env.boxed).await;
    Ok(Confirmed { generation: pending.generation, trustees_stale: None })
}

/// The escrow in force at `keep` is gone after a write beside it: it is
/// written again now (or owed to the next look), and the refusal the
/// caller answers with — [`words::ISSUED_ELSEWHERE`] when the look found
/// that the words of this device were replaced on another one.
async fn restore_in_force(env: &Env<'_>, keep: &str) -> CloudError {
    let written = match escrow::write_once_more(env.boxed, keep).await {
        Ok(()) => crate::overwritten::refresh(&env.sources, env.store, env.boxed, true).await,
        Err(e) => Err(e),
    };
    if let Err(e) = written {
        eprintln!("cloud: the escrow in force is written again at the next pass: {e}");
    }
    if escrow::replaced_elsewhere(env.boxed).await.unwrap_or(false) {
        return CloudError::new(
            words::ISSUED_ELSEWHERE,
            "the words in force on this device were replaced on another device",
        );
    }
    CloudError::new(
        words::ESCROW_NOT_STORED,
        "the storage does not hold both escrows: the one in force was written again, the new words wait",
    )
}

fn secret_needed() -> CloudError {
    CloudError::new(
        words::REISSUE_SECRET_NEEDED,
        "the lock changed since the words were shown: its secret is asked once more",
    )
}

/// Who asks for a try of a confirmation ([`carry_on`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Word {
    /// The person's word itself: «the words are written down».
    First,
    /// The person says it again, the words on the screen ([`confirm`]
    /// of a confirmation under way).
    Again,
    /// Nobody: the start of the app, the hourly pass ([`resume`]).
    Pass,
}

/// Steps 5 to 7 of a reissue the person confirmed ([`Stage::Confirming`]
/// is in the box): made by [`confirm`], and again from the start by every
/// later call and pass until they are done — each step stands being made
/// twice. An error leaves the reissue confirmed and under way, unless
/// other words were confirmed since ([`ended_elsewhere`]; a try that had
/// made step 6 is finished instead, [`finish_replaced`]).
///
/// The order (round 5 of the review of row 134 of the plan): the escrow
/// of the words written beside what stands, replacing nothing, and seen
/// to stand; the shares to the trusted people and their acks (step 5);
/// only then, for words issued anew, the write that replaces every other
/// set ([`replace`]); then the lock (step 6). Whatever fails before the
/// replace leaves every other set as it was, and the person may take the
/// confirmation back; after it only the lock is left, and the words are
/// never given up.
///
/// The code a try ended with is kept in the reissue ([`Pending::stuck`],
/// and since when the tries end with that very code:
/// [`Pending::stuck_since`] — another code counts anew): the screen
/// tells «it finishes by itself» from what needs the person. Not for a
/// reissue the try ended: the box forgot it, and it is not written back.
///
/// While the trusted people do not answer ([`Pending::people_since`]) a
/// try that ended on what passes by itself — before it could ask them —
/// changes nothing: the confirmation still waits for the people, and
/// the code and its time stay theirs.
async fn carry_on(env: &Env<'_>, pending: &mut Pending, word: Word) -> Result<Confirmed, CloudError> {
    let done = carry_on_steps(env, pending, word).await;
    if let Err(e) = &done {
        let held = matches!(load_pending(env.boxed).await, Ok(Some(now)) if now.address == pending.address);
        let people = pending.people_since.is_some()
            && pending.stuck.as_deref() == Some(crate::social::words::SHARES_NOT_ACKED)
            && passes_by_itself(e);
        if held && !people && (pending.stuck.as_deref() != Some(e.code.as_str()) || pending.stuck_since.is_none()) {
            pending.stuck = Some(e.code.clone());
            pending.stuck_since = now().ok();
            if let Err(e) = save_pending(env.boxed, pending).await {
                eprintln!("cloud: why the confirmation did not end was not written: {e}");
            }
        }
    }
    done
}

/// What the next pass gets past with nobody's help, and what says nothing
/// of the trusted people: the network, a server that is busy or failed,
/// the storage, a clock that was off, a closed lock, a messenger that
/// is not running, a secret of this device whose record has not come
/// back from the relays yet. The screen believes the same of these codes for a
/// day (`PASSES_BY_ITSELF` of `recoveryKey.ts`, which holds
/// `shares_not_acked` besides): a test keeps the two lists equal.
const PASSES_BY_ITSELF: [&str; 14] = [
    code::TRANSPORT,
    code::STORAGE,
    code::LOCKED,
    code::NO_HOST,
    code::MESSENGER_STOPPED,
    "offline",
    "no_relay",
    "internal",
    "busy",
    "auth_expired",
    "rate_limited",
    words::ESCROW_NOT_STORED,
    // A write the storage refused because the escrow changed since the
    // look: the next pass looks again.
    words::ESCROW_CHANGED,
    // Words that carry a secret wait for the account to settle on the
    // one of this device (round 4 of pq/enable, A): the record comes
    // back, and the next pass ends the confirmation.
    veydan_shell::seams::pq_code::UNSETTLED,
];

fn passes_by_itself(e: &CloudError) -> bool {
    PASSES_BY_ITSELF.iter().any(|c| e.is(c))
}

/// Step 5 answered: since when the trusted people do not answer
/// ([`Pending::people_since`]) is kept here and nowhere else. A try that
/// ended for want of their acks notes it — the first one since when,
/// every one that it was so now —; a step that passed (the acks came,
/// or there is no set any more) forgets it. Any other end of the step
/// says nothing of the people. What the box refuses is written by the
/// next try.
async fn note_people(env: &Env<'_>, pending: &mut Pending, step: &Result<(), CloudError>) {
    match step {
        Ok(()) if pending.people_since.is_none() && pending.people_last.is_none() => return,
        Ok(()) => {
            pending.people_since = None;
            pending.people_last = None;
        }
        Err(e) if e.is(crate::social::words::SHARES_NOT_ACKED) => {
            let Ok(at) = now() else {
                return;
            };
            if pending.people_since.is_none() {
                // A confirmation that waited for them already, counted
                // by its code alone (a build before this field).
                let waited = pending.stuck.as_deref() == Some(crate::social::words::SHARES_NOT_ACKED);
                pending.people_since = Some(pending.stuck_since.filter(|_| waited).unwrap_or(at));
            }
            pending.people_last = Some(at);
        }
        Err(_) => return,
    }
    if let Err(e) = save_pending(env.boxed, pending).await {
        eprintln!("cloud: since when the trusted people do not answer was not written: {e}");
    }
}

async fn carry_on_steps(env: &Env<'_>, pending: &mut Pending, word: Word) -> Result<Confirmed, CloudError> {
    let rk = pending.rk()?;
    let lock = env.sources.lock;
    let locked = lock.enabled().await;
    let mut elsewhere = false;
    if !pending.replaced {
        if let Some(sha) = pending.replacing.clone() {
            elsewhere = settle_replacing(env, pending, &rk, &sha).await? && pending.anchored;
        }
    }
    let before = if elsewhere {
        Before::Elsewhere
    } else if pending.replaced {
        // The words are the account's: whether they still are is asked
        // before the secret of the lock is.
        if hold_replaced(env, pending, &rk).await? {
            Before::Elsewhere
        } else {
            if locked && pending.wrap.is_none() {
                return Err(secret_needed());
            }
            Before::Go(None)
        }
    } else {
        if locked && pending.wrap.is_none() {
            return Err(secret_needed());
        }
        before_replace(env, pending, &rk, word).await?
    };
    let trustees_stale = match before {
        Before::Go(stale) => stale,
        // A try that made step 6 and died before its mark left the lock
        // under these words: they are not given up.
        Before::Elsewhere if step_6_made(env, pending, word).await? => return finish_replaced(env, pending).await,
        Before::Elsewhere => return Err(ended_elsewhere(env, pending).await),
    };

    // Step 6: the row changes — the point of no return.
    if locked {
        let stored = match &pending.wrap {
            Some(wrap) => lock.recovery_store_wrap_v2(wrap).await,
            None => return Err(secret_needed()),
        };
        match stored {
            Ok(()) => {}
            Err(e) if e.is_row_changed() || e.is_wrap_malformed() => {
                // The key row is of another key now, or what the box
                // kept is not a wrap: it is of no use and is made anew
                // with the secret. (A try that made step 6 and died
                // before its mark stores the same wrap again: the row
                // is still of the key it was made for.)
                pending.wrap = None;
                save_pending(env.boxed, pending).await?;
                return Err(secret_needed());
            }
            Err(e) => return Err(lock_error(e)),
        }
    } else {
        // An account without a lock: its row is told that the recovery
        // is the account's (platform-spec 8.1, `recovery_holder`), so a
        // lock set later — here or on a device the row reaches — issues
        // no words of its own beside these, and the module wraps this
        // key around it (`second_wrap`).
        lock.recovery_hold().await.map_err(lock_error)?;
        // A second wrap the row kept from when a lock was set is under
        // other words — the lock's own of before, or the ones these
        // replace — and a lock set again would open with them: it goes,
        // and the row waits for the wrap of this key as one that never
        // had a lock (review of pq/fork, round 2, 4). Dropped, not
        // written anew: without a lock no words open anything, and a
        // wrap under words whose mark is not written yet would be left
        // in the row by a try that dies here and is given up at the next
        // (`step_6_made` cannot tell without a lock).
        lock.recovery_drop_other(rk.as_bytes()).await.map_err(lock_error)?;
    }
    pending.committed = true;
    // From here the new words are in force: what the box refuses now is
    // finished at the next start (`resume`).
    let marked = save_pending(env.boxed, pending).await;
    if let Err(e) = &marked {
        eprintln!("cloud: the mark of the reissue was not written: {e}");
    }

    // Step 7: the key is in force; the old escrow and shares go.
    if let Err(e) = finish(env, pending).await {
        eprintln!("cloud: the reissue is finished at the next start: {e}");
        // Neither the mark nor the end is in the box: it still holds a
        // confirmation under way, and the caller is told so, not «done».
        // The next try makes step 6 again (the same wrap) and ends it.
        marked?;
    }
    Ok(Confirmed { generation: pending.generation, trustees_stale })
}

/// A try of a confirmation up to its replace: the escrow of the words
/// beside what stands, step 5, and — for words issued anew — the write
/// that replaces every other set. Nothing of another set is touched
/// before that last write.
///
/// A try after the first asks whether other words were confirmed since
/// the person's word, and ends when they were ([`ended_elsewhere`]): the
/// words in force of this device were replaced ([`kept_replaced`]), or
/// the escrow of these words, which stood, is gone beside another one
/// ([`Write::Alone`]). So a confirmation that waited for days — for the
/// people, for the network — never removes a set confirmed after it.
///
/// The escrow is sealed and written again whatever was written when the
/// words were prepared (maybe days ago), and seen to stand before a
/// share leaves. The generation the words were prepared under is kept
/// while it is still above every one used; a deal made since moves the
/// reissue above it.
async fn before_replace(
    env: &Env<'_>,
    pending: &mut Pending,
    rk: &RecoveryKey,
    word: Word,
) -> Result<Before, CloudError> {
    // The escrow in force is deleted at the end of this: looked at first,
    // as before any write.
    crate::overwritten::settle_before_issue(&env.sources, env.store, env.boxed).await?;
    if word != Word::First && kept_replaced(env, pending).await? {
        return Ok(Before::Elsewhere);
    }
    // The lane of the trusted people from the read of the floor to the
    // write of the generation (round 10 of the review, 2).
    let lane = env.shares.hold().await?;
    let set = crate::social::load(env.boxed).await?;
    let floor = if set.is_some() { env.shares.floor().await? } else { Floor::default() };
    let trustees_stale = if set.is_some() && floor.gone {
        crate::social::mark_gone(env.boxed).await?
    } else {
        None
    };
    if trustees_stale.is_some() {
        env.shares.changed().await?;
    }
    let in_set = set.as_ref().map_or(0, |t| t.generation);
    // The set in place is the one an earlier try of this confirmation
    // dealt: its shares are out, nothing is dealt anew.
    let dealt = !floor.gone && set.as_ref().is_some_and(|t| t.generation == pending.generation && !t.stale);
    // Never a generation used before: the one of the words prepared
    // stands while nothing was dealt at or above it since.
    let used = floor.generation.max(in_set).max(escrow::load_generation(env.boxed).await?);
    if !dealt && pending.generation <= used {
        pending.generation = escrow::take_generation(env.boxed, floor.generation, in_set).await?;
        save_pending(env.boxed, pending).await?;
    }
    drop(lane);

    // The escrow of the words, beside what stands.
    let plaintext = plain_now(env, pending).await?;
    let stood = pending.anchored;
    // One that stands now has stood since the person's word: a set
    // confirmed since would have removed it, and no pass writes one
    // that never stood (below).
    let seen = stood || env.store.head(&pending.address).await?.is_some();
    // Once it stands it is written with the word `alone`: gone, it is
    // not put back beside a set confirmed since. And so is one that
    // never stood, by a pass: into room that words confirmed since may
    // have made, it would prove nothing. Only the person's own word
    // writes it beside whatever stands.
    let how = if seen || word == Word::Pass { Write::Alone } else { Write::Keeping };
    match write_prepared(env, pending, rk, &plaintext, how).await {
        Ok(()) => {
            if !pending.anchored {
                pending.anchored = true;
                save_pending(env.boxed, pending).await?;
            }
        }
        // It stood, and is gone beside another escrow.
        Err(e) if stood && e.is(words::ESCROW_EXISTS) => return Ok(Before::Elsewhere),
        // Gone between the look and the write: the next try asks why.
        Err(e) if seen && e.is(words::ESCROW_EXISTS) => return Err(not_stored()),
        // It never stood, and other escrows do: left to the person's
        // word (the end of this try).
        Err(e) if e.is(words::ESCROW_EXISTS) => {}
        Err(e) if pending.anyway && e.is(words::ESCROW_FULL) => {
            // Issued anew with no room: nothing is stored and nothing
            // replaced until the shares are with the people.
            if !pending.no_room {
                pending.no_room = true;
                save_pending(env.boxed, pending).await?;
            }
        }
        Err(e) => return Err(e),
    }

    // Step 5: the shares, and the acks; none to a set whose config is gone.
    let with_the_people = if dealt {
        env.shares.again(rk, pending.generation).await
    } else if !floor.gone {
        env.shares.deliver(rk, pending.generation, floor.generation).await
    } else {
        Ok(())
    };
    note_people(env, pending, &with_the_people).await;
    with_the_people?;

    // The escrow once more, after the wait for the people (it may have
    // been minutes): step 6 puts in force only words whose escrow stands.
    // By a `HEAD` against the bytes written — a read would tell every
    // device of the owner that the escrow was opened.
    let there = if pending.anchored {
        escrow::stands(env.store, &pending.address, &pending.sealed_sha256).await?
    } else {
        None
    };
    // An escrow that never stood proves nothing of what was confirmed
    // since the person's word: only that word said again puts such words
    // in force, never a pass.
    if !pending.anchored && word == Word::Pass {
        return Err(CloudError::new(
            words::REISSUE_CONFIRM_AGAIN,
            "the shares are with the people; the words are put in force once the person confirms them again",
        ));
    }
    if pending.anyway {
        // The replace: every other set goes from here. While the escrow
        // of these words stands no other set was confirmed since the
        // person's word; one that is gone is left to the next try, which
        // asks why.
        if pending.anchored && there.is_none() {
            return Err(not_stored());
        }
        replace(env, pending, rk).await?;
    } else if there != Some(true) {
        let plaintext = plain_now(env, pending).await?;
        match write_prepared(env, pending, rk, &plaintext, Write::Alone).await {
            Ok(()) => {}
            Err(e) if e.is(words::ESCROW_EXISTS) => return Ok(Before::Elsewhere),
            Err(e) => return Err(e),
        }
    }
    Ok(Before::Go(trustees_stale))
}

/// Whether the Recovery Key was issued on another device: the box holds no
/// escrow state of this one, yet the server says the recovery is configured
/// (`server_configured`, from `GET /account`). The row of the lock cannot
/// tell: `Lock::set` issues words of version 2 on every device, so a lock
/// of version 2 proves nothing (the marker for devices without a lock is
/// decision D12, after the release). A second key issued by accident would
/// replace the first one unseen (audit KA1-02).
pub async fn issued_elsewhere(env: &Env<'_>, server_configured: bool) -> Result<bool, CloudError> {
    if escrow::load_state(env.boxed).await?.is_some() {
        return Ok(false);
    }
    Ok(server_configured)
}

/// [`issued_elsewhere`] as the refusal [`words::ISSUED_ELSEWHERE`].
pub async fn refuse_elsewhere(env: &Env<'_>, server_configured: bool) -> Result<(), CloudError> {
    if issued_elsewhere(env, server_configured).await? {
        return Err(CloudError::new(
            words::ISSUED_ELSEWHERE,
            "the recovery key was issued on another device: reissue it there, restore with the words, or issue anew on purpose",
        ));
    }
    Ok(())
}

/// The first issue of the Recovery Key of the cloud on this device, both
/// steps in one call ([`first_prepare`], then [`confirm`]): for a caller
/// that needs no word of the person between them. Refused with
/// [`words::ALREADY_SET_UP`] once the box holds a key: the way on is
/// [`reissue`].
///
/// `for_shares`: as in [`reissue`].
pub async fn first_setup(env: &Env<'_>, current_secret: &str, for_shares: bool) -> Result<Issued, CloudError> {
    let issued = first_prepare(env, current_secret, for_shares, true).await?;
    confirm_at_once(env, current_secret, issued).await
}

/// Step one of the first issue of the Recovery Key of the cloud on this
/// device ([`prepare`]): the words the lock may have issued before are
/// not known here, so a key of the cloud is always a new one. Refused with
/// [`words::ALREADY_SET_UP`] once the box holds a key: the way on is
/// [`prepare`].
///
/// `anyway`: the person issues although a key may have been issued on
/// another device. Without it the escrow is written as the account's
/// first ([`EscrowStore::put_alone`]): when vstore holds an escrow of the
/// account already — a key issued elsewhere, which vcloud's record of the
/// trusted people cannot show ([`issued_elsewhere`]) — nothing is written
/// and the issue is refused with [`words::ISSUED_ELSEWHERE`].
pub async fn first_prepare(
    env: &Env<'_>,
    current_secret: &str,
    for_shares: bool,
    anyway: bool,
) -> Result<Issued, CloudError> {
    if escrow::load_rk(env.boxed).await?.is_some() {
        return Err(CloudError::new(
            words::ALREADY_SET_UP,
            "the recovery key of the cloud is issued on this device",
        ));
    }
    prepare_as(env, current_secret, for_shares, if anyway { Room::Anyway } else { Room::Alone }).await
}

/// A new Recovery Key in place of the one in force, by the seven steps,
/// both calls in one ([`prepare`], then [`confirm`]) — all or nothing, as
/// before the two steps: a failure before step 6 gives the words up
/// (unless they took the place of every other set already: such words
/// are never given up, and their confirmation stays under way). For a
/// caller that needs no word of the person between them; the commands of
/// the app go by the two steps.
///
/// `for_shares`: the key is issued so that shares of it can go to trusted
/// people (decision D25 of internal/pq-plan.md). No share is issued under
/// a key whose escrow ever carried the post-quantum secret of the account
/// — a storage that kept that object would give the secret to whoever
/// rebuilds the key from the shares — so the people are set up under a
/// new key, and that key is marked as one whose shares are out before its
/// escrow is sealed: the escrow keeps the secret out from its first byte
/// (version 2 with `pq: null`). Nothing else differs: the old escrow is
/// deleted, the old shares revoked, the words come back once. The people
/// are set up after it, when the person has the new words written down.
/// A key so issued whose people are never set up stays what it is — its
/// escrow does not carry the secret — until the next reissue without
/// `for_shares`.
pub async fn reissue(env: &Env<'_>, current_secret: &str, for_shares: bool) -> Result<Issued, CloudError> {
    let issued = prepare(env, current_secret, for_shares).await?;
    confirm_at_once(env, current_secret, issued).await
}

/// [`confirm`] right after [`prepare`]; a confirmation that fails gives
/// the words up ([`cancel`]), so that the call is all or nothing.
async fn confirm_at_once(env: &Env<'_>, current_secret: &str, issued: Issued) -> Result<Issued, CloudError> {
    match confirm(env, &issued.token, Some(current_secret)).await {
        Ok(confirmed) => Ok(Issued {
            generation: confirmed.generation,
            trustees_stale: issued.trustees_stale.or(confirmed.trustees_stale),
            words: issued.words,
            token: issued.token,
        }),
        Err(e) => {
            if let Err(e) = cancel(env, Some(&issued.token)).await {
                eprintln!("cloud: the words of a reissue that failed are given up at the next start: {e}");
            }
            Err(e)
        }
    }
}

/// Step one of a reissue (row 134 of the plan): steps 1 to 4 of the seven
/// — the secret of the lock, RK′ and its generation, the wrap, the escrow
/// under RK′ at its new address — and the words, handed out for the
/// person to write down. Nothing of the key in force is touched: the old
/// words open the lock and the old escrow, the shares out there stand.
/// The reissue waits in the box ([`Stage::Prepared`]) for [`confirm`] or
/// [`cancel`].
///
/// Asked again while words wait or are being put in force — the answer
/// was lost, the app was closed on the card — it hands out the same words
/// (the secret of the lock is checked again, and the wrap made anew).
/// Words that wait and were prepared for the other purpose (`for_shares`)
/// were never confirmed: they are given up and new ones made.
///
/// vstore keeps two escrows of an account, and a third address pushes one
/// out. So an escrow given up or replaced earlier is deleted first
/// ([`retire`]) — [`words::ESCROW_NOT_RETIRED`] while its `DELETE` is not
/// answered —, the new one is written beside the escrow in force named as
/// the one to keep, and both are seen to stand before the words are
/// handed out.
///
/// `for_shares`: as in [`reissue`].
///
/// Refused, with nothing written: [`words::ESCROW_FULL`] when vstore
/// holds two escrows of the account already (another device has words in
/// force or words that wait), and [`words::ISSUED_ELSEWHERE`] on a
/// device that learnt its words were replaced on another one. The way on
/// is the person's own word to issue anew ([`prepare_anyway`]).
///
/// Nothing of another device is replaced by this call, whatever it is
/// asked: no escrow leaves vstore before the person confirms.
pub async fn prepare(env: &Env<'_>, current_secret: &str, for_shares: bool) -> Result<Issued, CloudError> {
    prepare_as(env, current_secret, for_shares, Room::Beside).await
}

/// [`prepare`] on the person's word to issue anew, whatever stands for
/// the account. One set of words per account, the last one confirmed:
/// the words are handed out and nothing of another set is touched —
/// their escrow is written beside what stands when there is room, and
/// not at all when there is none ([`Pending::no_room`]). A cancel, or a
/// device that never comes back, leaves every other set as it was. The
/// confirmation writes the escrow as the account's once the shares are
/// with the trusted people ([`replace`]): every escrow of another device
/// goes then, and its words open nothing from there on.
pub async fn prepare_anyway(env: &Env<'_>, current_secret: &str, for_shares: bool) -> Result<Issued, CloudError> {
    prepare_as(env, current_secret, for_shares, Room::Anyway).await
}

/// How the escrow of new words may be written beside what vstore holds
/// of the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Room {
    /// The account's first escrow: refused beside any other
    /// ([`first_prepare`] without `anyway`).
    Alone,
    /// Beside the escrow in force, replacing nothing ([`prepare`]).
    Beside,
    /// On the person's word to issue anew: the words are handed out
    /// whether there is room or not, and replace every other set once
    /// confirmed.
    Anyway,
}

/// [`prepare`], with the room its escrow may take.
async fn prepare_as(env: &Env<'_>, current_secret: &str, for_shares: bool, room: Room) -> Result<Issued, CloudError> {
    if let Some(mut pending) = load_pending(env.boxed).await? {
        let shown = pending.waits() || pending.confirmed();
        if !shown || (pending.confirmed() && pending.for_shares != for_shares) {
            return Err(CloudError::new(
                words::REISSUE_PENDING,
                "new words are being put in force on this device; nothing else is issued until that is done",
            ));
        }
        if pending.for_shares == for_shares {
            return show_again(env, &mut pending, current_secret).await;
        }
        give_up(env, &pending).await?;
    }
    let state = escrow::load_state(env.boxed).await?;
    if room != Room::Anyway && state.as_ref().is_some_and(|s| s.replaced_at.is_some()) {
        return Err(CloudError::new(
            words::ISSUED_ELSEWHERE,
            "the words of this device were replaced on another device: reissue there, restore with the new words, or issue anew on purpose",
        ));
    }
    // No third escrow: what was given up or replaced goes first.
    retire(env).await?;
    if load_retired(env.boxed).await?.iter().any(|old| !old.deleted) {
        return Err(CloudError::new(
            words::ESCROW_NOT_RETIRED,
            "an escrow of earlier words is not deleted yet: new words are issued once the storage answers",
        ));
    }
    // A reissue deletes the escrow in force: it is looked at first, as
    // before any write. A post-quantum secret in it that this device lacks
    // is taken; one it can neither take nor call dead refuses the reissue
    // before anything is made, and so does an escrow that cannot be read.
    // What the look reads is told to the vault (`overwritten`): an escrow
    // written over by an older build is one the creator of a re-creation
    // is to know of, whatever becomes of this reissue.
    crate::overwritten::settle_before_issue(&env.sources, env.store, env.boxed).await?;
    // How the shares of step 5 would leave, asked of the relays before
    // anything is made (cloud-recovery.md 8.7): none answering refuses the
    // reissue here.
    // The lane of the trusted people from the read of the floor to the
    // write of `reissue.pending` (round 10 of the review, 2).
    let lane = env.shares.hold().await?;
    let set = crate::social::load(env.boxed).await?;
    // Never one used before, on this device or another (cloud-recovery.md
    // §1, rounds 7 and 8 of the review of the branch): above vcloud's
    // record when shares are dealt, taken and written down at once.
    let floor = if set.is_some() { env.shares.floor().await? } else { Floor::default() };
    // A set whose config is gone on vcloud (another device turned the
    // recovery off) is not dealt by a reissue for new words: they leave
    // without shares, and the people come back by a setup (round 10, 6).
    let in_place = set.is_some() && !floor.gone;
    // Stale at once, under the lane, said in the result (round 11, 2) and
    // told to the screen (round 12, 5); `turned_off_here` when the config
    // went by this device's own DELETE whose answer was lost (round 12, 4).
    let trustees_stale = if set.is_some() && floor.gone {
        crate::social::mark_gone(env.boxed).await?
    } else {
        None
    };
    if trustees_stale.is_some() {
        env.shares.changed().await?;
    }
    let form = if in_place { env.shares.form().await? } else { None };
    let lock = env.sources.lock;
    let generation = escrow::take_generation(env.boxed, floor.generation, set.map_or(0, |t| t.generation)).await?;

    // Steps 1 to 3: the owner, RK′, the wrap — kept as the key row will
    // store it, without the words. A device without a lock has no wrap to
    // make; its escrow says `lock: null`.
    let rk = RecoveryKey::generate().map_err(crypto)?;
    let wrap = if lock.enabled().await {
        Some(
            lock.recovery_prepare_v2(current_secret, rk.as_bytes())
                .await
                .map_err(lock_error)?
                .wrap(),
        )
    } else {
        None
    };

    // Step 4: the new escrow at its new address; the old one stays. Sealed
    // before the box knows of the reissue: a failure here leaves nothing.
    let recovery = veydan_recovery::RecoveryParams {
        k: 0,
        n: 0,
        generation,
    };
    let auth = rk.escrow_auth().map_err(crypto)?;
    let address = auth.escrow_address();
    // RK′ is made here and now: no share of it exists yet. With trusted
    // people on this device its shares follow at step 5, and a key issued
    // for the trusted people gets them at the setup that follows: either
    // way the key is marked as one whose shares are out before its escrow
    // is sealed. When every trusted person in place has a key record (a
    // real answer of the relays) the shares of step 5 leave hybrid, the
    // key is marked so and its escrow carries the post-quantum secret
    // (cloud-recovery.md 8.7, reissue to hybrid); otherwise `plain_of`
    // leaves the secret out of it from its first byte (decision D25:
    // classical shares only of a key whose escrow never carried the
    // secret). A key «for the trusted people» with nobody in place yet
    // carries no secret until the set made under it is all hybrid. Without
    // either it is marked as a key of which no share was ever issued, and
    // carries the secret.
    // A device to be confirmed cannot put the secret in: under a key all
    // hybrid its `pq: null` would be refused (R6), so its words are
    // classical ones from the first byte (finding 10 of the re-review).
    // An account without the protection sends the set without the word
    // `set: "hybrid"` (`Social::send_shares`): the mark leaves `worded` to
    // that first send (review of the branch, 1).
    let held = escrow::held_of(&env.sources).await?;
    // A secret the account has not settled on goes into no escrow, and the
    // words are issued all the same: their escrow carries none until the
    // record of this device came back, and the write that follows puts it
    // in. Only words whose shares would leave hybrid wait: their escrow
    // must carry the secret from its first byte, and words made classical
    // for a state that lasts a moment would stay classical for good.
    let unsettled = matches!(held, veydan_shell::seams::PqHeld::Secret(_)) && !escrow::settled_of(&env.sources).await?;
    if unsettled && form == Some(true) {
        return Err(escrow::unsettled());
    }
    // The rule `escrow::new_words_withhold` tells the screens by before
    // anything is issued (rows 276, 277 of §11 of internal/pq-plan.md).
    let how = escrow::NewKey::of(form, &held, for_shares, in_place);
    // The words in force carry a secret, and the new ones — of a key no
    // share of which is to leave, which may carry one — would carry none
    // while the account has not settled on the secret of this device:
    // the confirmation would delete the only copy of the secret under
    // words. The escrow in force is read once and its secret goes under
    // the new words as it stands; one that cannot be read refuses the
    // reissue before anything is made (round 4 of pq/enable, A). A key
    // made for the trusted people, or a classical one, keeps the secret
    // out as it does on a settled holder.
    let in_force_plain = if unsettled && how == escrow::NewKey::Never {
        escrow::in_force_for_new_words(env.store, env.boxed).await?
    } else {
        None
    };
    escrow::mark_new_key(env.boxed, &address, how).await?;
    let base = escrow::gather(&env.sources, generation, recovery).await?;
    // Nothing stands at the address of a key made a moment ago.
    let plaintext =
        match escrow::plain_of(&env.sources, env.boxed, &address, base.clone(), false).await {
            Err(e) if e.is(veydan_shell::seams::pq_code::UNSETTLED) => {
                escrow::plain_unsettled(env.boxed, &address, base, in_force_plain.as_ref()).await
            }
            plain => plain,
        }?;
    if plaintext.pq.is_some() {
        // Before the object leaves: no share of this key from here on.
        escrow::mark_carried(env.boxed, &address).await?;
    }
    let sealed = escrow::seal_plain(&rk, &plaintext).await?;
    let mut pending = Pending {
        rk_hex: Zeroizing::new(crate::nip98::hex(rk.as_bytes())),
        generation,
        address,
        fingerprint: escrow::fingerprint_of(&plaintext),
        base_fingerprint: Some(escrow::fingerprint(&plaintext.base)),
        sealed_sha256: escrow::sha256_hex(&sealed),
        written_at: plaintext.base.created_at,
        started_at: now()?,
        committed: false,
        pq_generation: plaintext.pq_generation(),
        pq_withheld: plaintext.withheld.map(str::to_string),
        stage: Stage::UnderWay,
        for_shares,
        wrap,
        stuck: None,
        no_room: false,
        anyway: room == Room::Anyway,
        kept: None,
        anchored: false,
        replacing: None,
        replaced: false,
        swept: false,
        stuck_since: None,
        people_since: None,
        people_last: None,
        over: None,
    };
    save_pending(env.boxed, &pending).await?;
    drop(lane);
    // The escrow in force of this device, unless its words were replaced
    // on another one: then nothing of this device stands to be kept.
    let in_force = escrow::load_state(env.boxed).await?.filter(|s| s.replaced_at.is_none()).map(|s| s.address);
    // No write of words that only wait replaces an escrow, whatever the
    // person asked: beside two that stand it is refused (B2: a second
    // device must not push out the words in force). A device without an
    // escrow in force names its own address.
    let keep = in_force.as_deref().unwrap_or(pending.address.as_str());
    let put = match room {
        Room::Alone if in_force.is_none() => env.store.put_alone(&pending.address, &sealed).await,
        _ => env.store.put_keeping(&pending.address, &sealed, keep).await,
    };
    let put = match put {
        Err(e) if room == Room::Anyway && e.is(words::ESCROW_FULL) => {
            // Issued anew with no room: nothing is stored and nothing
            // replaced. The words are handed out all the same — the
            // person asked for them knowing what stands — and their
            // escrow is written by the confirmation, in place of every
            // other one.
            pending.no_room = true;
            Ok(())
        }
        other => other,
    };
    // Words that were never handed out: no share of them exists.
    if let Err(e) = put {
        give_up_as(env, &pending, true).await?;
        if room == Room::Alone && e.is(words::ESCROW_EXISTS) {
            return Err(CloudError::new(
                words::ISSUED_ELSEWHERE,
                "the storage holds an escrow of this account already: the recovery key was issued on another device",
            ));
        }
        return Err(e);
    }
    // Both stand, or no words are handed out: the new escrow as it was
    // written, and the one in force — which a storage that does not know
    // the word «keep» may have dropped for the third address, and which
    // another device that replaced the words deleted.
    let stands = if pending.no_room {
        // Nothing was written: nothing to see, and nothing was dropped.
        Ok(true)
    } else {
        match escrow::stands(env.store, &pending.address, &pending.sealed_sha256).await {
            Ok(Some(true)) => match &in_force {
                Some(keep) => env.store.head(keep).await.map(|there| there.is_some()),
                None => Ok(true),
            },
            Ok(_) => Ok(false),
            Err(e) => Err(e),
        }
    };
    match stands {
        Ok(true) => {}
        Ok(false) => {
            give_up_as(env, &pending, true).await?;
            return Err(match &in_force {
                // Written again now, unless the look finds that the
                // words of this device were replaced.
                Some(keep) => restore_in_force(env, keep).await,
                None => CloudError::new(
                    words::ESCROW_NOT_STORED,
                    "the storage does not hold the escrow of the new words: none are issued now",
                ),
            });
        }
        Err(e) => {
            give_up_as(env, &pending, true).await?;
            return Err(e);
        }
    }
    // The escrow stands: the words open it (or, with no room, will once
    // they are confirmed). Written down before they are handed out — a
    // reissue the box still calls «being made» is given up at the next
    // start, and the words would open nothing.
    pending.stage = Stage::Prepared;
    if let Err(e) = save_pending(env.boxed, &pending).await {
        give_up_as(env, &pending, true).await?;
        return Err(e);
    }
    Ok(Issued { words: rk.words(), generation, trustees_stale, token: pending.address })
}

/// The words of a reissue handed out again: the secret of the lock is the
/// confirmation of the owner as at step 1, and the wrap of step 3 is made
/// anew with it (the key row may have changed since).
async fn show_again(env: &Env<'_>, pending: &mut Pending, current_secret: &str) -> Result<Issued, CloudError> {
    let rk = pending.rk()?;
    let lock = env.sources.lock;
    if lock.enabled().await {
        let prepared = lock.recovery_prepare_v2(current_secret, rk.as_bytes()).await.map_err(lock_error)?;
        // Under the lane of the trusted people: a setup of theirs gives
        // up words that wait ([`drop_waiting`]), and this write must not
        // bring back what it gave up a moment ago.
        let _lane = env.shares.hold().await?;
        match load_pending(env.boxed).await? {
            Some(now) if now.address == pending.address => *pending = now,
            _ => return Err(not_prepared("the words that waited were given up meanwhile")),
        }
        pending.wrap = Some(prepared.wrap());
        save_pending(env.boxed, pending).await?;
    }
    Ok(Issued {
        words: rk.words(),
        generation: pending.generation,
        trustees_stale: None,
        token: pending.address.clone(),
    })
}

fn not_prepared(why: &str) -> CloudError {
    CloudError::new(words::REISSUE_NOT_PREPARED, why)
}

/// Step two of a reissue (row 134 of the plan): the person has the words
/// named by `token` written down. Their word is written into the box
/// first ([`Stage::Confirming`]), then steps 5 to 7 are made
/// ([`carry_on`]): the escrow of the words written again and seen to
/// stand, the shares of the new key to the trusted people and their acks,
/// for words issued anew the write that replaces every other set
/// ([`replace`]), the wrap into the key row (the point of no return), the
/// old escrow deleted and the old shares revoked. A failure before step 6
/// leaves the reissue confirmed: the call is made again, every start and
/// every hourly pass carries it on ([`resume`]), and only [`cancel`]
/// takes it back — until the replace. Until step 6 the old words open
/// the lock; until the replace they open the account.
///
/// Said again for a confirmation under way, it is the person's word once
/// more: it makes the replace also for words whose escrow never stood
/// ([`words::REISSUE_CONFIRM_AGAIN`]).
///
/// `token`: of the words the screen showed ([`Issued::token`]). Other
/// words than the ones that wait — prepared anew since, for another
/// purpose, or given up — are [`words::REISSUE_NOT_PREPARED`]: nothing the
/// person did not see is put in force. Said twice (the first answer was
/// lost), the second finds the words of the token in force and says so.
///
/// `current_secret`: the secret of the lock, to make the wrap of step 3
/// anew — needed only when the key row changed since the words were shown
/// ([`words::REISSUE_SECRET_NEEDED`]).
pub async fn confirm(env: &Env<'_>, token: &str, current_secret: Option<&str>) -> Result<Confirmed, CloudError> {
    // Whether the words in force were replaced on another device while
    // these waited: asked before the lane is taken — the look may write
    // the escrow in force again, and what it calls is not made under the
    // lane of the trusted people.
    let gone = match load_pending(env.boxed).await? {
        Some(waiting) if waiting.address == token && waiting.waits() => in_force_gone(env, &waiting).await?,
        _ => false,
    };
    // Under the lane of the trusted people: a setup of theirs gives up
    // words that wait ([`drop_waiting`]), and must not find them between
    // this read and the write of the person's word.
    let lane = env.shares.hold().await?;
    let Some(mut pending) = load_pending(env.boxed).await? else {
        let in_force = escrow::load_state(env.boxed).await?.is_some_and(|s| s.address == token);
        if in_force && escrow::load_rk(env.boxed).await?.is_some() {
            return Ok(Confirmed {
                generation: escrow::load_generation(env.boxed).await?,
                trustees_stale: None,
            });
        }
        return Err(not_prepared("no new words wait on this device"));
    };
    if pending.address != token {
        return Err(not_prepared("the words that wait are not the ones this confirmation names"));
    }
    if pending.committed {
        drop(lane);
        finish(env, &pending).await?;
        return Ok(Confirmed { generation: pending.generation, trustees_stale: None });
    }
    if pending.stage == Stage::UnderWay {
        return Err(not_prepared("the words were not handed out: their escrow is not known written"));
    }
    if pending.waits() && gone {
        // The words in force were replaced on another device while these
        // waited (B2): they were made to replace what is in force no
        // more, and are given up.
        drop(lane);
        give_up(env, &pending).await?;
        return Err(CloudError::new(
            words::ISSUED_ELSEWHERE,
            "the words in force were replaced on another device while the new ones waited: they are given up",
        ));
    }
    if let Some(secret) = current_secret {
        let lock = env.sources.lock;
        if lock.enabled().await {
            let rk = pending.rk()?;
            let prepared = lock.recovery_prepare_v2(secret, rk.as_bytes()).await.map_err(lock_error)?;
            pending.wrap = Some(prepared.wrap());
        }
    }
    // The person's word, before anything is made of it — and, with the
    // first one, the escrow in force it is said over.
    let word = if pending.waits() { Word::First } else { Word::Again };
    if word == Word::First {
        pending.kept = in_force_of(env, &pending).await?;
    }
    pending.stage = Stage::Confirming;
    save_pending(env.boxed, &pending).await?;
    drop(lane);
    carry_on(env, &mut pending, word).await
}

/// The words of a reissue are given up (row 134 of the plan): their
/// escrow is deleted ([`give_up`]) and the old words stay in force as
/// they were all along — also for words the person confirmed that are not
/// in force yet: the shares that left are revoked and the key in force is
/// dealt anew above them. `token`: when given, only the words it names.
/// `false`: nothing to give up — no reissue, or one past its point of no
/// return, whose words are in force (it is finished here).
///
/// Refused with [`words::REISSUE_PENDING`], and nothing is deleted, once
/// the confirmed words took the place of every other set in the storage
/// or the write that does so left ([`Pending::replaces`]): the old words
/// may open nothing any more, and given up, the account would be left
/// without words. The way on is the lock ([`confirm`] with its secret).
pub async fn cancel(env: &Env<'_>, token: Option<&str>) -> Result<bool, CloudError> {
    let Some(mut pending) = load_pending(env.boxed).await? else {
        return Ok(false);
    };
    if token.is_some_and(|t| t != pending.address) {
        return Err(not_prepared("the words that wait are not the ones named"));
    }
    // A confirmation may have made step 6 and died before its mark: the
    // row is asked, once, on the person's own word.
    let in_force = pending.committed
        || in_force(env, &pending).await?
        || (pending.confirmed() && pending.wrap.is_some() && opens_the_row(env, &pending).await?);
    if in_force {
        pending.committed = true;
        save_pending(env.boxed, &pending).await?;
        finish(env, &pending).await?;
        return Ok(false);
    }
    if pending.replaces() {
        // The escrow of these words took the place of every other set
        // (or the write that does so left): given up, the account would
        // be left without words that open it. The way on is the lock.
        return Err(CloudError::new(
            words::REISSUE_PENDING,
            "the new words took the place of the others in the storage: they are not given up, the lock is put under them",
        ));
    }
    give_up(env, &pending).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::escrow::testing::{signer, FakeVstore, MemoryBox};
    use std::sync::{Arc, Mutex};
    use veydan_core::{db, Schema};
    use veydan_lock::Lock;
    use veydan_shell::seams::{pq_code, Signer};
    use veydan_sync_host::config::{save_binding, VaultBinding};

    const NSEC: [u8; 32] = [0x42; 32];
    const PIN: &str = "4821";
    const LOCK: Schema = Schema {
        module: "lock",
        steps: veydan_lock::SCHEMA_STEPS,
    };

    /// A device with a data file, a lock and a binding to a vault.
    struct Device {
        db: sqlx::Pool<sqlx::Sqlite>,
        lock: Lock,
        signer: Arc<dyn Signer>,
        vstore: Arc<FakeVstore>,
        store: crate::escrow::HttpEscrowStore,
        boxed: MemoryBox,
        /// The messenger's seam of the post-quantum secret, when the
        /// product has one.
        pq: Option<crate::escrow::testing::FakePq>,
        /// The server of the account, when the test has one.
        api: Option<crate::api::HttpCloud>,
        _dir: tempfile::TempDir,
    }

    impl Device {
        async fn new(with_lock: bool) -> Self {
            Self::at(Arc::new(FakeVstore::default()), with_lock).await
        }

        /// A device of the same account that talks to `vstore`.
        async fn at(vstore: Arc<FakeVstore>, with_lock: bool) -> Self {
            let dir = tempfile::tempdir().expect("dir");
            let db = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, LOCK])
                .await
                .expect("db");
            let lock = Lock::new(db.clone());
            lock.open_default().await.expect("open");
            if with_lock {
                lock.set(Some(PIN.into()), None, Some("pin".into()), None)
                    .await
                    .expect("set");
            }
            save_binding(
                &db,
                &VaultBinding {
                    vault_id: "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c".into(),
                    vmk_b64: base64::Engine::encode(
                        &base64::engine::general_purpose::STANDARD,
                        [0x77; 32],
                    ),
                },
            )
            .await
            .expect("binding");
            let signer = signer(NSEC);
            *vstore.identity.lock().expect("identity") =
                Some(signer.pubkey().await.expect("pubkey"));
            let store = crate::escrow::HttpEscrowStore::new(vstore.clone(), signer.clone());
            Self {
                db,
                lock,
                signer,
                vstore,
                store,
                boxed: MemoryBox::default(),
                pq: None,
                api: None,
                _dir: dir,
            }
        }

        /// The same device with a messenger that keeps the secret.
        async fn with_pq() -> Self {
            Self { pq: Some(crate::escrow::testing::FakePq::default()), ..Self::new(true).await }
        }

        /// Another device of the account, at the same vstore, with a
        /// messenger that keeps the secret.
        async fn beside(&self, with_lock: bool) -> Self {
            Self {
                pq: Some(crate::escrow::testing::FakePq::default()),
                ..Self::at(self.vstore.clone(), with_lock).await
            }
        }

        fn pq(&self) -> &crate::escrow::testing::FakePq {
            self.pq.as_ref().expect("a messenger with the secret")
        }

        fn sources(&self) -> Sources<'_> {
            Sources {
                lock: &self.lock,
                db: &self.db,
                signer: self.signer.as_ref(),
                pq: self.pq.as_ref().map(|pq| pq as &dyn veydan_shell::seams::PqAccount),
                api: self.api.as_ref().map(|api| api as &dyn crate::api::CloudApi),
                notes: None,
            }
        }

        fn env<'a>(&'a self, shares: &'a dyn ShareDelivery) -> Env<'a> {
            Env {
                sources: self.sources(),
                store: &self.store,
                boxed: &self.boxed,
                shares,
            }
        }

        fn objects(&self) -> Vec<String> {
            let mut keys: Vec<String> = self
                .vstore
                .objects
                .lock()
                .expect("objects")
                .keys()
                .cloned()
                .collect();
            keys.sort();
            keys
        }

        /// The escrow at the address of `words`, opened with them.
        async fn escrow_of(&self, words: &str) -> veydan_recovery::Escrow {
            let rk = RecoveryKey::from_words(words).expect("rk");
            let bytes = self
                .store
                .get(&rk.escrow_auth().expect("auth"))
                .await
                .expect("get");
            escrow::open(&rk, bytes).await.expect("open")
        }
    }

    /// A reset as the app makes one since 2026-12-09: only of a vault the
    /// lock does not open. Another device changes the PIN — the same key
    /// under a wrap this PIN does not open — while this one keeps its own
    /// lock, as `reset_that_carries` of `second_wrap` does; `lock` sees the
    /// mismatch, and the reset gives the vault a new key, as the reset of
    /// an open vault did before.
    async fn reset_of_a_mismatch(db: &sqlx::Pool<sqlx::Sqlite>, lock: &Lock) {
        let hash: Option<String> = sqlx::query_scalar("SELECT lock_hash FROM password_vault")
            .fetch_one(db)
            .await
            .expect("hash");
        let theirs = Lock::new(db.clone());
        theirs.open_default().await.expect("open");
        assert!(theirs.unlock(PIN).await.expect("unlock"));
        theirs.set(Some("9999".into()), Some(PIN.into()), Some("pin".into()), None).await.expect("their PIN");
        sqlx::query("UPDATE password_vault SET lock_hash = ?").bind(hash).execute(db).await.expect("hash");
        lock.refresh_after_sync().await;
        if lock.status().await.locked {
            assert!(lock.unlock(PIN).await.expect("unlock"));
        }
        assert_eq!(lock.status().await.vault, "mismatch");
        // A lock that was closed holds no key of the row: the person says
        // the recovery key is not to be had, as the screen asks it.
        lock.reset(PIN, true, |_| Box::pin(async { Ok(()) })).await.expect("reset");
    }

    /// Shares that fail when told to, remember the revokes, and may reset
    /// the lock from under the reissue while delivering (another path of
    /// the app between step 5 and step 6).
    #[derive(Default)]
    struct Shares {
        fail: Mutex<bool>,
        /// The people do not answer: the shares went, their acks did not
        /// come (`shares_not_acked`).
        silent: Mutex<bool>,
        reset_lock: Mutex<Option<(Lock, sqlx::Pool<sqlx::Sqlite>)>>,
        delivered: Mutex<Vec<u32>>,
        revoked: Mutex<Vec<u32>>,
    }

    impl ShareDelivery for Shares {
        fn deliver<'a>(&'a self, _rk: &'a RecoveryKey, generation: u32, _floor: u32) -> SeamFuture<'a, ()> {
            Box::pin(async move {
                if *self.fail.lock().expect("fail") {
                    return Err(CloudError::new("transport", "the relay is away"));
                }
                let other = self.reset_lock.lock().expect("reset").take();
                if let Some((other, db)) = other {
                    other.open_default().await.expect("open");
                    reset_of_a_mismatch(&db, &other).await;
                }
                self.delivered.lock().expect("delivered").push(generation);
                if *self.silent.lock().expect("silent") {
                    return Err(CloudError::new(crate::social::words::SHARES_NOT_ACKED, "the people do not answer"));
                }
                Ok(())
            })
        }
        fn revoke(&self, generation: u32) -> SeamFuture<'_, ()> {
            self.revoked.lock().expect("revoked").push(generation);
            Box::pin(async { Ok(()) })
        }
    }

    /// Review round 8, item 5: the escrow carries the raw key of the lock.
    /// A key in memory that another lock over the data file put out of the
    /// row (a reset there) is never carried: the lock follows the row
    /// first, and a key it cannot open is a closed lock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_escrow_never_carries_a_key_the_row_no_longer_has() {
        let device = Device::new(true).await;
        let (_, before) = device.lock.require_open().expect("open");
        let other = Lock::new(device.db.clone());
        other.open_default().await.expect("open");
        assert!(other.unlock(PIN).await.expect("unlock"));
        reset_of_a_mismatch(&device.db, &other).await;
        let now = veydan_lock::key_id(&device.db).await.expect("row").expect("a row");
        assert_ne!(before, now);
        assert_eq!(device.lock.require_open().expect("open").1, before, "behind the row");

        let gathered = crate::escrow::gather(
            &device.sources(),
            1,
            veydan_recovery::RecoveryParams { k: 0, n: 0, generation: 0 },
        )
        .await;
        match gathered {
            Ok(escrow) => assert_eq!(escrow.lock.as_ref().map(|l| l.vault_id.clone()), Some(now)),
            Err(e) => assert!(e.is(code::LOCKED), "{e}"),
        }
    }

    /// §4: the escrow names the storage the vault of this device lives
    /// in, with the access to it, and follows the settings of sync.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_escrow_names_the_storage_of_the_device_and_follows_it() {
        use veydan_recovery::Storage;
        use veydan_sync_host::config::{load_config, save_config};

        let device = Device::new(true).await;
        let mut cfg = load_config(&device.db).await;
        cfg.backend = "s3".into();
        cfg.s3.endpoint = "https://s3.example.com".into();
        cfg.s3.bucket = "notes".into();
        cfg.s3.access_key = "AKIAEXAMPLE".into();
        cfg.s3.secret_key = Some("s3-secret".into());
        cfg.s3.path_style = true;
        save_config(&device.db, &cfg).await.expect("save");
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let s3 = Storage::S3 {
            endpoint: "https://s3.example.com".into(),
            region: String::new(),
            bucket: "notes".into(),
            prefix: String::new(),
            access_key: "AKIAEXAMPLE".into(),
            secret_key: "s3-secret".into(),
            path_style: true,
        };
        assert_eq!(device.escrow_of(&first.words).await.sync.storage, s3);
        assert!(!crate::overwritten::refresh(&env.sources, env.store, env.boxed, false).await.expect("same"));

        // The vault moved: the settings of sync name another storage, and
        // the escrow is written again with it. A secret the form did not
        // send (`None` keeps the stored one) is the stored one.
        let mut moved = load_config(&device.db).await;
        moved.backend = "webdav".into();
        moved.webdav.url = "https://dav.example.com/veydan".into();
        moved.webdav.username = "anna".into();
        moved.webdav.password = Some("dav-secret".into());
        save_config(&device.db, &moved).await.expect("save");
        moved.webdav.password = None;
        save_config(&device.db, &moved).await.expect("save");
        assert!(crate::overwritten::refresh(&env.sources, env.store, env.boxed, false).await.expect("moved"));
        let webdav = Storage::WebDav {
            url: "https://dav.example.com/veydan".into(),
            username: "anna".into(),
            password: "dav-secret".into(),
        };
        assert_eq!(device.escrow_of(&first.words).await.sync.storage, webdav);

        // The settings a restored device takes are the ones the escrow carries.
        let mut restored = veydan_sync_host::SyncConfig::default();
        escrow::apply_storage(&mut restored, &s3);
        assert_eq!(restored.backend, "s3");
        assert_eq!(restored.s3.secret_key.as_deref(), Some("s3-secret"));
        assert!(restored.s3.has_secret_key && restored.s3.path_style);
        escrow::apply_storage(&mut restored, &webdav);
        assert_eq!(restored.backend, "webdav");
        assert_eq!(restored.webdav.password.as_deref(), Some("dav-secret"));
        escrow::apply_storage(&mut restored, &Storage::Cloud);
        assert_eq!(restored.backend, veydan_sync_host::config::CLOUD_BACKEND);
        escrow::apply_storage(&mut restored, &Storage::Folder { path: "/sync".into() });
        assert_eq!((restored.backend.as_str(), restored.folder_path.as_str()), ("folder", "/sync"));
    }

    /// A device with an empty box whose server says the recovery is
    /// configured: the key was issued elsewhere, and issuing here is refused
    /// until the owner says so (KA1-02). The lock row cannot tell (`set`
    /// issues words of version 2 everywhere). After the detour the old key
    /// is not revoked: its escrow stays and the old words still open it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_without_the_box_does_not_issue_a_second_key_by_accident() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        assert!(!issued_elsewhere(&env, false).await.expect("fresh"), "the lock row of version 2 proves nothing");
        let first = first_setup(&env, PIN, false).await.expect("first");
        assert!(!issued_elsewhere(&env, true).await.expect("here"), "the state is in the box");

        // The same lock row on a device with an empty box.
        let empty = MemoryBox::default();
        let other = Env {
            sources: device.sources(),
            store: &device.store,
            boxed: &empty,
            shares: &shares,
        };
        refuse_elsewhere(&other, false).await.expect("a server that knows nothing refuses nothing");
        assert_eq!(
            refuse_elsewhere(&other, true).await.err().map(|e| e.code).as_deref(),
            Some(words::ISSUED_ELSEWHERE)
        );

        // «Выпустить заново»: the owner's word; the old key is not revoked.
        let again = reissue(&other, PIN, false).await.expect("issued anew");
        assert_eq!(again.generation, 1);
        assert!(device.objects().len() == 2, "the escrow of the first key stays until it is deleted");
        let old = device.escrow_of(&first.words).await;
        assert_eq!(old.nsec, NSEC, "the old words still open the old escrow");
        device.db.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_first_issue_and_a_reissue_leave_one_escrow_and_one_key_in_force() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        // The words the lock issued at `set` are unknown to the cloud: a new key.
        let first = first_setup(&env, PIN, false).await.expect("first");
        assert_eq!(first.generation, 1);
        assert_eq!(first.words.split(' ').count(), 12);
        device.lock.recovery_check(&first.words).await.expect("the new words open the lock");
        assert_eq!(device.objects().len(), 1);
        assert!(crate::vault::owed_lifts(&device.db).await.is_empty(), "the first words lift nothing");
        let state = escrow::load_state(&device.boxed).await.expect("state").expect("written");
        assert_eq!(device.objects(), vec![state.address.clone()]);
        assert_eq!(state.sealed_sha256.as_deref().map(str::len), Some(64));
        assert_eq!(
            first_setup(&env, PIN, false).await.err().map(|e| e.code).as_deref(),
            Some(words::ALREADY_SET_UP)
        );
        // The escrow carries the key of the lock: it opens with the words.
        let opened = device.escrow_of(&first.words).await;
        let (key, vault_id) = device.lock.require_open().expect("open");
        assert_eq!(opened.lock.as_ref().map(|l| l.vault_id.as_str()), Some(vault_id.as_str()));
        assert_eq!(opened.lock.as_ref().map(|l| l.vault_key), Some(*key.to_bytes()));
        assert_eq!(opened.nsec, NSEC);
        assert_eq!(opened.sync.vmk, [0x77; 32]);
        // Neither the words nor the key in the box show in a debug print.
        let pending = Pending {
            rk_hex: Zeroizing::new("00".repeat(16)),
            generation: 1,
            address: "a".into(),
            fingerprint: "f".into(),
            base_fingerprint: None,
            sealed_sha256: "s".into(),
            written_at: 1,
            started_at: 1,
            committed: false,
            pq_generation: 0,
            pq_withheld: None,
            stage: Default::default(),
            for_shares: false,
            wrap: None,
            stuck: None,
            no_room: false,
            anyway: false,
            kept: None,
            anchored: false,
            replacing: None,
            replaced: false,
            swept: false,
            stuck_since: None,
            people_since: None,
            people_last: None,
            over: None,
        };
        assert!(!format!("{pending:?}").contains("0000"));
        assert!(!format!("{first:?}").contains(first.words.split(' ').next().unwrap_or("?")));

        // A wrong secret of the lock issues nothing.
        let refused = reissue(&env, "0000", false).await.expect_err("refused");
        assert_eq!(refused.code, code::WRONG_PASSWORD);
        assert_eq!(device.objects(), vec![state.address.clone()]);

        // The refused one took generation 2 before it was refused (round 8
        // of the review, 1: taken and written down at once): never used.
        let second = reissue(&env, PIN, false).await.expect("reissue");
        assert_eq!(second.generation, 3);
        assert_ne!(second.words, first.words);
        device.lock.recovery_check(&second.words).await.expect("the new words");
        assert_eq!(
            device.lock.recovery_check(&first.words).await.unwrap_err(),
            veydan_lock::Error::RecoveryInvalid
        );
        let after = escrow::load_state(&device.boxed).await.expect("state").expect("written");
        assert_ne!(after.address, state.address);
        assert_eq!(device.objects(), vec![after.address.clone()], "the old escrow is gone");
        // The device that issued the words owes the origin of its vault
        // the lift of the words before, for good: a build that wrote its
        // escrow under those does not know the new ones.
        let owed: Vec<(String, u32)> = crate::vault::owed_lifts(&device.db).await.into_iter().collect();
        assert_eq!(owed, vec![(state.address.clone(), veydan_sync::origin::ESCROW_OVER_FOR_GOOD)]);
        assert_eq!(*shares.delivered.lock().expect("delivered"), vec![1, 3]);
        assert_eq!(*shares.revoked.lock().expect("revoked"), vec![1]);
        assert_eq!(escrow::load_generation(&device.boxed).await.expect("generation"), 3);
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        device.db.close().await;
    }

    /// A failure at step 5 undoes step 4 and leaves the old key in force;
    /// a reissue found under way before step 6 is rolled back at the start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failure_before_step_6_changes_nothing() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let before = escrow::load_state(&device.boxed).await.expect("state").expect("written");

        *shares.fail.lock().expect("fail") = true;
        let failed = reissue(&env, PIN, false).await.expect_err("fails");
        assert_eq!(failed.code, "transport");
        device.lock.recovery_check(&first.words).await.expect("the old words still open");
        assert_eq!(device.objects(), vec![before.address.clone()]);
        assert_eq!(escrow::load_generation(&device.boxed).await.expect("generation"), 1);
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert_eq!(*shares.revoked.lock().expect("revoked"), vec![2]);

        // A reissue interrupted between step 4 and 6: rolled back at the start.
        let orphan = "ab".repeat(32);
        device
            .vstore
            .objects
            .lock()
            .expect("objects")
            .insert(orphan.clone(), b"\x01new".to_vec());
        save_pending(
            &device.boxed,
            &Pending {
                rk_hex: Zeroizing::new("00".repeat(16)),
                generation: 2,
                address: orphan,
                fingerprint: "f".into(),
                base_fingerprint: None,
                sealed_sha256: "s".into(),
                written_at: 1,
                started_at: 1,
                committed: false,
                pq_generation: 0,
                pq_withheld: None,
                stage: Default::default(),
                for_shares: false,
                wrap: None,
                stuck: None,
                no_room: false,
                anyway: false,
                kept: None,
                anchored: false,
                replacing: None,
                replaced: false,
                swept: false,
                stuck_since: None,
                people_since: None,
                people_last: None,
                over: None,
            },
        )
        .await
        .expect("pending");
        assert_eq!(
            reissue(&env, PIN, false).await.err().map(|e| e.code).as_deref(),
            Some(words::REISSUE_PENDING)
        );
        assert!(resume(&env).await.expect("resume"));
        assert!(!resume(&env).await.expect("resume"));
        assert_eq!(device.objects(), vec![before.address]);
        device.lock.recovery_check(&first.words).await.expect("the old words");
        device.db.close().await;
    }

    /// Step 4 refused by vstore (no account of the identity: 403): the
    /// reissue fails, nothing is written, the old key stays in force.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_put_vstore_refuses_undoes_the_reissue() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let before = escrow::load_state(&device.boxed).await.expect("state").expect("written");

        *device.vstore.refuse_put.lock().expect("refuse_put") = true;
        let failed = reissue(&env, PIN, false).await.expect_err("refused");
        assert_eq!(failed.code, "no_account");
        assert_eq!(device.objects(), vec![before.address.clone()]);
        device.lock.recovery_check(&first.words).await.expect("the old words");
        assert_eq!(escrow::load_generation(&device.boxed).await.expect("generation"), 1);
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert_eq!(*shares.delivered.lock().expect("delivered"), vec![1]);
        // Words that were never handed out have no share to revoke.
        assert!(shares.revoked.lock().expect("revoked").is_empty());
        assert!(load_retired(&device.boxed).await.expect("retired").is_empty());
        device.db.close().await;
    }

    /// Step 6 refused: the key row changed between the wrap and its write
    /// (a reset by another path of the app while the shares were
    /// delivered). The wrap is of no use — the secret is asked again
    /// (`reissue_secret_needed`) — and the call that is all or nothing
    /// gives the words up: the new escrow goes, the generation stays.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_key_row_that_changed_before_step_6_undoes_the_reissue() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        first_setup(&env, PIN, false).await.expect("first");
        let before = escrow::load_state(&device.boxed).await.expect("state").expect("written");

        *shares.reset_lock.lock().expect("reset") = Some((Lock::new(device.db.clone()), device.db.clone()));
        let failed = reissue(&env, PIN, false).await.expect_err("refused");
        assert_eq!(failed.code, words::REISSUE_SECRET_NEEDED);
        assert_eq!(device.objects(), vec![before.address.clone()]);
        assert_eq!(escrow::load_generation(&device.boxed).await.expect("generation"), 1);
        assert_eq!(
            escrow::load_state(&device.boxed).await.expect("state").expect("kept"),
            before
        );
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert_eq!(*shares.delivered.lock().expect("delivered"), vec![1, 2]);
        assert_eq!(*shares.revoked.lock().expect("revoked"), vec![2]);
        device.db.close().await;
    }

    /// After step 6 the new key is in force whatever the box does: the words
    /// come back, a start finishes the rest and never deletes the escrow
    /// that matches the wrap in the row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn after_step_6_the_words_come_back_and_the_start_finishes_the_reissue() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let before = escrow::load_state(&device.boxed).await.expect("state").expect("written");

        // The box refuses the key after the row took the wrap.
        *device.boxed.fail_put.lock().expect("fail") = Some(escrow::KEY_RK.to_string());
        let second = reissue(&env, PIN, false).await.expect("the words come back");
        assert_eq!(second.generation, 2);
        device.lock.recovery_check(&second.words).await.expect("the new words open the lock");
        assert_eq!(
            device.lock.recovery_check(&first.words).await.unwrap_err(),
            veydan_lock::Error::RecoveryInvalid
        );
        let pending = load_pending(&device.boxed).await.expect("pending").expect("kept");
        assert!(pending.committed);
        // Not finished yet: the box still holds the old key and both escrows stand.
        assert_eq!(
            escrow::load_rk(&device.boxed).await.expect("rk"),
            Some(RecoveryKey::from_words(&first.words).expect("rk"))
        );
        assert_eq!(device.objects().len(), 2);
        assert_eq!(
            reissue(&env, PIN, false).await.err().map(|e| e.code).as_deref(),
            Some(words::REISSUE_PENDING)
        );

        // The start finishes forward.
        assert!(resume(&env).await.expect("resume"));
        assert_eq!(
            escrow::load_rk(&device.boxed).await.expect("rk"),
            Some(RecoveryKey::from_words(&second.words).expect("rk"))
        );
        assert_eq!(escrow::load_generation(&device.boxed).await.expect("generation"), 2);
        let after = escrow::load_state(&device.boxed).await.expect("state").expect("written");
        assert_eq!(after.address, pending.address);
        assert_ne!(after.address, before.address);
        assert_eq!(device.objects(), vec![after.address.clone()], "the old escrow is gone");
        assert_eq!(*shares.revoked.lock().expect("revoked"), vec![1]);
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        let opened = device.escrow_of(&second.words).await;
        assert_eq!(opened.generation, 2);

        // The mark itself not written: the row tells the start the key is in force.
        let mut unmarked = pending.clone();
        unmarked.committed = false;
        save_pending(&device.boxed, &unmarked).await.expect("pending");
        assert!(resume(&env).await.expect("resume"));
        assert_eq!(device.objects(), vec![after.address]);
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        device.db.close().await;
    }

    /// Step 7's delete refused by vstore: the old escrow stays retired in
    /// the box, the pass of the start and the day deletes it, and the old
    /// words read nothing after; the trusted people are told once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_delete_refused_after_step_6_is_made_again_until_the_old_words_open_nothing() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let before = escrow::load_state(&device.boxed).await.expect("state").expect("written");

        *device.vstore.fail_delete.lock().expect("fail") = true;
        let second = reissue(&env, PIN, false).await.expect("the words come back");
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        let retired = vec![Retired {
            address: before.address.clone(),
            generation: 1,
            revoked: true,
            deleted: false,
            given_up: false,
        }];
        assert_eq!(load_retired(&device.boxed).await.expect("retired"), retired);
        assert_eq!(device.escrow_of(&first.words).await.generation, 1, "the old escrow stands still");

        // The pass of the start: nothing under way, the delete refused again.
        assert!(!resume(&env).await.expect("resume"));
        assert_eq!(retire(&env).await.expect("retire"), 1);
        assert_eq!(load_retired(&device.boxed).await.expect("retired"), retired);

        // The daily pass, the host back: the old escrow goes, the box forgets it.
        *device.vstore.fail_delete.lock().expect("fail") = false;
        assert_eq!(retire(&env).await.expect("retire"), 0);
        assert!(device.boxed.values.lock().expect("values").get(KEY_RETIRED).is_none());
        let after = escrow::load_state(&device.boxed).await.expect("state").expect("written");
        assert_eq!(device.objects(), vec![after.address.clone()]);
        let rk = RecoveryKey::from_words(&first.words).expect("rk");
        let read = device.store.get(&rk.escrow_auth().expect("auth")).await;
        assert_eq!(read.err().map(|e| e.code).as_deref(), Some(words::NOT_FOUND));
        assert_eq!(device.escrow_of(&second.words).await.generation, 2);
        assert_eq!(*shares.revoked.lock().expect("revoked"), vec![1]);

        // A retired address with nothing there (`404`) is gone as well; the
        // escrow in force is never deleted, whatever the list says.
        save_retired(
            &device.boxed,
            &[
                Retired { address: "cd".repeat(32), generation: 1, revoked: true, deleted: false, given_up: false },
                Retired { address: after.address.clone(), generation: 2, revoked: true, deleted: false, given_up: false },
            ],
        )
        .await
        .expect("retired");
        assert_eq!(retire(&env).await.expect("retire"), 0);
        assert_eq!(device.objects(), vec![after.address]);
        assert!(load_retired(&device.boxed).await.expect("retired").is_empty());
        device.db.close().await;
    }

    /// The box erased by the deletion of the account: a new activation of
    /// the same npub issues a key anew, not `already_set_up`, and the
    /// reissue after it works as ever. The highest generation used stays
    /// (vcloud forgot its record with the account): the new key goes above
    /// every one this device dealt (round 9 of the review, 4).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn after_the_account_is_deleted_a_key_is_issued_anew() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        first_setup(&env, PIN, false).await.expect("first");
        *device.vstore.fail_delete.lock().expect("fail") = true;
        reissue(&env, PIN, false).await.expect("reissue");
        assert_eq!(load_retired(&device.boxed).await.expect("retired").len(), 1);
        *device.vstore.fail_delete.lock().expect("fail") = false;

        crate::delete::erase_box(&device.boxed).await.expect("erased");
        let values = device.boxed.values.lock().expect("values").clone();
        for key in crate::delete::RECOVERY_KEYS {
            assert!(!values.contains_key(key), "{key} is gone");
        }
        assert_eq!(escrow::load_top(&device.boxed).await, Ok(2), "the top stays");
        let again = first_setup(&env, PIN, false).await.expect("issued anew");
        assert_eq!(again.generation, 3);
        device.lock.recovery_check(&again.words).await.expect("the words open the lock");
        // The storage still holds the escrow of before the deletion that
        // this device no longer knows of, beside the one in force: new
        // words go there on the person's word to issue anew.
        let next = prepare_anyway(&env, PIN, false).await.expect("reissue");
        confirm(&env, &next.token, None).await.expect("confirmed");
        assert_eq!(next.generation, 4);
        assert_eq!(device.escrow_of(&next.words).await.generation, 4);
        let replaced = RecoveryKey::from_words(&again.words)
            .expect("rk")
            .escrow_auth()
            .expect("auth")
            .escrow_address();
        assert!(!device.objects().contains(&replaced), "the escrow of the first key is gone");
        assert!(load_retired(&device.boxed).await.expect("retired").is_empty());
        device.db.close().await;
    }

    /// Without a lock the escrow says `lock: null`, and no row is wrapped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_without_a_lock_issues_a_key_for_the_escrow_alone() {
        let device = Device::new(false).await;
        let env = device.env(&NoShares);
        let issued = first_setup(&env, "", false).await.expect("first");
        let opened = device.escrow_of(&issued.words).await;
        assert_eq!(opened.lock, None);
        assert!(!device.lock.status().await.has_recovery);
        device.db.close().await;
    }

    /// §14.5, decision Р3: the escrow under words whose shares are with
    /// other people still carries the key of the sync vault, and the vault
    /// is told so; under words nobody shares nothing is noted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_escrow_under_shared_words_tells_the_vault() {
        let device = Device::new(false).await;
        let env = device.env(&NoShares);
        first_setup(&env, "", false).await.expect("first");
        let sources = device.sources();
        let vault = escrow::sync_keys(&device.db).await.expect("keys").expect("bound").vault_id.clone();
        crate::overwritten::refresh(&sources, &device.store, &device.boxed, true).await.expect("refresh");
        assert!(crate::vault::exposed_of(&device.db, &vault).await.is_empty());

        let state = escrow::load_state(&device.boxed).await.expect("state").expect("written");
        escrow::mark_shares(&device.boxed, &state.address, true).await.expect("marked");
        crate::overwritten::refresh(&sources, &device.store, &device.boxed, false).await.expect("refresh");
        assert_eq!(
            crate::vault::exposed_of(&device.db, &vault).await,
            [crate::vault::exposed::ESCROW_SHARES]
        );
        // The status reads whether shares of the words in force are out:
        // out, then, once the words are issued anew with nobody to share
        // them, not (eleventh review, 2).
        assert_eq!(crate::vault::shares_out(&device.db).await, Some(true));
        // The new words are told only once the box holds them: a look woken
        // before would read the old words (thirteenth review, C). The box
        // refuses the key: the old words stay in force here until the
        // finish at the next start.
        *device.boxed.fail_put.lock().expect("fail") = Some(escrow::KEY_RK.to_string());
        reissue(&env, "", false).await.expect("reissue");
        assert_eq!(crate::vault::shares_out(&device.db).await, Some(true));
        *device.boxed.fail_put.lock().expect("fail") = None;
        assert!(resume(&env).await.expect("resume"));
        assert_eq!(crate::vault::shares_out(&device.db).await, Some(false));
        crate::overwritten::refresh(&sources, &device.store, &device.boxed, true).await.expect("refresh");
        assert_eq!(crate::vault::shares_out(&device.db).await, Some(false));
        device.db.close().await;
    }

    /// cloud-recovery.md 8.7, §14.5: shares of the words that all went
    /// hybrid with `set: "hybrid"` are out, yet nobody who recorded them
    /// can rebuild the key of the vault: the vault notes no way round its
    /// passphrase, and the status hears of no share that holds its remedy
    /// back (№12 of the review of 2026-12-12: it heard «out» and sent the
    /// person to new words, dealt to the same set, for good). Once a share
    /// came back classically, the next write notes both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hybrid_set_of_the_words_leaves_the_vault_unexposed() {
        let device = Device::new(false).await;
        let env = device.env(&NoShares);
        first_setup(&env, "", false).await.expect("first");
        let sources = device.sources();
        let vault = escrow::sync_keys(&device.db).await.expect("keys").expect("bound").vault_id.clone();
        let state = escrow::load_state(&device.boxed).await.expect("state").expect("written");
        escrow::mark_set_as(&device.boxed, &state.address, true, true).await.expect("set");
        escrow::mark_sent_hybrid(&device.boxed, &state.address).await.expect("sent");
        assert_eq!(escrow::shares_withhold(&device.boxed, &state.address).await, Ok(None));

        crate::overwritten::refresh(&sources, &device.store, &device.boxed, true).await.expect("refresh");
        assert_eq!(crate::vault::shares_out(&device.db).await, Some(false), "no share that may rebuild the words");
        assert!(crate::vault::exposed_of(&device.db, &vault).await.is_empty(), "no way round the passphrase");

        let answers = escrow::ClassicalAnswers { indexes: vec![1], k: 2 };
        escrow::mark_answered_classically(&device.boxed, &state.address, &answers).await.expect("answered");
        crate::overwritten::refresh(&sources, &device.store, &device.boxed, true).await.expect("refresh");
        assert_eq!(
            crate::vault::exposed_of(&device.db, &vault).await,
            [crate::vault::exposed::ESCROW_SHARES]
        );
        assert_eq!(crate::vault::shares_out(&device.db).await, Some(true));
        device.db.close().await;
    }

    /// №12 of the review of 2026-12-12: words issued anew on a device with
    /// trusted people set up go to the same set. The vault heard «shares
    /// out» after every such reissue, whatever the wraps, and its remedy
    /// stayed «issue the words anew» for good. Now: every trusted person
    /// with a key record — the new words leave hybrid, and the vault hears
    /// of no share that may rebuild them (it is made anew next, its key
    /// within reach of none of them); someone without one — classical
    /// again, and out (the screen leads through the four steps then); the
    /// set turned off — the words issued anew have no share out at all.
    /// Through the real reissue and the real escrow pass.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_issued_anew_for_a_hybrid_set_let_the_vault_be_made_anew() {
        let y = Device::with_pq().await;
        first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        y.people_set_up(2, 3).await;
        y.pq().hold(1, PQS);
        reset_of_a_mismatch(&y.db, &y.lock).await;
        assert!(y.refresh().await.expect("refresh"));
        assert_eq!(crate::vault::shares_out(&y.db).await, Some(true), "classical shares out");

        reissue(&y.env(&Formed(Ok(Some(false)))), PIN, false).await.expect("reissue");
        assert_eq!(crate::vault::shares_out(&y.db).await, Some(true), "dealt classically to the same set");
        y.refresh().await.expect("refresh");
        assert_eq!(crate::vault::shares_out(&y.db).await, Some(true));

        reissue(&y.env(&Formed(Ok(Some(true)))), PIN, false).await.expect("reissue");
        let address = y.state().await.address;
        assert!(escrow::shares_hybrid(&y.boxed, &address).await.expect("hybrid"));
        assert_eq!(crate::vault::shares_out(&y.db).await, Some(false), "every share hybrid: none holds the vault back");
        y.refresh().await.expect("refresh");
        assert_eq!(crate::vault::shares_out(&y.db).await, Some(false), "and the escrow pass says the same");

        // The owner's four steps, for a set with someone without a key
        // record: turned off, the words issued anew go to nobody.
        reissue(&y.env(&Formed(Ok(Some(false)))), PIN, false).await.expect("reissue");
        assert_eq!(crate::vault::shares_out(&y.db).await, Some(true));
        y.people_turned_off().await;
        reissue(&y.env(&NoShares), PIN, false).await.expect("reissue");
        assert_eq!(crate::vault::shares_out(&y.db).await, Some(false));
        y.refresh().await.expect("refresh");
        assert_eq!(crate::vault::shares_out(&y.db).await, Some(false));
        y.db.close().await;
    }

    /// §4: a change of the lock after the issue — a reset, a new key —
    /// writes the escrow again under the same words, with the key in use;
    /// nothing changed, nothing is written; the daily check writes again
    /// what another device overwrote.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_changed_lock_writes_the_escrow_again() {
        // The messenger answers that the account has no post-quantum
        // secret: what the key does not open is written over (§4).
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        let sources = device.sources();
        assert!(!crate::overwritten::refresh(&sources, &device.store, &device.boxed, false)
            .await
            .expect("refresh"));

        reset_of_a_mismatch(&device.db, &device.lock).await;
        let (key, vault_id) = device.lock.require_open().expect("open");
        assert!(crate::overwritten::refresh(&sources, &device.store, &device.boxed, false)
            .await
            .expect("refresh"));
        let opened = device.escrow_of(&issued.words).await;
        assert_eq!(opened.lock.as_ref().map(|l| l.vault_id.as_str()), Some(vault_id.as_str()));
        assert_eq!(opened.lock.as_ref().map(|l| l.vault_key), Some(*key.to_bytes()));
        assert_eq!(device.objects().len(), 1);

        assert!(!crate::overwritten::check(&sources, &device.store, &device.boxed)
            .await
            .expect("check"));
        let state = escrow::load_state(&device.boxed).await.expect("state").expect("written");
        device
            .vstore
            .objects
            .lock()
            .expect("objects")
            .insert(state.address.clone(), b"\x01stale".to_vec());
        assert!(crate::overwritten::check(&sources, &device.store, &device.boxed)
            .await
            .expect("check"));
        let opened = device.escrow_of(&issued.words).await;
        assert_eq!(opened.lock.as_ref().map(|l| l.vault_key), Some(*key.to_bytes()));

        // Without a key in the box nothing is written.
        device.boxed.values.lock().expect("values").remove(escrow::KEY_RK);
        assert!(!crate::overwritten::refresh(&sources, &device.store, &device.boxed, true)
            .await
            .expect("refresh"));
        device.db.close().await;
    }

    // ── The post-quantum secret of the account (task 2д-2) ──────────────

    const PQS: [u8; 32] = [0x51; 32];
    const PQS_NEXT: [u8; 32] = [0x52; 32];

    impl Device {
        /// The escrow at the address of `words` as it lies in vstore: its
        /// version, and what it opens to.
        async fn plain_of(&self, words: &str) -> (u8, escrow::Plain) {
            let rk = RecoveryKey::from_words(words).expect("rk");
            let bytes = self
                .store
                .get(&rk.escrow_auth().expect("auth"))
                .await
                .expect("get");
            let version = veydan_recovery::escrow::Header::parse_any(&bytes).expect("header").0.version;
            (version, escrow::open_any(&rk, bytes).await.expect("open"))
        }

        async fn state(&self) -> EscrowState {
            escrow::load_state(&self.boxed).await.expect("state").expect("written")
        }

        async fn refresh(&self) -> Result<bool, CloudError> {
            crate::overwritten::refresh(&self.sources(), &self.store, &self.boxed, false).await
        }
    }

    fn carried(plain: &escrow::Plain) -> Option<(u32, [u8; 32])> {
        plain.pq.as_ref().map(|pq| (pq.generation(), *pq.secret()))
    }

    /// Flow D. An account without the secret has the escrow it always had,
    /// version 1; once the device holds the secret the escrow is written
    /// again as version 2 with it, and again when the secret is made anew;
    /// the same fields are not written twice; the messenger is told what
    /// the escrow carries.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_escrow_carries_the_secret_once_the_device_holds_it() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (1, None), "no secret, the escrow of before");
        assert_eq!(device.state().await.pq_generation, 0);
        assert_eq!(device.pq().last_note(), Some((0, None)));

        device.pq().hold(1, PQS);
        assert!(device.refresh().await.expect("refresh"), "the secret is a changed field");
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, Some((1, PQS))));
        assert_eq!(plain.base.nsec, NSEC);
        let state = device.state().await;
        assert_eq!((state.pq_generation, state.pq_withheld.clone()), (1, None));
        assert_eq!(device.pq().last_note(), Some((1, None)));
        assert!(!device.refresh().await.expect("refresh"), "nothing changed, nothing written");
        // An app from before version 2 does not read it: the one reader
        // of version 1 refuses the object.
        let rk = RecoveryKey::from_words(&issued.words).expect("rk");
        let bytes = device.store.get(&rk.escrow_auth().expect("auth")).await.expect("get");
        assert!(veydan_recovery::escrow::open(&rk, &bytes).is_err());

        // The secret made anew: the escrow follows.
        device.pq().hold(2, PQS_NEXT);
        assert!(device.refresh().await.expect("refresh"));
        assert_eq!(carried(&device.plain_of(&issued.words).await.1), Some((2, PQS_NEXT)));
        assert_eq!(device.pq().last_note(), Some((2, None)));

        // New words, issued while the device holds the secret: with it.
        let next = reissue(&env, PIN, false).await.expect("reissue");
        let (version, plain) = device.plain_of(&next.words).await;
        assert_eq!((version, carried(&plain)), (2, Some((2, PQS_NEXT))));
        assert_eq!(device.state().await.pq_generation, 2);
        device.db.close().await;
    }

    /// Round 2 of pq/enable, 4, and round 3, 4. A secret the account has
    /// not settled on — the record of this device has not come back from
    /// the relays — goes into no escrow: two devices may have made a
    /// secret each, and the one that yields would leave the wrong secret
    /// under the words. Every other field is written all the same (the
    /// record may never come back, and the lock of an escrow that waited
    /// for it would be the lock of before for good): a changed lock
    /// writes the escrow again without the secret, with no read of it,
    /// and new words are issued, without the secret too. Once the record
    /// is back the secret follows.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_secret_whose_record_has_not_come_back_goes_into_no_escrow_and_the_other_fields_do() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        device.pq().hold(1, PQS);
        *device.pq().unsettled.lock().expect("unsettled") = true;
        assert!(!device.refresh().await.expect("refresh"), "no field changed: nothing is written");
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (1, None), "the escrow of before");

        // The lock changes while the record is still on its way.
        let gets = device.vstore.count("GET");
        reset_of_a_mismatch(&device.db, &device.lock).await;
        let (key, _) = device.lock.require_open().expect("open");
        assert!(device.refresh().await.expect("refresh"), "the changed lock is written");
        assert_eq!(device.vstore.count("GET"), gets, "an escrow known to carry no secret is not read for it");
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (1, None), "still without the secret");
        assert_eq!(plain.base.lock.as_ref().map(|l| l.vault_key), Some(*key.to_bytes()), "with the lock of now");
        assert!(!device.refresh().await.expect("refresh"), "written once");

        // New words: issued, and without the secret as well.
        let next = reissue(&env, PIN, false).await.expect("new words are issued all the same");
        let (version, plain) = device.plain_of(&next.words).await;
        assert_eq!((version, carried(&plain)), (1, None));

        *device.pq().unsettled.lock().expect("unsettled") = false;
        assert!(device.refresh().await.expect("refresh"), "the record came back");
        assert_eq!(carried(&device.plain_of(&next.words).await.1), Some((1, PQS)));
        device.db.close().await;
    }

    /// Round 4 of pq/enable, D3. The secret is read, and then the device
    /// is asked whether the account settled on it: between the two a copy
    /// of the account may bring another secret, which takes the place of
    /// the one read and is settled from its first moment. The answer is
    /// asked of the very secret that was read (by the mark of its key),
    /// so the one that was replaced goes into no escrow, not even once:
    /// nothing is written this pass, and the next one writes the secret
    /// that stands.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_secret_replaced_between_its_read_and_the_question_about_it_goes_into_no_escrow() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        assert_eq!(
            carried(&device.plain_of(&issued.words).await.1),
            None,
            "words of before the secret"
        );

        // This device made a secret the account has not settled on, and
        // so did another device. The pass asks once for its draft, and is
        // told «not settled»; the secret of the other device is brought
        // while it stands between the two questions of its write.
        device.pq().hold(1, PQS);
        *device.pq().unsettled.lock().expect("unsettled") = true;
        *device.pq().replaced_by.lock().expect("replaced") = Some((1, 1, PQS_NEXT));
        let puts = device.vstore.count("PUT");
        assert!(
            !device.refresh().await.expect("refresh"),
            "nothing is written of a secret that is no longer held"
        );
        assert!(
            device.pq().replaced_by.lock().expect("replaced").is_none(),
            "the other secret did take its place"
        );
        assert_eq!(
            device.vstore.count("PUT"),
            puts,
            "no escrow was written this pass"
        );
        assert_eq!(
            carried(&device.plain_of(&issued.words).await.1),
            None,
            "the replaced secret is under no words"
        );

        assert!(
            device.refresh().await.expect("refresh"),
            "the secret that stands is written by the next pass"
        );
        assert_eq!(
            carried(&device.plain_of(&issued.words).await.1),
            Some((1, PQS_NEXT))
        );
        assert_eq!(device.state().await.pq_generation, 1);
        device.db.close().await;
    }

    /// Round 3 of pq/enable, 4. The escrow carries the secret the account
    /// settled on, and this device made the secret anew: until the record
    /// of the new one comes back the escrow keeps the secret it carries,
    /// through a change of the other fields too. That secret is read from
    /// the escrow once for the changed field (each read is a card on the
    /// devices of the owner), never for a pass that changes nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_escrow_keeps_the_secret_it_carries_while_the_next_one_has_not_settled() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        device.pq().hold(1, PQS);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        assert_eq!(carried(&device.plain_of(&issued.words).await.1), Some((1, PQS)));

        device.pq().hold(2, PQS_NEXT);
        *device.pq().unsettled.lock().expect("unsettled") = true;
        let gets = device.vstore.count("GET");
        assert!(!device.refresh().await.expect("refresh"), "no field changed");
        assert_eq!(device.vstore.count("GET"), gets, "and nothing was read");

        reset_of_a_mismatch(&device.db, &device.lock).await;
        let (key, _) = device.lock.require_open().expect("open");
        assert!(device.refresh().await.expect("refresh"), "the changed lock is written");
        assert_eq!(device.vstore.count("GET"), gets + 1, "the secret that stays was read once");
        assert!(!device.refresh().await.expect("refresh"));
        assert_eq!(device.vstore.count("GET"), gets + 1, "and not again");
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, Some((1, PQS))), "the secret of before stays");
        assert_eq!(plain.base.lock.as_ref().map(|l| l.vault_key), Some(*key.to_bytes()), "with the lock of now");
        assert_eq!(device.state().await.pq_generation, 1);
        // What the vault is told the escrow carries is that secret, by
        // its key: no copy of the one this device holds now.
        let mark = |secret: &[u8; 32]| Some(crate::escrow::testing::FakePq::mark_of(secret));
        let noted = || async { crate::vault::escrow_secret_noted(&device.db).await.map(|(_, generation, mark)| (generation, mark)) };
        assert_eq!(noted().await, Some((1, mark(&PQS))));

        *device.pq().unsettled.lock().expect("unsettled") = false;
        assert!(device.refresh().await.expect("refresh"), "the record came back");
        assert_eq!(carried(&device.plain_of(&issued.words).await.1), Some((2, PQS_NEXT)));
        assert_eq!(noted().await, Some((2, mark(&PQS_NEXT))));
        device.db.close().await;
    }

    /// Round 3 of pq/enable, 4. Words whose shares would leave hybrid
    /// carry the secret from the first byte of their escrow: they wait for
    /// the record of this device (words made classical for a moment would
    /// stay classical for good), and nothing is made before the refusal.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_whose_shares_would_leave_hybrid_wait_for_the_record_of_the_secret() {
        let y = Device::with_pq().await;
        first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        y.people_set_up(2, 3).await;
        y.pq().hold(1, PQS);
        *y.pq().unsettled.lock().expect("unsettled") = true;
        let before = asked(&y);
        let refused = reissue(&y.env(&Formed(Ok(Some(true)))), PIN, false).await;
        assert_eq!(word_of(refused).as_deref(), Some(pq_code::UNSETTLED));
        assert_eq!(asked(&y).2, before.2, "nothing was written");

        *y.pq().unsettled.lock().expect("unsettled") = false;
        let hybrid = reissue(&y.env(&Formed(Ok(Some(true)))), PIN, false).await.expect("reissue");
        assert_eq!(carried(&y.plain_of(&hybrid.words).await.1), Some((1, PQS)));
        y.db.close().await;
    }

    /// Round 4 of pq/enable, A. The words in force carry the secret the
    /// account settled on, and this device holds one the account has not
    /// settled on (it made its secret anew, and the record has not come
    /// back). New words would carry no secret, and their confirmation
    /// deletes the escrow of the words in force: the only copy of the
    /// secret outside the devices. So the escrow in force is read once
    /// and the new words carry its secret as it stands; no pass and no
    /// confirmation writes them again without it — they wait
    /// (`pq_unsettled`) and the words in force stand — and once the
    /// record is back the confirmation ends, with the secret of this
    /// device.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn new_words_made_while_the_secret_has_not_settled_keep_the_secret_of_the_words_in_force()
    {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        device.pq().hold(1, PQS);
        let first = first_setup(&env, PIN, false).await.expect("first");
        assert_eq!(
            carried(&device.plain_of(&first.words).await.1),
            Some((1, PQS))
        );
        device.pq().hold(2, PQS_NEXT);
        *device.pq().unsettled.lock().expect("unsettled") = true;

        // In one step: the confirmation cannot end, the words are given
        // up, and the escrow in force stands with its secret.
        let refused = reissue(&env, PIN, false).await;
        assert_eq!(word_of(refused).as_deref(), Some(pq_code::UNSETTLED));
        assert_eq!(
            device.objects().len(),
            1,
            "the words that were not confirmed are given up"
        );
        assert_eq!(
            carried(&device.plain_of(&first.words).await.1),
            Some((1, PQS))
        );

        // In two steps: the words carry the secret of the escrow in force.
        let gets = device.vstore.count("GET");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        assert_eq!(
            device.vstore.count("GET"),
            gets + 1,
            "the escrow in force was read once"
        );
        assert_eq!(
            carried(&device.plain_of(&shown.words).await.1),
            Some((1, PQS)),
            "as it stands, under its generation"
        );
        assert_eq!(waiting(&device).await.pq_generation, 1);

        // The hourly pass writes nothing in their place.
        let puts = device.vstore.count("PUT");
        assert_eq!(
            word_of(tend(&env).await).as_deref(),
            Some(pq_code::UNSETTLED)
        );
        assert_eq!(device.vstore.count("PUT"), puts);
        // Nor does a confirmation, which deletes nothing either.
        assert_eq!(
            word_of(confirm(&env, &shown.token, None).await).as_deref(),
            Some(pq_code::UNSETTLED)
        );
        assert_eq!(device.vstore.count("PUT"), puts);
        assert_eq!(
            carried(&device.plain_of(&shown.words).await.1),
            Some((1, PQS))
        );
        assert_eq!(
            carried(&device.plain_of(&first.words).await.1),
            Some((1, PQS)),
            "the words in force stand"
        );
        assert!(opens_the_lock(&device, &first.words).await);

        *device.pq().unsettled.lock().expect("unsettled") = false;
        confirm(&env, &shown.token, None)
            .await
            .expect("the record came back: confirmed");
        assert_eq!(
            carried(&device.plain_of(&shown.words).await.1),
            Some((2, PQS_NEXT))
        );
        assert!(
            !opens_an_escrow(&device, &first.words).await,
            "the old escrow goes only now"
        );
        device.db.close().await;
    }

    /// Round 5 of pq/enable, R5-5. What the escrow in force carries is
    /// told by the escrow, not by what this device remembers of it.
    /// Another device of the account, with the same words, put the
    /// secret the account settled on into the escrow in force since
    /// this device last looked: here the state still says «no secret».
    /// This device made a secret of its own at the same moment, and the
    /// account has not settled on it. New words would carry none, and —
    /// words without a secret are confirmed while unsettled — their
    /// confirmation would delete the escrow in force with the only copy
    /// of the secret under words. The escrow in force is read, the new
    /// words carry its secret as it stands, and nothing is deleted
    /// until the account settled.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn new_words_made_while_unsettled_keep_a_secret_another_device_put_under_the_words_in_force(
    ) {
        // Y made the words, before the account had a secret; X has them
        // too, restored from the escrow as it was then.
        let y = Device::with_pq().await;
        let first = first_setup(&y.env(&NoShares), PIN, false)
            .await
            .expect("first");
        let x = y.beside(true).await;
        x.restored(&first.words).await;
        let env = x.env(&NoShares);
        // Y makes the secret of the account and puts it into the escrow.
        y.pq().hold(1, PQS);
        assert!(y.refresh().await.expect("refresh"));
        assert_eq!(carried(&x.plain_of(&first.words).await.1), Some((1, PQS)));
        assert_eq!(
            x.state().await.pq_generation,
            0,
            "this device has not looked since: it knows of no secret there"
        );
        // X made one of its own at the same moment, which the account
        // has not settled on; its messenger does not take the one of the
        // escrow in its place.
        x.pq().hold(1, PQS_NEXT);
        *x.pq().unsettled.lock().expect("unsettled") = true;
        *x.pq().refuse.lock().expect("refuse") = Some(pq_code::YIELDS.into());

        let gets = x.vstore.count("GET");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        assert_eq!(
            x.vstore.count("GET"),
            gets + 2,
            "an escrow written elsewhere is read by the look before the reissue and by the one for the new words"
        );
        assert_eq!(
            carried(&x.plain_of(&shown.words).await.1),
            Some((1, PQS)),
            "the new words carry the secret of the escrow in force"
        );
        assert_eq!(waiting(&x).await.pq_generation, 1);
        // Their confirmation waits for the account to settle, and
        // deletes nothing.
        assert_eq!(
            word_of(confirm(&env, &shown.token, None).await).as_deref(),
            Some(pq_code::UNSETTLED)
        );
        assert_eq!(
            carried(&x.plain_of(&first.words).await.1),
            Some((1, PQS)),
            "the words in force stand, with the secret"
        );
        assert_eq!(x.objects().len(), 2);
        for device in [x, y] {
            device.db.close().await;
        }
    }

    /// Round 6 of pq/enable, R6-5 (of R5-5). The escrow in force is the
    /// very object this device wrote, and it carries no secret: the state
    /// says so, one `HEAD` tells that it still stands, and nothing is
    /// read for the new words — which carry none either while the
    /// account has not settled on the secret of this device.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn new_words_made_while_unsettled_read_no_escrow_that_stands_as_written_without_a_secret()
    {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        assert_eq!(device.state().await.pq_generation, 0);
        device.pq().hold(1, PQS);
        *device.pq().unsettled.lock().expect("unsettled") = true;

        let gets = device.vstore.count("GET");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        assert_eq!(
            device.vstore.count("GET"),
            gets,
            "the object the state describes is not read again"
        );
        assert_eq!(carried(&device.plain_of(&shown.words).await.1), None);
        assert_eq!(carried(&device.plain_of(&first.words).await.1), None);
        device.db.close().await;
    }

    /// Round 6 of pq/enable, R6-5 (of R5-5). This device has the words
    /// and keeps no state of their escrow at all — it never looked at
    /// it. Another device of the account put the secret there. New words
    /// made here while the account has not settled on the secret of this
    /// device carry the secret of the escrow in force: what it carries is
    /// told by the escrow, and a device that remembers nothing of it
    /// reads it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn new_words_made_while_unsettled_by_a_device_that_keeps_no_state_carry_the_secret_in_force(
    ) {
        let y = Device::with_pq().await;
        y.pq().hold(1, PQS);
        let first = first_setup(&y.env(&NoShares), PIN, false)
            .await
            .expect("first");
        assert_eq!(carried(&y.plain_of(&first.words).await.1), Some((1, PQS)));
        // X has the key of the words, and no state of their escrow.
        let x = y.beside(true).await;
        let rk = RecoveryKey::from_words(&first.words).expect("rk");
        escrow::save_rk(&x.boxed, &rk, 1).await.expect("rk");
        assert!(escrow::load_state(&x.boxed).await.expect("state").is_none());
        let env = x.env(&NoShares);
        x.pq().hold(1, PQS_NEXT);
        *x.pq().unsettled.lock().expect("unsettled") = true;
        *x.pq().refuse.lock().expect("refuse") = Some(pq_code::YIELDS.into());

        let shown = prepare(&env, PIN, false).await.expect("prepared");
        assert_eq!(
            carried(&x.plain_of(&shown.words).await.1),
            Some((1, PQS)),
            "the new words carry the secret of the escrow in force"
        );
        assert_eq!(
            word_of(confirm(&env, &shown.token, None).await).as_deref(),
            Some(pq_code::UNSETTLED)
        );
        assert_eq!(
            carried(&x.plain_of(&first.words).await.1),
            Some((1, PQS)),
            "the words in force stand, with the secret"
        );
        for device in [x, y] {
            device.db.close().await;
        }
    }

    /// Round 6 of pq/enable, R6-5 (of R5-5). The escrow in force carries
    /// a secret, and what comes for it is not the object its `ETag`
    /// names — damaged on its way, or cut. It is not taken for an escrow
    /// without a secret: the words are refused with the error of the
    /// network, nothing is written, and they are made once it reads.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_words_are_made_while_unsettled_over_a_body_that_is_not_the_object_its_etag_names() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        device.pq().hold(1, PQS);
        let first = first_setup(&env, PIN, false).await.expect("first");
        device.pq().hold(2, PQS_NEXT);
        *device.pq().unsettled.lock().expect("unsettled") = true;

        *device.vstore.mangle_get.lock().expect("mangle") = true;
        let puts = device.vstore.count("PUT");
        assert_eq!(
            word_of(prepare(&env, PIN, false).await).as_deref(),
            Some(code::TRANSPORT)
        );
        assert_eq!(device.vstore.count("PUT"), puts, "nothing was written");
        assert!(
            load_pending(&device.boxed)
                .await
                .expect("pending")
                .is_none(),
            "and no words wait"
        );
        *device.vstore.mangle_get.lock().expect("mangle") = false;

        let shown = prepare(&env, PIN, false).await.expect("it reads: prepared");
        assert_eq!(
            carried(&device.plain_of(&shown.words).await.1),
            Some((1, PQS))
        );
        assert_eq!(
            carried(&device.plain_of(&first.words).await.1),
            Some((1, PQS)),
            "the words in force stand"
        );
        device.db.close().await;
    }

    /// Round 4 of pq/enable, A. The escrow in force carries a secret and
    /// cannot be read now: no words are made that would cost it, and
    /// nothing is written.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_words_are_made_while_unsettled_over_a_secret_that_cannot_be_read() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        device.pq().hold(1, PQS);
        first_setup(&env, PIN, false).await.expect("first");
        let address = device.state().await.address;
        device.pq().hold(2, PQS_NEXT);
        *device.pq().unsettled.lock().expect("unsettled") = true;
        let sealed = device
            .vstore
            .objects
            .lock()
            .expect("objects")
            .remove(&address)
            .expect("the escrow in force");
        let puts = device.vstore.count("PUT");
        assert_eq!(
            word_of(prepare(&env, PIN, false).await).as_deref(),
            Some(pq_code::UNSETTLED)
        );
        assert_eq!(device.vstore.count("PUT"), puts, "nothing was written");
        assert!(
            load_pending(&device.boxed)
                .await
                .expect("pending")
                .is_none(),
            "and no words wait"
        );

        device
            .vstore
            .objects
            .lock()
            .expect("objects")
            .insert(address, sealed);
        let shown = prepare(&env, PIN, false)
            .await
            .expect("it stands again: prepared");
        assert_eq!(
            carried(&device.plain_of(&shown.words).await.1),
            Some((1, PQS))
        );
        device.db.close().await;
    }

    /// Round 6 of pq/enable, R6-3. The escrow in force carries a secret,
    /// and the read of it fails now — the storage of the host is away, or
    /// the host says «later». The words are refused as before, and nothing
    /// is written; the refusal is the error of that read with its own
    /// code. Under `pq_unsettled` it said that the record of this device
    /// has not come back from the relays yet, and the person waited for
    /// relays that had nothing to do with it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_made_while_unsettled_are_refused_with_the_error_of_the_read_that_failed() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        device.pq().hold(1, PQS);
        let first = first_setup(&env, PIN, false).await.expect("first");
        device.pq().hold(2, PQS_NEXT);
        *device.pq().unsettled.lock().expect("unsettled") = true;

        for (status, code) in [(502, "storage"), (429, "rate_limited")] {
            *device.vstore.refuse_get.lock().expect("refuse_get") = Some((status, code));
            let (puts, gets) = (device.vstore.count("PUT"), device.vstore.count("GET"));
            let refused = prepare(&env, PIN, false).await;
            assert_eq!(
                word_of(refused).as_deref(),
                Some(code),
                "the error of the storage, and not «the record has not come back»"
            );
            assert_eq!(
                device.vstore.count("GET"),
                gets + 1,
                "the read that failed is the one of the escrow in force"
            );
            assert_eq!(device.vstore.count("PUT"), puts, "nothing was written");
            assert!(
                load_pending(&device.boxed)
                    .await
                    .expect("pending")
                    .is_none(),
                "and no words wait"
            );
            assert_eq!(device.objects().len(), 1, "the escrow in force stands");
        }

        *device.vstore.refuse_get.lock().expect("refuse_get") = None;
        let shown = prepare(&env, PIN, false)
            .await
            .expect("it is read again: prepared");
        assert_eq!(
            carried(&device.plain_of(&shown.words).await.1),
            Some((1, PQS))
        );
        assert_eq!(
            carried(&device.plain_of(&first.words).await.1),
            Some((1, PQS)),
            "the words in force stand"
        );
        device.db.close().await;
    }

    /// Round 4 of pq/enable, A. Words prepared while the account had
    /// settled on the secret of this device carry it. The device makes
    /// its secret anew, and the record of the new one has not come back:
    /// the pass and the confirmation leave the words with the secret they
    /// carry, where they wrote them again without any.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_prepared_with_the_secret_keep_it_when_the_device_is_unsettled_after() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        device.pq().hold(1, PQS);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        assert_eq!(
            carried(&device.plain_of(&shown.words).await.1),
            Some((1, PQS))
        );

        device.pq().hold(2, PQS_NEXT);
        *device.pq().unsettled.lock().expect("unsettled") = true;
        assert_eq!(
            word_of(tend(&env).await).as_deref(),
            Some(pq_code::UNSETTLED)
        );
        assert_eq!(
            carried(&device.plain_of(&shown.words).await.1),
            Some((1, PQS)),
            "the pass kept it"
        );
        assert_eq!(
            word_of(confirm(&env, &shown.token, None).await).as_deref(),
            Some(pq_code::UNSETTLED)
        );
        assert_eq!(
            carried(&device.plain_of(&shown.words).await.1),
            Some((1, PQS)),
            "the confirmation kept it"
        );
        assert_eq!(
            carried(&device.plain_of(&first.words).await.1),
            Some((1, PQS)),
            "and the words in force stand"
        );

        *device.pq().unsettled.lock().expect("unsettled") = false;
        confirm(&env, &shown.token, None).await.expect("confirmed");
        assert_eq!(
            carried(&device.plain_of(&shown.words).await.1),
            Some((2, PQS_NEXT))
        );
        device.db.close().await;
    }

    /// Round 2 of pq/enable, 4. Two devices made a secret each under one
    /// generation, and the escrow carries the one of the other device.
    /// It goes to the messenger like any secret brought, and the rule of
    /// the two keys decides there, not who wrote last: refused as yielding
    /// (`pq_generation_yields`: the key of this device stands), it is
    /// written over with the secret of this device; taken (its key
    /// stands), this device holds it from then on and writes nothing over
    /// it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn another_secret_under_the_generation_of_this_device_is_settled_by_the_messenger() {
        let x = Device::with_pq().await;
        let env = x.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        // Y has the words too, from before either made a secret.
        let y = x.beside(true).await;
        y.restored(&issued.words).await;
        let escrow_now = || async { carried(&x.plain_of(&issued.words).await.1) };

        // Both make a secret at the same moment; X writes its own first.
        x.pq().hold(1, PQS);
        y.pq().hold(1, PQS_NEXT);
        assert!(x.refresh().await.expect("refresh"));
        assert_eq!(escrow_now().await, Some((1, PQS)));

        // The key of Y stands: the secret there yields and is written over.
        *y.pq().refuse.lock().expect("refuse") = Some(pq_code::YIELDS.into());
        assert!(y.refresh().await.expect("refresh"));
        assert_eq!(*y.pq().brought.lock().expect("brought"), vec![(1, PQS)], "brought to the messenger, which said why not");
        assert_eq!(*y.pq().secret.lock().expect("secret"), Some((1, PQS_NEXT)));
        assert_eq!(escrow_now().await, Some((1, PQS_NEXT)));

        // X looks, as it does when its messenger tells of a change (its
        // record was written over): its messenger takes the one that
        // stands, and X writes nothing over it.
        x.check().await.expect("check");
        assert_eq!(*x.pq().brought.lock().expect("brought"), vec![(1, PQS_NEXT)]);
        assert_eq!(*x.pq().secret.lock().expect("secret"), Some((1, PQS_NEXT)), "one secret on both");
        assert_eq!(escrow_now().await, Some((1, PQS_NEXT)));
        for device in [x, y] {
            device.db.close().await;
        }
    }

    /// Item 6 of the review. Shares of the Recovery Key travel in NIP-44
    /// wraps, so an escrow under a key whose shares are out carries no
    /// post-quantum secret: it is written again without it once a share is
    /// marked, says why, and new words issued while trusted people are
    /// set up are sealed without it before the shares of step 5 leave.
    /// With no share ever issued the secret goes in.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_escrow_under_words_whose_shares_are_out_carries_no_secret() {
        let device = Device::with_pq().await;
        device.pq().hold(1, PQS);
        let env = device.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        let address = device.state().await.address;
        assert_eq!(escrow::shares_of(&device.boxed, &address).await.expect("shares"), escrow::Shares::Never);
        assert_eq!(carried(&device.plain_of(&issued.words).await.1), Some((1, PQS)), "no share, the secret is in");

        // The mark of shares arrives after the secret was in: what decision
        // D25 lets happen only by another device's hand (a set of before
        // the secret, read later), never by a setup under these words.
        escrow::mark_shares(&device.boxed, &address, true).await.expect("mark");
        assert_eq!(escrow::shares_of(&device.boxed, &address).await.expect("shares"), escrow::Shares::Issued);
        assert!(device.refresh().await.expect("refresh"));
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, None), "version 2 with no secret: kept out on purpose");
        assert!(plain.sealed_off);
        let state = device.state().await;
        assert_eq!((state.pq_generation, state.pq_withheld.as_deref()), (0, Some(escrow::WITHHELD_SHARES)));
        // The messenger is told no word: no trusted people are set up
        // here, so new words would carry the secret, and its screen offers
        // them (rows 276, 277 of §11 of internal/pq-plan.md).
        assert_eq!(device.pq().last_note(), Some((0, None)));
        // Once issued, always issued: the mark is not taken back.
        escrow::mark_shares(&device.boxed, &address, false).await.expect("mark");
        assert_eq!(escrow::shares_of(&device.boxed, &address).await.expect("shares"), escrow::Shares::Issued);
        assert!(!device.refresh().await.expect("refresh"));

        // Trusted people on the device: new words are sealed without the
        // secret at step 4, before their shares go out at step 5.
        let trustees = serde_json::json!({ "k": 2, "n": 3, "generation": 1, "people": [], "updated_at": 1 });
        device.boxed.put(crate::social::KEY_TRUSTEES, trustees.to_string().as_bytes()).await.expect("trustees");
        let shares = Shares::default();
        let with_people = device.env(&shares);
        let next = reissue(&with_people, PIN, false).await.expect("reissue");
        assert_eq!(*shares.delivered.lock().expect("delivered"), vec![2]);
        let (version, plain) = device.plain_of(&next.words).await;
        assert_eq!((version, carried(&plain)), (2, None));
        assert_eq!(device.state().await.pq_withheld.as_deref(), Some(escrow::WITHHELD_SHARES));
        // Words issued again while they are set up would leave the same
        // way: the screen is told `shares`, and offers no new words.
        assert_eq!(device.pq().last_note(), Some((0, Some(escrow::WITHHELD_SHARES.to_string()))));

        // The trusted people are turned off and words are issued anew: of
        // this key no share exists, and the secret is in again.
        device.boxed.delete(crate::social::KEY_TRUSTEES).await.expect("off");
        assert!(!device.refresh().await.expect("refresh"), "the key of before stays without it");
        let third = reissue(&env, PIN, false).await.expect("reissue");
        let (version, plain) = device.plain_of(&third.words).await;
        assert_eq!((version, carried(&plain)), (2, Some((1, PQS))));
        assert_eq!(device.state().await.pq_withheld, None);
        device.db.close().await;
    }

    /// Words issued before the shares were counted (or by a device that
    /// does not know): whether a share exists cannot be told, and it is
    /// taken as issued. Once the device holds the secret the escrow is
    /// version 2 without it, the status says why, and new words settle it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_of_before_the_count_of_shares_carry_no_secret_until_issued_anew() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        // As a build of before left the box: no mark of the shares.
        device.boxed.values.lock().expect("values").remove(escrow::KEY_SHARES);
        let address = device.state().await.address;
        assert_eq!(escrow::shares_of(&device.boxed, &address).await.expect("shares"), escrow::Shares::Unknown);
        let puts = || device.vstore.requests.lock().expect("requests").iter().filter(|(m, _)| m == "PUT").count();
        let before = puts();

        device.pq().hold(1, PQS);
        assert!(device.refresh().await.expect("refresh"), "the sign that the secret is kept out");
        assert_eq!(puts(), before + 1);
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, None));
        assert!(!device.refresh().await.expect("refresh"));
        let state = device.state().await;
        assert_eq!((state.pq_generation, state.pq_withheld.as_deref()), (0, Some(escrow::WITHHELD_UNKNOWN)));
        assert_eq!(device.pq().last_note(), Some((0, Some(escrow::WITHHELD_UNKNOWN.to_string()))));

        let next = reissue(&env, PIN, false).await.expect("reissue");
        assert_eq!(carried(&device.plain_of(&next.words).await.1), Some((1, PQS)));
        assert_eq!(device.pq().last_note(), Some((1, None)));
        device.db.close().await;
    }

    /// QA 2026-12-10, D6, as the market account had it. Chat 5.2.4 issued
    /// the 12 words in November, bound to the vault of the account and
    /// without a lock; the phone made the post-quantum secret of the
    /// account (generation 1) after the update and holds no words. Chat
    /// 5.3.0 starts as a device to be confirmed («own keys are now
    /// waits»): the change of the secret looks at the escrow whatever was
    /// written last (`recovery::watch` → `look_later`, `force`) and writes
    /// it again. What it writes, through the real lock, data file, binding,
    /// signer, sealing and the rules of vstore (the messenger is the fake:
    /// it answers what the real seam answers for such a device):
    ///
    /// - version 2 with `pq: null`, the form «kept out on purpose»: words
    ///   of a build before the count of the shares (no mark, `Unknown`)
    ///   may have shares out, so none of the account's secret goes under
    ///   them — and none ever did: nothing was there to lose;
    /// - every other field as before — the nsec, the vault, its key, where
    ///   it lives, no lock, 0 of 0, generation 1 — at the same address,
    ///   opened by the November words; only the time of the write is new;
    /// - nothing taken or brought to the messenger, no second write.
    ///
    /// The words give the account and the vault back, not the protection:
    /// as before the write. What was wrong is the date: «issued» said the
    /// day of this write. The state knows no issue of these words (they
    /// came from a build before the date was kept), so none is said; words
    /// issued here keep their day through every later write.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_to_be_confirmed_writes_the_words_of_5_2_again_and_loses_nothing() {
        const NOVEMBER: u64 = 1_794_441_600;
        let chat = Device { pq: Some(crate::escrow::testing::FakePq::default()), ..Device::new(false).await };
        // Chat 5.2.4: the words, their v1 escrow put as that build put it,
        // and its state as it kept it (no mark of shares, no field of
        // 5.3.0).
        let rk = RecoveryKey::generate().expect("rk");
        let words = rk.words().to_string();
        escrow::save_rk(&chat.boxed, &rk, 1).await.expect("rk");
        let mut november =
            escrow::gather(&chat.sources(), 1, veydan_recovery::RecoveryParams { k: 0, n: 0, generation: 1 })
                .await
                .expect("gather");
        november.created_at = NOVEMBER;
        let body = escrow::seal(&rk, &november).await.expect("seal");
        let address = rk.escrow_auth().expect("auth").escrow_address();
        chat.store.put(&address, &body).await.expect("put");
        let state_of_5_2 = serde_json::json!({
            "address": address,
            "fingerprint": escrow::fingerprint(&november),
            "generation": 1,
            "written_at": NOVEMBER,
            "sealed_sha256": escrow::sha256_hex(&body),
        });
        chat.boxed.put(escrow::KEY_ESCROW_STATE, state_of_5_2.to_string().as_bytes()).await.expect("state");
        assert_eq!(escrow::shares_of(&chat.boxed, &address).await.expect("shares"), escrow::Shares::Unknown);
        assert_eq!(chat.plain_of(&words).await.0, 1);

        // 5.3.0: the account has a secret this device does not hold.
        chat.pq().confirm_needed(1);
        let puts = || chat.vstore.requests.lock().expect("requests").iter().filter(|(m, _)| m == "PUT").count();
        let before = puts();
        assert!(crate::overwritten::refresh(&chat.sources(), &chat.store, &chat.boxed, true)
            .await
            .expect("the look of a change of the secret"));
        assert_eq!(puts(), before + 1, "written again, as the Cloud page saw");

        let (version, now) = chat.plain_of(&words).await;
        assert_eq!(version, 2);
        assert!(now.pq.is_none() && now.sealed_off && !now.by_account, "the form that keeps the secret out");
        assert!(now.base.created_at > NOVEMBER);
        let mut fields = now.base.clone();
        fields.created_at = NOVEMBER;
        assert_eq!(fields, november, "the nsec, the vault and its key, no lock, 0 of 0, generation 1");
        assert_eq!(chat.objects(), vec![address.clone()], "the same address, nothing beside it");
        assert!(chat.pq().brought.lock().expect("brought").is_empty(), "nothing taken or brought");
        assert!(matches!(veydan_shell::seams::PqAccount::held(chat.pq()).await, Ok(veydan_shell::seams::PqHeld::Unconfirmed { record_generation: 1 })));
        let taken = escrow::take_secret(chat.pq(), chat.signer.as_ref(), &chat.store, &words).await;
        assert_eq!(taken.expect_err("no secret").code, escrow::words::ESCROW_NO_SECRET, "as before the write");

        // The state: the write is of today, the issue is not known.
        let state = chat.state().await;
        assert!(state.written_at > NOVEMBER);
        assert_eq!((state.issued_at, state.pq_generation, state.pq_withheld), (None, 0, None));
        // Written once: the next look writes nothing.
        assert!(!crate::overwritten::refresh(&chat.sources(), &chat.store, &chat.boxed, true)
            .await
            .expect("look again"));
        assert_eq!(puts(), before + 1);

        // A restore by the November words: the account and the vault, the
        // device to be confirmed as before — no secret from the words.
        let restored = chat.beside(false).await;
        restored.pq().confirm_needed(1);
        restored.restored(&words).await;
        assert!(restored.pq().brought.lock().expect("brought").is_empty());
        assert!(matches!(veydan_shell::seams::PqAccount::held(restored.pq()).await, Ok(veydan_shell::seams::PqHeld::Unconfirmed { record_generation: 1 })));

        // Chat confirmed: it holds the secret, and these words still keep
        // it out (who holds shares of them is not known). New words carry
        // it, and their day is kept through the writes that follow.
        chat.pq().hold(1, PQS);
        assert!(!crate::overwritten::refresh(&chat.sources(), &chat.store, &chat.boxed, true)
            .await
            .expect("the holder looks"));
        assert_eq!(chat.state().await.pq_withheld.as_deref(), Some(escrow::WITHHELD_UNKNOWN));
        let next = reissue(&chat.env(&NoShares), PIN, false).await.expect("new words");
        assert_eq!(carried(&chat.plain_of(&next.words).await.1), Some((1, PQS)));
        let issued = chat.state().await;
        assert_eq!(issued.issued_at, Some(issued.written_at), "issued with the first write of their escrow");
        chat.lock.set(Some(PIN.into()), None, Some("pin".into()), None).await.expect("a lock now");
        assert!(chat.refresh().await.expect("the lock is a changed field"));
        let later = chat.state().await;
        assert!(later.written_at >= issued.written_at);
        assert_eq!(later.issued_at, issued.issued_at, "a write is not an issue");
        assert_ne!(later.fingerprint, issued.fingerprint);
        chat.db.close().await;
        restored.db.close().await;
    }

    impl Device {
        /// As a restore by `words` leaves this device (`restore`, step 6):
        /// the key in the box, what the escrow says of its shares, the
        /// state of the object that was read, and the secret it carries
        /// with the messenger.
        async fn restored(&self, words: &str) {
            self.restored_with(words, &escrow::ClassicalAnswers::default()).await;
        }

        /// [`Self::restored`] with the shares that came back classically.
        async fn restored_with(&self, words: &str, answers: &escrow::ClassicalAnswers) {
            let rk = RecoveryKey::from_words(words).expect("rk");
            let auth = rk.escrow_auth().expect("auth");
            let bytes = self.store.get(&auth).await.expect("get");
            let sha256 = escrow::sha256_hex(&bytes);
            let plain = escrow::open_any(&rk, bytes).await.expect("open");
            escrow::save_rk(&self.boxed, &rk, plain.base.generation).await.expect("rk");
            escrow::note_restored(&self.boxed, &auth.escrow_address(), &plain, sha256, answers)
                .await
                .expect("restored");
            if let (Some(pq), Some(secret)) = (&self.pq, &plain.pq) {
                pq.hold(secret.generation(), *secret.secret());
            }
        }

        async fn shares(&self) -> escrow::Shares {
            escrow::shares_of(&self.boxed, &self.state().await.address).await.expect("shares")
        }

        async fn check(&self) -> Result<bool, CloudError> {
            crate::overwritten::check(&self.sources(), &self.store, &self.boxed).await
        }

        fn lock_key(&self) -> Option<[u8; 32]> {
            self.lock.require_open().ok().map(|(key, _)| *key.to_bytes())
        }
    }

    fn numbers(plain: &escrow::Plain) -> (u8, u8) {
        (plain.base.recovery.k, plain.base.recovery.n)
    }

    fn lock_of(plain: &escrow::Plain) -> Option<[u8; 32]> {
        plain.base.lock.as_ref().map(|l| l.vault_key)
    }

    /// §4, «Чтение перед записью», the shares. Two devices with the same
    /// words, issued while the account had no post-quantum secret: Y made
    /// the key and knows of no share; X sets up trusted people (nothing
    /// under these words ever carried a secret: decision D25 has nothing
    /// to refuse). X's escrow names their numbers before a share leaves.
    /// The protection is turned on: Y, when it has the secret to write,
    /// looks first, reads the numbers, marks the key as one whose shares
    /// are out, keeps the secret out of the escrow and the numbers in it.
    /// X turns the trusted people off: the numbers go, the secret stays
    /// out on both. No escrow under these words ever carried the secret.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trusted_people_of_another_device_keep_the_secret_out_of_the_escrow() {
        let y = Device::with_pq().await;
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        assert_eq!(y.plain_of(&issued.words).await.0, 1);
        assert_eq!(y.shares().await, escrow::Shares::Never);
        let x = y.beside(false).await;
        x.restored(&issued.words).await;
        let address = x.state().await.address;

        // X, before its first share leaves (`recovery::announce_shares`).
        assert!(crate::overwritten::refresh_announcing(&x.sources(), &x.store, &x.boxed, 2, 3, false)
            .await
            .expect("announce"));
        assert_eq!(x.shares().await, escrow::Shares::Issued, "marked by the write that announces");
        let trustees = serde_json::json!({ "k": 2, "n": 3, "generation": 1, "people": [], "updated_at": 1 });
        x.boxed.put(crate::social::KEY_TRUSTEES, trustees.to_string().as_bytes()).await.expect("trustees");
        let (version, plain) = x.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (1, None, (2, 3)));

        // The protection is turned on. Y's mark still says that no share
        // ever went out; it has the secret to write, and looks first.
        assert_eq!(y.shares().await, escrow::Shares::Never);
        y.pq().hold(1, PQS);
        reset_of_a_mismatch(&y.db, &y.lock).await;
        assert!(y.refresh().await.expect("refresh"));
        let (version, plain) = y.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, None), "no secret under words whose shares are out");
        assert_eq!(numbers(&plain), (2, 3), "the numbers of the other device stand");
        // What the look taught is told to the vault too: Y's own mark said
        // no share went out when its write began (twelfth review, 1).
        assert_eq!(crate::vault::shares_out(&y.db).await, Some(true));
        assert_eq!(lock_of(&plain), y.lock_key());
        assert_eq!(y.shares().await, escrow::Shares::Issued);
        let state = y.state().await;
        assert_eq!((state.pq_generation, state.pq_withheld.as_deref()), (0, Some(escrow::WITHHELD_SHARES)));
        // The people are X's, not Y's: new words issued on Y would deal no
        // share and carry the secret, so its messenger is told no word and
        // offers them (rows 276, 277 of §11 of internal/pq-plan.md).
        assert_eq!(y.pq().last_note(), Some((0, None)));
        assert!(!y.check().await.expect("check"), "its own write stands");

        // X turns its trusted people off (`Social::disable`).
        x.boxed.delete(crate::social::KEY_TRUSTEES).await.expect("off");
        escrow::numbers_off(&x.boxed).await.expect("numbers");
        assert!(x.refresh().await.expect("refresh"));
        let (version, plain) = x.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (0, 0)));
        // Y follows the numbers; shares went out once, and its secret
        // stays out for good.
        assert!(y.check().await.expect("check"));
        let (version, plain) = y.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (0, 0)));
        assert_eq!(y.shares().await, escrow::Shares::Issued);
        for device in [&y, &x] {
            assert!(!escrow::carried_at(&device.boxed, &address).await.expect("carried"));
            assert!(!escrow::exposed_to_shares(&device.boxed, &address).await.expect("exposed"));
        }
        y.db.close().await;
        x.db.close().await;
    }

    // ── No share of words whose escrow carried the secret (decision D25) ─

    /// The requests the store saw, by method.
    fn asked(device: &Device) -> (usize, usize, usize) {
        (device.vstore.count("HEAD"), device.vstore.count("GET"), device.vstore.count("PUT"))
    }

    fn word_of<T: std::fmt::Debug>(r: Result<T, CloudError>) -> Option<String> {
        r.err().map(|e| e.code)
    }

    /// Decision D25. The escrow of the words in force carried the secret:
    /// no share of those words is issued — not by the device that wrote
    /// the secret there, not by one that read it at its restore, not by
    /// one that learns of it only at the look the setup makes. Nothing is
    /// written, the secret stays where it was, the key is not marked, and
    /// the first two ask nothing of the storage. Writing `pq: null` over
    /// the object, as before this decision, would have left the object
    /// with the secret to a storage that keeps what was.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_share_is_issued_of_words_whose_escrow_carried_the_secret() {
        // W took the words while the account had no secret, and has not
        // looked since.
        let y = Device::with_pq().await;
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let w = y.beside(false).await;
        w.restored(&issued.words).await;
        let address = y.state().await.address;
        assert!(!escrow::carried_at(&y.boxed, &address).await.expect("carried"));
        // The protection is turned on: Y writes the secret in.
        y.pq().hold(1, PQS);
        assert!(y.refresh().await.expect("refresh"));
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), Some((1, PQS)));
        assert!(escrow::carried_at(&y.boxed, &address).await.expect("carried"));
        // X restores from that.
        let x = y.beside(false).await;
        x.restored(&issued.words).await;
        assert!(escrow::carried_at(&x.boxed, &address).await.expect("carried"), "read at the restore");

        // The writer and the reader: by what they know, nothing asked.
        for device in [&y, &x] {
            let before = asked(device);
            let refused = crate::overwritten::refresh_announcing(&device.sources(), &device.store, &device.boxed, 2, 3, false).await;
            assert_eq!(word_of(refused).as_deref(), Some(escrow::words::REISSUE_FIRST));
            assert_eq!(asked(device), before, "nothing was asked and nothing written");
            assert_eq!(device.shares().await, escrow::Shares::Never, "the key is not marked");
        }
        // W: by what the look finds. It takes the secret (the words open
        // it), writes nothing, and remembers what it read.
        assert!(!escrow::carried_at(&w.boxed, &address).await.expect("carried"));
        let before = asked(&w);
        let refused = crate::overwritten::refresh_announcing(&w.sources(), &w.store, &w.boxed, 2, 3, false).await;
        assert_eq!(word_of(refused).as_deref(), Some(escrow::words::REISSUE_FIRST));
        assert_eq!(asked(&w), (before.0 + 1, before.1 + 1, before.2), "one look, no write");
        assert_eq!(*w.pq().secret.lock().expect("secret"), Some((1, PQS)));
        assert_ne!(w.shares().await, escrow::Shares::Issued, "the key is not marked");
        assert!(escrow::carried_at(&w.boxed, &address).await.expect("carried"));
        let before = asked(&w);
        let refused = crate::overwritten::refresh_announcing(&w.sources(), &w.store, &w.boxed, 2, 3, false).await;
        assert_eq!(word_of(refused).as_deref(), Some(escrow::words::REISSUE_FIRST));
        assert_eq!(asked(&w), before, "known from then on");
        // The escrow is what Y wrote: the secret is still under the words
        // for the person who restores by them.
        let (version, plain) = y.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, Some((1, PQS)), (0, 0)));
        // The mark outlives what is written later: a secret made anew, a
        // state that says «no secret».
        let mark = |boxed: &MemoryBox| {
            let bytes = boxed.values.lock().expect("values").get(escrow::KEY_SHARES).cloned().expect("marks");
            serde_json::from_slice::<Vec<escrow::ShareMark>>(&bytes).expect("json")
        };
        assert!(mark(&y.boxed).iter().any(|m| m.address == address && m.carried && !m.issued));
        for device in [y, x, w] {
            device.db.close().await;
        }
    }

    /// Decision D25, the way on. New words are issued «for the trusted
    /// people»: a new key, a new address, the old escrow deleted — and
    /// the escrow of the new key keeps the secret out from its first
    /// byte, so that no object with the secret ever stands under a key
    /// whose shares go out. The people are then set up under those words.
    /// A plain reissue (no trusted people) carries the secret again, and
    /// again no share of it is issued: the rule does not loop, because
    /// the reissue that answers it is the one «for the trusted people».
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn new_words_for_the_trusted_people_never_carry_the_secret() {
        let y = Device::with_pq().await;
        y.pq().hold(1, PQS);
        let env = y.env(&NoShares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let old_address = y.state().await.address;
        assert_eq!(carried(&y.plain_of(&first.words).await.1), Some((1, PQS)));
        assert_eq!(
            word_of(crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, false).await).as_deref(),
            Some(escrow::words::REISSUE_FIRST)
        );

        let next = reissue(&env, PIN, true).await.expect("for the trusted people");
        assert_ne!(next.words, first.words);
        let address = y.state().await.address;
        assert_ne!(address, old_address);
        assert_eq!(y.objects(), vec![address.clone()], "the old escrow is deleted");
        let (version, plain) = y.plain_of(&next.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (0, 0)), "from its first byte");
        assert_eq!(y.shares().await, escrow::Shares::Issued);
        assert!(!escrow::carried_at(&y.boxed, &address).await.expect("carried"));
        let state = y.state().await;
        assert_eq!((state.pq_generation, state.pq_withheld.as_deref()), (0, Some(escrow::WITHHELD_SHARES)));
        // Nobody is set up yet: words issued plainly now would carry the
        // secret, and the messenger is told no word (rows 276, 277 of §11
        // of internal/pq-plan.md).
        assert_eq!(y.pq().last_note(), Some((0, None)));

        // The people are set up under the new words.
        y.people_set_up(2, 3).await;
        let (version, plain) = y.plain_of(&next.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (2, 3)));
        // Whatever is written under them later carries no secret: a
        // changed lock, a secret made anew, the people turned off.
        reset_of_a_mismatch(&y.db, &y.lock).await;
        y.refresh().await.expect("refresh");
        // Now new words would go to them as well: `shares`.
        assert_eq!(y.pq().last_note(), Some((0, Some(escrow::WITHHELD_SHARES.to_string()))));
        y.pq().hold(2, PQS_NEXT);
        y.refresh().await.expect("refresh");
        y.people_turned_off().await;
        assert_eq!(y.pq().last_note(), Some((0, None)), "turned off: new words would carry it again");
        y.check().await.expect("check");
        assert_eq!(carried(&y.plain_of(&next.words).await.1), None);
        assert!(!escrow::carried_at(&y.boxed, &address).await.expect("carried"));
        assert!(!escrow::exposed_to_shares(&y.boxed, &address).await.expect("exposed"));
        // A device that restores by the new words reads the form: shares
        // are out, for good, and it puts no secret in either.
        let z = y.beside(true).await;
        z.restored(&next.words).await;
        assert_eq!(z.shares().await, escrow::Shares::Issued);
        z.pq().hold(2, PQS_NEXT);
        z.refresh().await.expect("refresh");
        assert_eq!(carried(&z.plain_of(&next.words).await.1), None);

        // What a storage that keeps everything it was ever sent holds
        // under the words whose shares went out: not one object with the
        // secret, whoever wrote it and whenever. (Under the first words
        // it holds the secret, and no share of those was ever made.)
        let rk = RecoveryKey::from_words(&next.words).expect("rk");
        let history = y.vstore.history.lock().expect("history").clone();
        let (mut under_new, mut under_old) = (0, 0);
        for (at, body) in history {
            if at == address {
                under_new += 1;
                let plain = escrow::open_any(&rk, body).await.expect("opens with the new words");
                assert_eq!((plain.version(), carried(&plain)), (2, None), "write {under_new} under the new words");
            } else {
                assert_eq!(at, old_address);
                under_old += 1;
            }
        }
        assert!(under_new >= 4 && under_old >= 1, "{under_new} under the new words, {under_old} under the old");

        // Plain new words: the secret is under them again, and no share.
        let plain_words = reissue(&env, PIN, false).await.expect("reissue");
        assert_eq!(carried(&y.plain_of(&plain_words.words).await.1), Some((2, PQS_NEXT)));
        assert_eq!(y.shares().await, escrow::Shares::Never);
        assert_eq!(
            word_of(crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, false).await).as_deref(),
            Some(escrow::words::REISSUE_FIRST)
        );
        y.db.close().await;
        z.db.close().await;
    }

    /// The first words of an account, issued for the trusted people at
    /// once: one set of words, an escrow that never carried the secret,
    /// and the setup goes on under it. And an account without a secret
    /// loses nothing by it: version 1, as ever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_first_words_may_be_issued_for_the_trusted_people() {
        let y = Device::with_pq().await;
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), PIN, true).await.expect("first");
        let (version, plain) = y.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, None));
        assert_eq!(y.shares().await, escrow::Shares::Issued);
        y.people_set_up(2, 3).await;
        let (version, plain) = y.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (2, 3)));

        let bare = Device::with_pq().await;
        let issued = first_setup(&bare.env(&NoShares), PIN, true).await.expect("first");
        assert_eq!(bare.plain_of(&issued.words).await.0, 1);
        assert!(bare.an_old_app_restores(&issued.words).await);
        bare.people_set_up(2, 3).await;
        assert_eq!(bare.plain_of(&issued.words).await.0, 1);
        y.db.close().await;
        bare.db.close().await;
    }

    /// §4, «Чтение перед записью», the secret. A device that holds no
    /// secret (the account had none when it took the words) finds one in
    /// the escrow, put there by a holder: it takes it — the words open it
    /// — and is a holder from then on; the escrow keeps the secret,
    /// whether the device had a field of its own to write or not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_without_the_secret_takes_it_from_the_escrow_before_it_writes() {
        let y = Device { pq: Some(crate::escrow::testing::FakePq::default()), ..Device::new(false).await };
        let issued = first_setup(&y.env(&NoShares), "", false).await.expect("first");
        // Two more devices take the words while the account has no secret:
        // one as bare as Y, one with a lock of its own.
        let bare = y.beside(false).await;
        bare.restored(&issued.words).await;
        let x = y.beside(true).await;
        x.restored(&issued.words).await;
        assert_eq!(x.shares().await, escrow::Shares::Unknown);

        y.pq().hold(1, PQS);
        assert!(y.refresh().await.expect("refresh"));
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), Some((1, PQS)));

        // Nothing changed on the bare one: its daily check reads what Y
        // wrote, takes the secret, and has nothing to write.
        assert!(!bare.refresh().await.expect("refresh"));
        assert_eq!(*bare.pq().secret.lock().expect("secret"), None);
        let (gets, puts) = (y.vstore.count("GET"), y.vstore.count("PUT"));
        assert!(!bare.check().await.expect("check"));
        assert_eq!((y.vstore.count("GET"), y.vstore.count("PUT")), (gets + 1, puts));
        assert_eq!(*bare.pq().secret.lock().expect("secret"), Some((1, PQS)));
        assert_eq!(bare.state().await.pq_generation, 1);
        assert_eq!(bare.pq().last_note(), Some((1, None)));
        assert!(!bare.check().await.expect("check"));
        assert_eq!(y.vstore.count("GET"), gets + 1, "what was read once is known by its sha256");

        // X has a lock the escrow lacks: it writes, and the secret is in
        // what it writes.
        let (gets, puts) = (y.vstore.count("GET"), y.vstore.count("PUT"));
        assert!(x.refresh().await.expect("refresh"));
        assert_eq!((y.vstore.count("GET"), y.vstore.count("PUT")), (gets + 1, puts + 1));
        assert_eq!(*x.pq().secret.lock().expect("secret"), Some((1, PQS)));
        let (version, plain) = x.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, Some((1, PQS))));
        assert_eq!(lock_of(&plain), x.lock_key());
        // The writer of the secret knew of no share: so does X now.
        assert_eq!(x.shares().await, escrow::Shares::Never);
        for device in [y, bare, x] {
            device.db.close().await;
        }
    }

    /// §4, «Чтение перед записью», a device that is to be confirmed. The
    /// secret in the escrow is below the record of the account: it is
    /// dead, and the device writes over it — version 1, with its changed
    /// lock — and issues words. Confirmed, it writes the secret of now.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_to_be_confirmed_writes_over_a_dead_secret() {
        let device = Device::with_pq().await;
        device.pq().hold(1, PQS);
        let env = device.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        assert_eq!(carried(&device.plain_of(&issued.words).await.1), Some((1, PQS)));

        // The secret was made anew elsewhere: this device holds the old one.
        device.pq().confirm_needed(2);
        reset_of_a_mismatch(&device.db, &device.lock).await;
        assert!(device.refresh().await.expect("refresh"));
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (1, None));
        assert_eq!(lock_of(&plain), device.lock_key());
        let state = device.state().await;
        assert_eq!((state.pq_generation, state.pq_withheld, state.pq_refused_at), (0, None, None));
        assert!(!device.check().await.expect("check"));

        // New words: nothing in the escrow in force is lost with it.
        let next = reissue(&env, PIN, false).await.expect("reissue");
        let (version, plain) = device.plain_of(&next.words).await;
        assert_eq!((version, carried(&plain)), (1, None));

        // A device that never had words and is to be confirmed issues
        // them: the escrow of before this plan.
        let fresh = Device::with_pq().await;
        fresh.pq().confirm_needed(1);
        let first = first_setup(&fresh.env(&NoShares), PIN, false).await.expect("first");
        assert_eq!(fresh.plain_of(&first.words).await.0, 1);

        // Confirmed: it holds the secret of now, and writes it.
        device.pq().hold(2, PQS_NEXT);
        assert!(device.refresh().await.expect("refresh"));
        assert_eq!(carried(&device.plain_of(&next.words).await.1), Some((2, PQS_NEXT)));
        device.db.close().await;
        fresh.db.close().await;
    }

    /// The one refusal that is left. The escrow holds a secret the device
    /// can neither take nor call dead (the messenger answers
    /// `pq_generation_conflict`: another secret under the generation of
    /// the account): the escrow is left as it is, by a refresh, by the
    /// daily check and by new words, and it is read once, not at every
    /// try. When the record of the account moves on, the secret is dead
    /// and written over.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_live_secret_the_device_cannot_take_is_left_in_the_escrow() {
        let y = Device { pq: Some(crate::escrow::testing::FakePq::default()), ..Device::new(false).await };
        y.pq().hold(2, PQS_NEXT);
        let issued = first_setup(&y.env(&NoShares), "", false).await.expect("first");
        let address = y.state().await.address;
        let lying = || y.vstore.objects.lock().expect("objects").get(&address).cloned().expect("an escrow");
        let with_secret = lying();

        let x = y.beside(true).await;
        x.restored(&issued.words).await;
        x.pq().confirm_needed(2);
        *x.pq().refuse.lock().expect("refuse") = Some(pq_code::CONFLICT.to_string());
        let env = x.env(&NoShares);
        let gets = y.vstore.count("GET");
        let refused = x.refresh().await;
        assert_eq!(refused.err().map(|e| e.code).as_deref(), Some(pq_code::NEEDS_CONFIRM));
        assert_eq!(y.vstore.count("GET"), gets + 1);
        let state = x.state().await;
        assert_eq!((state.pq_generation, state.pq_refused_at), (2, Some(2)));
        assert_eq!(x.pq().last_note(), Some((2, None)));

        let refused = x.refresh().await;
        assert_eq!(refused.err().map(|e| e.code).as_deref(), Some(pq_code::NEEDS_CONFIRM));
        let refused = x.check().await;
        assert_eq!(refused.err().map(|e| e.code).as_deref(), Some(pq_code::NEEDS_CONFIRM));
        // New words would delete the escrow in force: refused before
        // anything is made.
        let objects = x.objects();
        assert_eq!(reissue(&env, PIN, false).await.err().map(|e| e.code).as_deref(), Some(pq_code::NEEDS_CONFIRM));
        assert_eq!(x.objects(), objects);
        assert!(load_pending(&x.boxed).await.expect("pending").is_none());
        assert_eq!(y.vstore.count("GET"), gets + 1, "refused once under this record: not read again");
        assert_eq!(lying(), with_secret, "nothing was written");

        // The account's secret is made anew elsewhere: the one in the
        // escrow is below the record.
        x.pq().confirm_needed(3);
        *x.pq().refuse.lock().expect("refuse") = None;
        assert!(x.refresh().await.expect("refresh"));
        let (version, plain) = x.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (1, None));
        assert_eq!(lock_of(&plain), x.lock_key());
        y.db.close().await;
        x.db.close().await;
    }

    /// A device that is to be confirmed, an escrow without the secret
    /// (shares of its words are out): a change of the lock reaches the
    /// escrow, still version 2 without the secret, and nothing is read
    /// for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_to_be_confirmed_carries_its_changes_to_an_escrow_without_the_secret() {
        let device = Device::with_pq().await;
        device.pq().hold(1, PQS);
        let issued = first_setup(&device.env(&NoShares), PIN, false).await.expect("first");
        let address = device.state().await.address;
        escrow::mark_shares(&device.boxed, &address, true).await.expect("mark");
        assert!(device.refresh().await.expect("refresh"));
        assert_eq!(device.state().await.pq_withheld.as_deref(), Some(escrow::WITHHELD_SHARES));

        device.pq().confirm_needed(2);
        assert!(!device.refresh().await.expect("refresh"), "nothing changed but who holds the secret");
        reset_of_a_mismatch(&device.db, &device.lock).await;
        let gets = device.vstore.count("GET");
        assert!(device.refresh().await.expect("refresh"));
        assert_eq!(device.vstore.count("GET"), gets);
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, None));
        assert_eq!(lock_of(&plain), device.lock_key());
        assert_eq!(device.state().await.pq_withheld, None);
        device.db.close().await;
    }

    /// Never blind: an escrow that cannot be read — the network, or a
    /// version this build does not know — is not written over, by a
    /// refresh, by the daily check or by new words; once it reads, the
    /// write is made.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_escrow_that_cannot_be_read_is_not_written_over() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        let address = device.state().await.address;
        let lying = || device.vstore.objects.lock().expect("objects").get(&address).cloned().expect("an escrow");
        let written = lying();
        reset_of_a_mismatch(&device.db, &device.lock).await;

        *device.vstore.fail_read.lock().expect("fail_read") = true;
        let puts = device.vstore.count("PUT");
        assert_eq!(device.refresh().await.err().map(|e| e.code).as_deref(), Some("storage"));
        assert_eq!(device.check().await.err().map(|e| e.code).as_deref(), Some("storage"));
        let objects = device.objects();
        assert_eq!(reissue(&env, PIN, false).await.err().map(|e| e.code).as_deref(), Some("storage"));
        assert_eq!((device.objects(), device.vstore.count("PUT")), (objects, puts));
        assert_eq!(lying(), written);
        *device.vstore.fail_read.lock().expect("fail_read") = false;

        // Of a version a later app writes.
        let mut newer = written.clone();
        newer[0] = 9;
        device.vstore.objects.lock().expect("objects").insert(address.clone(), newer.clone());
        let refused = device.refresh().await;
        assert_eq!(refused.err().map(|e| e.code).as_deref(), Some(escrow::words::ESCROW_NEWER));
        assert_eq!((lying(), device.vstore.count("PUT")), (newer, puts));

        device.vstore.objects.lock().expect("objects").insert(address.clone(), written);
        assert!(device.refresh().await.expect("refresh"));
        assert_eq!(lock_of(&device.plain_of(&issued.words).await.1), device.lock_key());
        device.db.close().await;
    }

    /// The secret alone from typed words, on a device that has the
    /// account and never restored: taken after the record of the account,
    /// with no Recovery Key left in its box and nothing written; words
    /// that are none, words of no escrow, an escrow of another account
    /// and one without the secret are each told by their word.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_secret_alone_is_taken_from_typed_words() {
        let y = Device::with_pq().await;
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let z = y.beside(false).await;
        let take = |words: String| {
            let z = &z;
            async move { escrow::take_secret(z.pq(), z.signer.as_ref(), &z.store, &words).await }
        };
        let word = |taken: Result<escrow::TakenSecret, CloudError>| taken.err().map(|e| e.code);
        assert_eq!(word(take("twelve words that are none".into()).await).as_deref(), Some(escrow::words::BAD_WORDS));
        let other = RecoveryKey::generate().expect("rk");
        assert_eq!(word(take(other.words().to_string()).await).as_deref(), Some(escrow::words::NOT_FOUND));
        assert_eq!(
            word(take(issued.words.to_string()).await).as_deref(),
            Some(escrow::words::ESCROW_NO_SECRET),
            "an escrow of version 1"
        );
        let foreign = escrow::Plain::v1(crate::escrow::testing::escrow([9; 32], 1));
        let body = escrow::seal_plain(&other, &foreign).await.expect("seal");
        let at = other.escrow_auth().expect("auth").escrow_address();
        y.vstore.objects.lock().expect("objects").insert(at, body);
        assert_eq!(word(take(other.words().to_string()).await).as_deref(), Some(escrow::words::ESCROW_OTHER_ACCOUNT));
        assert_eq!(*z.pq().secret.lock().expect("secret"), None);

        y.pq().hold(1, PQS);
        assert!(y.refresh().await.expect("refresh"));
        let puts = y.vstore.count("PUT");
        // The record of the account is above the secret of the escrow.
        z.pq().confirm_needed(2);
        let stale = take(issued.words.to_string()).await.expect("taken");
        assert_eq!((stale.pq.as_str(), stale.unconfirmed), (pq_code::STALE, Some(2)));
        z.pq().confirm_needed(1);
        let taken = take(issued.words.to_string()).await.expect("taken");
        assert_eq!((taken.pq.as_str(), taken.unconfirmed), ("installed", None));
        assert_eq!(*z.pq().secret.lock().expect("secret"), Some((1, PQS)));
        assert!(escrow::load_rk(&z.boxed).await.expect("rk").is_none(), "the words are not kept");
        assert!(escrow::load_state(&z.boxed).await.expect("state").is_none());
        assert_eq!(y.vstore.count("PUT"), puts);
        y.db.close().await;
        z.db.close().await;
    }

    // ── An object that does not open (round 4) ──────────────────────────

    impl Device {
        /// The next look of this device reads the object anew: its state
        /// is of another one.
        async fn forgets_what_it_read(&self) {
            let state = EscrowState { sealed_sha256: Some("00".repeat(32)), ..self.state().await };
            escrow::save_state(&self.boxed, &state).await.expect("state");
        }
    }

    /// The body of a `GET` that is not the object its `HEAD` named —
    /// damaged on its way — is a failure of the network: nothing is
    /// written over the escrow, by a device without the secret or by a
    /// holder, and new words do not delete it. Before, such a body was
    /// «nothing stands there», and a device without the secret wrote its
    /// own escrow over the only copy of the secret outside the devices.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_body_damaged_on_its_way_is_not_garbage_at_the_address() {
        let y = Device::with_pq().await;
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        // Z takes the words while the account has no secret; its lock is
        // a field the escrow lacks, so it has something to write.
        let z = y.beside(true).await;
        z.restored(&issued.words).await;
        y.pq().hold(1, PQS);
        assert!(y.refresh().await.expect("refresh"));
        z.pq().confirm_needed(1);
        y.forgets_what_it_read().await;

        *y.vstore.mangle_get.lock().expect("mangle") = true;
        let (puts, objects) = (y.vstore.count("PUT"), y.objects());
        // Z has a field to write; Y has none, and reads at its daily check.
        assert_eq!(word_of(z.refresh().await).as_deref(), Some(code::TRANSPORT));
        for device in [&z, &y] {
            assert_eq!(word_of(device.check().await).as_deref(), Some(code::TRANSPORT));
            let reissued = reissue(&device.env(&NoShares), PIN, false).await;
            assert_eq!(word_of(reissued).as_deref(), Some(code::TRANSPORT), "new words would delete it");
            assert!(load_pending(&device.boxed).await.expect("pending").is_none(), "nothing was begun");
        }
        assert_eq!((y.vstore.count("PUT"), y.objects()), (puts, objects), "nothing written, nothing deleted");
        *y.vstore.mangle_get.lock().expect("mangle") = false;
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), Some((1, PQS)), "the secret is where it was");

        // The network is whole again: Z reads the escrow, takes the
        // secret, and writes its lock beside it.
        assert!(z.refresh().await.expect("refresh"));
        assert_eq!(*z.pq().secret.lock().expect("secret"), Some((1, PQS)));
        let plain = z.plain_of(&issued.words).await.1;
        assert_eq!((carried(&plain), lock_of(&plain)), (Some((1, PQS)), z.lock_key()));
        y.db.close().await;
        z.db.close().await;
    }

    /// An object that is what the store holds and still does not open
    /// with the key (garbage at rest; or a damaged body from a store that
    /// gives no `ETag` to tell by) is written over only by a device that
    /// cannot lose a secret by it: a holder, and a device of an account
    /// that has no secret as the relays answer now. A device that is to
    /// be confirmed, and one whose relays do not answer, leave it
    /// (`escrow_unreadable`), read it once and not again, and issue no
    /// new words over it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_the_key_does_not_open_is_written_over_only_by_who_cannot_lose_a_secret() {
        let y = Device::with_pq().await;
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let address = y.state().await.address;
        let garbage = |bytes: &[u8]| {
            y.vstore.objects.lock().expect("objects").insert(address.clone(), bytes.to_vec());
        };
        // Three more devices take the words while the account has no
        // secret; each has a lock of its own, a field to write.
        let unconfirmed = y.beside(true).await;
        unconfirmed.restored(&issued.words).await;
        let deaf = y.beside(true).await;
        deaf.restored(&issued.words).await;
        let early = y.beside(true).await;
        early.restored(&issued.words).await;

        // No secret anywhere, the relays say so: what does not open is
        // written again, as it always was.
        garbage(b"\x02nobody opens this");
        assert!(early.check().await.expect("check"));
        let (version, plain) = early.plain_of(&issued.words).await;
        assert_eq!((version, lock_of(&plain)), (1, early.lock_key()));

        // The account gets its secret, and Y writes it into the escrow.
        y.pq().hold(1, PQS);
        assert!(y.refresh().await.expect("refresh"));
        unconfirmed.pq().confirm_needed(1);
        *deaf.pq().silent.lock().expect("silent") = true;

        garbage(b"\x02nor this");
        let puts = y.vstore.count("PUT");
        for device in [&unconfirmed, &deaf] {
            let gets = y.vstore.count("GET");
            assert_eq!(word_of(device.refresh().await).as_deref(), Some(words::ESCROW_UNREADABLE));
            assert_eq!(y.vstore.count("GET"), gets + 1, "read once");
            assert_eq!(word_of(device.check().await).as_deref(), Some(words::ESCROW_UNREADABLE));
            assert_eq!(y.vstore.count("GET"), gets + 1, "and known by its sha256 from then on");
            assert!(device.state().await.unopened_sha256.is_some());
            let reissued = reissue(&device.env(&NoShares), PIN, false).await;
            assert_eq!(word_of(reissued).as_deref(), Some(words::ESCROW_UNREADABLE));
            assert!(load_pending(&device.boxed).await.expect("pending").is_none(), "nothing was begun");
        }
        assert_eq!(y.vstore.count("PUT"), puts, "nothing was written");
        assert_eq!(y.objects(), vec![address.clone()], "and nothing deleted");

        // The relays answer the deaf one: the account has a record and
        // this device is to be confirmed — still not its to write over.
        // Confirmed, it holds the secret, and heals: with its lock, and
        // without the secret, for it never read whether shares of these
        // words are out (it took them from an escrow of before the count).
        *deaf.pq().silent.lock().expect("silent") = false;
        deaf.pq().confirm_needed(1);
        assert_eq!(word_of(deaf.check().await).as_deref(), Some(words::ESCROW_UNREADABLE));
        deaf.pq().hold(1, PQS);
        assert!(deaf.check().await.expect("check"));
        let plain = deaf.plain_of(&issued.words).await.1;
        assert_eq!((carried(&plain), lock_of(&plain)), (None, deaf.lock_key()));
        let state = deaf.state().await;
        assert_eq!((state.unopened_sha256, state.pq_withheld.as_deref()), (None, Some(escrow::WITHHELD_UNKNOWN)));

        // The holder that wrote the escrow heals it at its daily check.
        garbage(b"\x02nor this one");
        assert!(y.check().await.expect("check"));
        let plain = y.plain_of(&issued.words).await.1;
        assert_eq!((carried(&plain), lock_of(&plain)), (Some((1, PQS)), y.lock_key()));

        // A store that names no `ETag`: a damaged body cannot be told
        // from garbage at rest, and the same rule keeps the escrow.
        *y.vstore.no_etag.lock().expect("no_etag") = true;
        *y.vstore.mangle_get.lock().expect("mangle") = true;
        let puts = y.vstore.count("PUT");
        assert_eq!(word_of(unconfirmed.check().await).as_deref(), Some(words::ESCROW_UNREADABLE));
        assert_eq!(y.vstore.count("PUT"), puts);
        *y.vstore.mangle_get.lock().expect("mangle") = false;
        *y.vstore.no_etag.lock().expect("no_etag") = false;
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), Some((1, PQS)), "the secret is where it was");
        for device in [y, unconfirmed, deaf, early] {
            device.db.close().await;
        }
    }

    /// Round 3 of pq/enable, 4. A device whose secret the account has not
    /// settled on is no holder by right yet: what it would write in the
    /// place of an object the key does not open carries no secret, and
    /// that object may be the only copy outside the devices of the secret
    /// the account did settle on. It is left (`escrow_unreadable`) until
    /// the record of this device came back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_the_key_does_not_open_is_not_written_over_while_the_secret_has_not_settled() {
        let y = Device::with_pq().await;
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let address = y.state().await.address;
        y.pq().hold(1, PQS);
        *y.pq().unsettled.lock().expect("unsettled") = true;
        y.vstore.objects.lock().expect("objects").insert(address.clone(), b"\x02nobody opens this".to_vec());
        let puts = y.vstore.count("PUT");
        assert_eq!(word_of(y.check().await).as_deref(), Some(words::ESCROW_UNREADABLE));
        assert_eq!(y.vstore.count("PUT"), puts, "nothing was written over it");

        *y.pq().unsettled.lock().expect("unsettled") = false;
        assert!(y.check().await.expect("check"), "the record came back: healed, with the secret");
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), Some((1, PQS)));
        y.db.close().await;
    }

    // ── The sign that does not wash off (round 3 of task 2д-2) ──────────

    impl Device {
        /// X sets up `n` trusted people, `k` of them enough: what
        /// `recovery::announce_shares` does before the first share
        /// leaves, then the set in the box.
        async fn people_set_up(&self, k: u8, n: u8) {
            crate::overwritten::refresh_announcing(&self.sources(), &self.store, &self.boxed, k, n, false).await.expect("announce");
            let trustees = serde_json::json!({ "k": k, "n": n, "generation": 1, "people": [], "updated_at": 1 });
            self.boxed.put(crate::social::KEY_TRUSTEES, trustees.to_string().as_bytes()).await.expect("trustees");
        }

        /// X turns them off (`Social::disable`, then the refresh of the
        /// command).
        async fn people_turned_off(&self) {
            self.boxed.delete(crate::social::KEY_TRUSTEES).await.expect("off");
            escrow::numbers_off(&self.boxed).await.expect("numbers");
            self.refresh().await.expect("refresh");
        }

        /// Whether the one reader of version 1 — an app from before
        /// version 2 — opens what lies at the address of `words`.
        async fn an_old_app_restores(&self, words: &str) -> bool {
            let rk = RecoveryKey::from_words(words).expect("rk");
            let bytes = self.store.get(&rk.escrow_auth().expect("auth")).await.expect("get");
            veydan_recovery::escrow::open(&rk, &bytes).is_ok()
        }
    }

    /// The protection is turned on, and before Y wrote the escrow again
    /// trusted people are set up on X (a holder too) and turned off. The
    /// numbers are back at 0 of 0, and the escrow still says that shares
    /// of these words are out: it is version 2 with no secret. Y — maker
    /// of the key, its mark says «never», holder of the secret — reads
    /// that at its next write, marks the key for good and puts no secret
    /// in, now or after the secret is made anew. No escrow under these
    /// words ever carried the secret. New words start clean.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trusted_people_turned_off_before_the_other_device_looked_leave_their_sign() {
        let y = Device::with_pq().await;
        let env = y.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        let x = y.beside(false).await;
        x.restored(&issued.words).await;
        y.pq().hold(1, PQS);
        x.pq().hold(1, PQS);

        x.people_set_up(2, 3).await;
        let (version, plain) = x.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (2, 3)));
        x.people_turned_off().await;
        let (version, plain) = x.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (0, 0)), "the numbers go, the sign stays");
        assert!(!x.an_old_app_restores(&issued.words).await);

        assert_eq!(y.shares().await, escrow::Shares::Never, "Y has not looked yet");
        reset_of_a_mismatch(&y.db, &y.lock).await;
        assert!(y.refresh().await.expect("refresh"));
        let (version, plain) = y.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (0, 0)));
        assert_eq!(lock_of(&plain), y.lock_key());
        assert_eq!(y.shares().await, escrow::Shares::Issued);
        assert_eq!(y.state().await.pq_withheld.as_deref(), Some(escrow::WITHHELD_SHARES));
        // The secret is made anew: it does not go in either.
        y.pq().hold(2, PQS_NEXT);
        y.refresh().await.expect("refresh");
        assert!(!y.check().await.expect("check"));
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), None);
        let address = y.state().await.address;
        assert!(!escrow::carried_at(&y.boxed, &address).await.expect("carried"));

        // New words: a key no share of which exists.
        let next = reissue(&env, PIN, false).await.expect("reissue");
        let (version, plain) = y.plain_of(&next.words).await;
        assert_eq!((version, carried(&plain)), (2, Some((2, PQS_NEXT))));
        y.db.close().await;
        x.db.close().await;
    }

    /// Trusted people are set up on X and turned off while the account
    /// has no secret: the escrow stays version 1 all along (nothing to
    /// keep out, and every app restores from it), so nothing in it says
    /// that shares are out. Y, which never looked, turns the protection on
    /// and writes the secret in. The record of the account reaches X: it
    /// looks, takes the secret, and — its own mark never forgot the
    /// shares — writes the escrow without it, as version 2. Y reads that
    /// at its next look and is marked for good.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_secret_put_in_after_the_trusted_people_were_turned_off_is_taken_out_at_the_next_look() {
        let y = Device::with_pq().await;
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let x = y.beside(false).await;
        x.restored(&issued.words).await;

        x.people_set_up(2, 3).await;
        let (version, plain) = x.plain_of(&issued.words).await;
        assert_eq!((version, numbers(&plain)), (1, (2, 3)));
        x.people_turned_off().await;
        let (version, plain) = x.plain_of(&issued.words).await;
        assert_eq!((version, numbers(&plain)), (1, (0, 0)));
        assert!(x.an_old_app_restores(&issued.words).await);
        assert_eq!(x.shares().await, escrow::Shares::Issued);

        // Y turns the protection on: what it reads says nothing of shares.
        y.pq().hold(1, PQS);
        assert!(y.refresh().await.expect("refresh"));
        assert_eq!(y.shares().await, escrow::Shares::Never);
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), Some((1, PQS)), "under words whose shares are out");

        // The record of the account reaches X (`PqAccount::changes`).
        x.pq().confirm_needed(1);
        assert!(x.refresh().await.expect("refresh"));
        assert_eq!(*x.pq().secret.lock().expect("secret"), Some((1, PQS)), "X took the secret");
        let (version, plain) = x.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (0, 0)));
        assert_eq!(x.state().await.pq_withheld.as_deref(), Some(escrow::WITHHELD_SHARES));

        // Y's daily check.
        y.check().await.expect("check");
        assert_eq!(y.shares().await, escrow::Shares::Issued);
        let (version, plain) = y.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, None));
        assert!(!y.check().await.expect("check"));
        // Whoever writes next, the secret stays out.
        x.check().await.expect("check");
        assert_eq!(carried(&x.plain_of(&issued.words).await.1), None);
        // Taking it out takes nothing back from a storage that kept the
        // object: both devices know that an escrow with the secret stood
        // under words whose shares are out, and their status says so
        // (the way out is a secret made anew and new words). Decision D25
        // cannot refuse this order: the shares came first, and the escrow
        // of an account without a secret has no sign that outlives them.
        let address = y.state().await.address;
        for device in [&x, &y] {
            assert!(escrow::exposed_to_shares(&device.boxed, &address).await.expect("exposed"));
        }
        y.db.close().await;
        x.db.close().await;
    }

    /// What the form means to its reader: «the secret is kept out of here
    /// on purpose» — shares of the key are out, for good, whatever the
    /// numbers say, and the account has a secret, whatever the reader
    /// knows. A device that knows of no secret reads it — at a restore or
    /// at its first look — and writes that form too, not version 1.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_form_without_the_secret_marks_its_reader_for_good() {
        let y = Device { pq: Some(crate::escrow::testing::FakePq::default()), ..Device::new(false).await };
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), "", false).await.expect("first");
        let address = y.state().await.address;
        escrow::mark_shares(&y.boxed, &address, true).await.expect("mark");
        assert!(y.refresh().await.expect("refresh"));
        let (version, plain) = y.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (0, 0)));

        // By a restore.
        let z = y.beside(true).await;
        z.restored(&issued.words).await;
        assert_eq!(*z.pq().secret.lock().expect("secret"), None);
        assert_eq!(z.shares().await, escrow::Shares::Issued);
        assert!(z.refresh().await.expect("refresh"), "its lock is a field the escrow lacks");
        let (version, plain) = z.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, None));
        assert_eq!(lock_of(&plain), z.lock_key());

        // By the look before a first write: the words in the box, nothing
        // else known.
        let w = y.beside(true).await;
        let rk = RecoveryKey::from_words(&issued.words).expect("rk");
        escrow::save_rk(&w.boxed, &rk, 1).await.expect("rk");
        assert_eq!(escrow::shares_of(&w.boxed, &address).await.expect("shares"), escrow::Shares::Unknown);
        assert!(w.refresh().await.expect("refresh"));
        assert_eq!(w.shares().await, escrow::Shares::Issued);
        let (version, plain) = w.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain)), (2, None));
        assert_eq!(lock_of(&plain), w.lock_key());
        // The mark is not taken back, and the form is not left.
        escrow::mark_shares(&w.boxed, &address, false).await.expect("mark");
        reset_of_a_mismatch(&w.db, &w.lock).await;
        assert!(w.refresh().await.expect("refresh"));
        assert_eq!(w.plain_of(&issued.words).await.0, 2);
        for device in [y, z, w] {
            device.db.close().await;
        }
    }

    /// An account without a post-quantum secret, as far as the device
    /// knows: its escrow is version 1 whatever becomes of the trusted
    /// people and of the marks, and an app from before version 2 restores
    /// from it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_account_without_a_secret_keeps_the_escrow_every_app_restores_from() {
        let device = Device::with_pq().await;
        let env = device.env(&NoShares);
        let issued = first_setup(&env, PIN, false).await.expect("first");
        assert!(device.an_old_app_restores(&issued.words).await);
        device.people_set_up(2, 3).await;
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, numbers(&plain)), (1, (2, 3)));
        assert!(device.an_old_app_restores(&issued.words).await);
        device.people_turned_off().await;
        let (version, plain) = device.plain_of(&issued.words).await;
        assert_eq!((version, numbers(&plain)), (1, (0, 0)));
        assert!(device.an_old_app_restores(&issued.words).await);
        // Words of before the count of shares.
        device.boxed.values.lock().expect("values").remove(escrow::KEY_SHARES);
        reset_of_a_mismatch(&device.db, &device.lock).await;
        assert!(device.refresh().await.expect("refresh"));
        assert!(device.an_old_app_restores(&issued.words).await);
        device.db.close().await;
    }

    // ── Task 5б: the wraps of the shares (cloud-recovery.md 8.7) ──────────

    /// A [`ShareDelivery`] whose people would get their shares in the wrap
    /// it says; an error is relays that did not answer.
    struct Formed(Result<Option<bool>, &'static str>);

    impl ShareDelivery for Formed {
        fn deliver<'a>(&'a self, _rk: &'a RecoveryKey, _generation: u32, _floor: u32) -> SeamFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn revoke(&self, _generation: u32) -> SeamFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
        fn form(&self) -> SeamFuture<'_, Option<bool>> {
            let form = self.0.map_err(|code| CloudError::new(code, "no relay answered"));
            Box::pin(async move { form })
        }
    }

    /// A [`ShareDelivery`] with a lane of its own: what it saw of the lane
    /// at the read of the floor, at the question of the wraps, and at step
    /// 5.
    #[derive(Default)]
    struct Laned {
        lane: Arc<tokio::sync::Mutex<()>>,
        seen: Mutex<Vec<String>>,
    }

    impl Laned {
        fn note(&self, what: &str) {
            let held = if self.lane.try_lock().is_err() { "held" } else { "free" };
            self.seen.lock().expect("seen").push(format!("{what} {held}"));
        }
    }

    impl ShareDelivery for Laned {
        fn deliver<'a>(&'a self, _rk: &'a RecoveryKey, _generation: u32, _floor: u32) -> SeamFuture<'a, ()> {
            self.note("deliver");
            Box::pin(async { Ok(()) })
        }
        fn revoke(&self, _generation: u32) -> SeamFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
        fn form(&self) -> SeamFuture<'_, Option<bool>> {
            self.note("form");
            Box::pin(async { Ok(Some(false)) })
        }
        fn floor(&self) -> SeamFuture<'_, Floor> {
            self.note("floor");
            Box::pin(async { Ok(Floor::default()) })
        }
        fn hold(&self) -> SeamFuture<'_, Option<Held>> {
            Box::pin(async move { Ok(Some(Box::new(self.lane.clone().lock_owned().await) as Held)) })
        }
    }

    /// Round 10 of the review of the branch 5б, 2: a reissue holds the lane
    /// of the trusted people from the read of the floor until
    /// `reissue.pending` is written, and lets it go before step 5 (whose
    /// deal takes it again).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reissue_holds_the_lane_from_the_floor_to_its_pending() {
        let device = Device::new(true).await;
        first_setup(&device.env(&NoShares), PIN, false).await.expect("first");
        device.people_set_up(2, 3).await;
        let laned = Laned::default();
        reissue(&device.env(&laned), PIN, false).await.expect("reissue");
        let seen = laned.seen.lock().expect("seen").clone();
        // The confirmation reads the floor again, under the lane too (row
        // 134: it may come long after the words were prepared).
        assert_eq!(seen, ["floor held", "form held", "floor held", "deliver free"]);
        device.db.close().await;
    }

    // ── Row 134 of the plan: the two steps ───────────────────────────────

    /// Whether `words` open the lock of `device` (its second wrap).
    async fn opens_the_lock(device: &Device, words: &str) -> bool {
        device.lock.recovery_check(words).await.is_ok()
    }

    /// Whether `words` open an escrow in the store of `device`.
    async fn opens_an_escrow(device: &Device, words: &str) -> bool {
        let rk = RecoveryKey::from_words(words).expect("rk");
        match device.store.get(&rk.escrow_auth().expect("auth")).await {
            Ok(bytes) => escrow::open(&rk, bytes).await.is_ok(),
            Err(_) => false,
        }
    }

    async fn waiting(device: &Device) -> Pending {
        load_pending(&device.boxed).await.expect("pending").expect("a reissue under way")
    }

    /// Row 134: the answer with the new words is lost. Nothing of the old
    /// key is touched by the first step — the old words open the lock and
    /// the old escrow, the box keeps the old key, no share is delivered or
    /// revoked — while the new words open their escrow already. Asked
    /// again, the same words are shown; only the confirmation retires the
    /// old ones.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_old_words_stay_in_force_until_the_new_ones_are_confirmed() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let before = escrow::load_state(&device.boxed).await.expect("state").expect("written");

        // The first step; its answer never reaches the screen.
        let lost = prepare(&env, PIN, false).await.expect("prepared");
        assert_ne!(lost.words, first.words);
        assert!(opens_the_lock(&device, &first.words).await, "the old words open the lock");
        assert_eq!(device.escrow_of(&first.words).await.generation, 1, "and their escrow");
        assert_eq!(
            escrow::load_rk(&device.boxed).await.expect("rk"),
            Some(RecoveryKey::from_words(&first.words).expect("rk")),
            "the key in force is the old one"
        );
        assert_eq!(escrow::load_generation(&device.boxed).await.expect("generation"), 1);
        assert_eq!(escrow::load_state(&device.boxed).await.expect("state"), Some(before.clone()));
        assert_eq!(*shares.delivered.lock().expect("delivered"), vec![1], "no share of the new key left");
        assert!(shares.revoked.lock().expect("revoked").is_empty(), "no old share revoked");
        assert_eq!(device.escrow_of(&lost.words).await.generation, 2, "the new words open their escrow");
        let pending = waiting(&device).await;
        assert!(pending.waits());
        assert_eq!(lost.token, pending.address);

        // The start and the hourly pass leave the words waiting, and do
        // not try them on the lock.
        assert!(!resume(&env).await.expect("resume"));
        assert!(waiting(&device).await.waits());

        // Asked again: the same words, once more.
        let again = prepare(&env, PIN, false).await.expect("shown again");
        assert_eq!((again.words.as_str(), again.token.as_str()), (lost.words.as_str(), lost.token.as_str()));
        assert_eq!(device.objects().len(), 2, "no third escrow");

        // «Я записал».
        let confirmed = confirm(&env, &lost.token, None).await.expect("confirmed");
        assert_eq!(confirmed.generation, 2);
        assert!(opens_the_lock(&device, &lost.words).await, "the new words open the lock");
        assert!(!opens_the_lock(&device, &first.words).await, "the old ones do not");
        assert_eq!(
            escrow::load_rk(&device.boxed).await.expect("rk"),
            Some(RecoveryKey::from_words(&lost.words).expect("rk"))
        );
        assert_eq!(device.objects(), vec![pending.address.clone()], "the old escrow is gone");
        assert_eq!(*shares.delivered.lock().expect("delivered"), vec![1, 2]);
        assert_eq!(*shares.revoked.lock().expect("revoked"), vec![1]);
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        // Said twice (the first answer was lost): the same answer; a
        // token of other words is not the key in force.
        assert_eq!(confirm(&env, &lost.token, None).await.expect("again").generation, 2);
        let other = confirm(&env, &before.address, None).await.expect_err("the old words are not in force");
        assert_eq!(other.code, words::REISSUE_NOT_PREPARED);
        device.db.close().await;
    }

    /// Row 134, M1: the app is closed on the card of the words and started
    /// again. The words wait in the box, and with them the wrap of the
    /// lock as the key row will store it — without a word of the twelve —
    /// so the confirmation needs no secret after a restart. A wrong secret
    /// shows nothing and changes nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_prepared_wait_through_a_restart_of_the_app() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        let pending = waiting(&device).await;
        // What is kept is what the key row will store — the vault, a salt
        // and the lock key wrapped — and no field for the words.
        let wrap = serde_json::to_value(pending.wrap.as_ref().expect("the wrap is kept")).expect("json");
        let mut fields: Vec<&str> = wrap.as_object().expect("an object").keys().map(String::as_str).collect();
        fields.sort_unstable();
        assert_eq!(fields, ["salt_b64", "vault_id", "wrapped"]);
        assert!(!wrap.to_string().contains(shown.words.as_str()));
        assert!(!resume(&env).await.expect("the start"));

        assert!(prepare(&env, "0000", false).await.is_err(), "a wrong secret shows nothing");
        assert!(opens_the_lock(&device, &first.words).await);
        // The process that showed the words is gone; nothing was in its
        // memory that the confirmation needs.
        confirm(&env, &shown.token, None).await.expect("confirmed without the secret");
        assert!(opens_the_lock(&device, &shown.words).await);

        // A wrong secret brought by the confirmation confirms nothing.
        let next = prepare(&env, PIN, false).await.expect("prepared");
        assert!(confirm(&env, &next.token, Some("0000")).await.is_err());
        assert!(waiting(&device).await.waits(), "the person's word is not written on a wrong secret");
        assert!(opens_the_lock(&device, &shown.words).await);
        confirm(&env, &next.token, Some(PIN)).await.expect("confirmed with the secret");
        assert!(opens_the_lock(&device, &next.words).await);
        device.db.close().await;
    }

    /// Row 134: the words prepared are given up. Their escrow is deleted —
    /// they open nothing — and the old words were in force all along; the
    /// next reissue makes other words. A delete the storage refuses is
    /// tried again by the pass, and until it is answered no new words are
    /// prepared: a third escrow would push out one of the two (B1).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_given_up_open_nothing_and_the_old_ones_stand() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let before = escrow::load_state(&device.boxed).await.expect("state").expect("written");
        assert!(!cancel(&env, None).await.expect("nothing waits"));

        let shown = prepare(&env, PIN, false).await.expect("prepared");
        let address = waiting(&device).await.address;
        let other = cancel(&env, Some(&before.address)).await.expect_err("not the words that wait");
        assert_eq!(other.code, words::REISSUE_NOT_PREPARED);
        assert!(waiting(&device).await.waits());
        *device.vstore.fail_delete.lock().expect("fail") = true;
        assert!(cancel(&env, Some(&shown.token)).await.expect("given up"));
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert_eq!(load_retired(&device.boxed).await.expect("retired").len(), 1, "the delete is owed");
        let refused = prepare(&env, PIN, false).await.expect_err("no third escrow");
        assert_eq!(refused.code, words::ESCROW_NOT_RETIRED);
        assert_eq!(device.objects().len(), 2, "nothing was written");
        *device.vstore.fail_delete.lock().expect("fail") = false;
        assert_eq!(retire(&env).await.expect("the pass"), 0);
        assert_eq!(device.objects(), vec![before.address.clone()], "the escrow of the words given up is gone");
        assert!(marks_of(&device.boxed).iter().all(|m| m.address != address), "and the mark of their key");
        assert!(opens_the_lock(&device, &first.words).await, "the old words open the lock");
        assert_eq!(escrow::load_state(&device.boxed).await.expect("state"), Some(before));
        assert!(shares.revoked.lock().expect("revoked").iter().all(|g| *g != 1), "no share of the key in force is revoked");
        let gone = confirm(&env, &shown.token, None).await.expect_err("the words given up are not confirmed");
        assert_eq!(gone.code, words::REISSUE_NOT_PREPARED);

        let next = prepare(&env, PIN, false).await.expect("prepared anew");
        assert_ne!(next.words, shown.words);
        device.db.close().await;
    }

    /// Row 134, M1: a confirmation that cannot end — the trusted people
    /// did not take the shares — stays confirmed: the person said the
    /// words are written down. The old words are in force meanwhile; the
    /// pass carries the confirmation on to its end, and nothing is taken
    /// back on the way.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_that_cannot_end_yet_stays_confirmed_and_is_carried_on() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");

        *shares.fail.lock().expect("fail") = true;
        let e = confirm(&env, &shown.token, None).await.expect_err("the shares did not go");
        assert_eq!(e.code, code::TRANSPORT);
        assert!(waiting(&device).await.confirmed(), "the person's word is kept");
        assert!(shares.revoked.lock().expect("revoked").is_empty(), "nothing is taken back");
        assert!(opens_the_lock(&device, &first.words).await, "the old words are in force");
        assert!(opens_an_escrow(&device, &shown.words).await, "the words shown open their escrow");
        // The pass tries, and fails the same way.
        assert!(resume(&env).await.is_err());
        assert!(waiting(&device).await.confirmed());
        // Nothing else is issued meanwhile; the same words are shown.
        assert_eq!(prepare(&env, PIN, false).await.expect("shown again").words, shown.words);
        assert_eq!(prepare(&env, PIN, true).await.err().map(|e| e.code).as_deref(), Some(words::REISSUE_PENDING));

        *shares.fail.lock().expect("fail") = false;
        assert!(resume(&env).await.expect("the pass ends it"));
        assert!(opens_the_lock(&device, &shown.words).await, "the new words are in force");
        assert!(!opens_the_lock(&device, &first.words).await);
        assert_eq!(*shares.delivered.lock().expect("delivered"), vec![1, 2]);
        assert_eq!(*shares.revoked.lock().expect("revoked"), vec![1], "only the old key's shares are revoked");
        assert_eq!(device.objects(), vec![shown.token.clone()]);
        device.db.close().await;
    }

    /// Row 134, M1 (b): «Done» was pressed and the process died before
    /// step 6 — on a phone a wait for acks is long enough to be killed in.
    /// The start does not take the confirmation back: it puts the words
    /// in force, without the secret of the lock (the wrap is in the box).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_the_process_died_in_is_finished_by_the_next_start() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        // As the confirmation leaves the box before step 5: the person's
        // word, and nothing made of it yet.
        let mut pending = waiting(&device).await;
        pending.stage = Stage::Confirming;
        save_pending(&device.boxed, &pending).await.expect("pending");

        assert!(resume(&env).await.expect("the start"));
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert!(opens_the_lock(&device, &shown.words).await, "the words the person confirmed are in force");
        assert!(!opens_the_lock(&device, &first.words).await);
        assert_eq!(*shares.delivered.lock().expect("delivered"), vec![1, 2]);
        assert_eq!(*shares.revoked.lock().expect("revoked"), vec![1]);
        assert_eq!(device.objects(), vec![shown.token.clone()]);
        device.db.close().await;
    }

    /// Row 134: a confirmation under way is given up only by the person.
    /// The shares that left are revoked — tried again by the pass when the
    /// revoke does not go (m3) — and only then the escrow of the words
    /// goes (round 3, m2: until the revoke went the trusted people may
    /// hold shares of these words alone, and what they put together must
    /// open the account); the old words stand.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_under_way_is_taken_back_only_by_the_person() {
        let device = Device::new(true).await;
        let shares = FailingRevoke::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let before = escrow::load_state(&device.boxed).await.expect("state").expect("written");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        *shares.fail_deliver.lock().expect("fail") = true;
        confirm(&env, &shown.token, None).await.expect_err("the shares did not go");

        // The revoke does not go at first: it stays owed.
        *shares.fail_revoke.lock().expect("fail") = true;
        assert!(cancel(&env, Some(&shown.token)).await.expect("given up"));
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        let retired = load_retired(&device.boxed).await.expect("retired");
        assert_eq!(retired.len(), 1);
        assert!(!retired[0].deleted && !retired[0].revoked, "the revoke is owed, and the escrow stays for it");
        assert!(opens_an_escrow(&device, &shown.words).await, "what the shares put together still opens the account");
        assert_eq!(retire(&env).await.expect("the pass"), 1);
        assert!(opens_an_escrow(&device, &shown.words).await);
        *shares.fail_revoke.lock().expect("fail") = false;
        assert_eq!(retire(&env).await.expect("the pass"), 0);
        assert_eq!(*shares.revoked.lock().expect("revoked"), vec![2]);
        assert_eq!(device.objects(), vec![before.address.clone()]);
        assert!(opens_the_lock(&device, &first.words).await);
        assert!(!opens_an_escrow(&device, &shown.words).await);
        device.db.close().await;
    }

    /// Shares whose delivery and revoke fail when told to.
    #[derive(Default)]
    struct FailingRevoke {
        fail_deliver: Mutex<bool>,
        fail_revoke: Mutex<bool>,
        revoked: Mutex<Vec<u32>>,
    }

    impl ShareDelivery for FailingRevoke {
        fn deliver<'a>(&'a self, _rk: &'a RecoveryKey, _generation: u32, _floor: u32) -> SeamFuture<'a, ()> {
            let fail = *self.fail_deliver.lock().expect("fail");
            Box::pin(async move {
                if fail {
                    return Err(CloudError::new("transport", "the relay is away"));
                }
                Ok(())
            })
        }
        fn revoke(&self, generation: u32) -> SeamFuture<'_, ()> {
            let fail = *self.fail_revoke.lock().expect("fail");
            Box::pin(async move {
                if fail {
                    return Err(CloudError::new("transport", "the relay is away"));
                }
                self.revoked.lock().expect("revoked").push(generation);
                Ok(())
            })
        }
    }

    /// Row 134: between the two steps the key in force was dealt anew (the
    /// pass of this device, another device): the generation the words
    /// were prepared under is used. The confirmation moves the reissue
    /// above it and writes the escrow of the words again before a share
    /// leaves — a generation is never used twice.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_goes_above_a_deal_made_since_the_words_were_prepared() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        assert_eq!(shown.generation, 2);
        // The key in force dealt anew, twice: its generation is 3 now.
        let old = RecoveryKey::from_words(&first.words).expect("rk");
        escrow::note_top(&device.boxed, 3).await.expect("top");
        escrow::save_rk(&device.boxed, &old, 3).await.expect("dealt anew");

        let confirmed = confirm(&env, &shown.token, None).await.expect("confirmed");
        assert_eq!(confirmed.generation, 4, "above every one used");
        assert_eq!(*shares.delivered.lock().expect("delivered"), vec![1, 4]);
        assert_eq!(device.escrow_of(&shown.words).await.generation, 4, "the escrow names it");
        assert_eq!(escrow::load_generation(&device.boxed).await.expect("generation"), 4);
        assert!(opens_the_lock(&device, &shown.words).await);
        device.db.close().await;
    }

    /// Row 134, M2: a confirmation names the words the screen showed.
    /// Words prepared for one purpose and asked for the other («for the
    /// trusted people») were never confirmed: they are given up and new
    /// ones made — and a confirmation that still names the first ones puts
    /// nothing in force. A first issue goes by the same two steps, and a
    /// confirmation with nothing prepared and no key says so.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_puts_in_force_only_the_words_it_names() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        let e = confirm(&env, "", None).await.expect_err("nothing prepared");
        assert_eq!(e.code, words::REISSUE_NOT_PREPARED);

        let shown = first_prepare(&env, PIN, false, false).await.expect("prepared");
        assert_eq!(escrow::load_rk(&device.boxed).await.expect("rk"), None, "no key in force yet");
        assert_eq!(first_prepare(&env, PIN, false, false).await.expect("shown again").words, shown.words);
        let for_people = first_prepare(&env, PIN, true, false).await.expect("for the trusted people");
        assert_ne!(for_people.words, shown.words);
        assert_eq!(device.objects(), vec![for_people.token.clone()], "the escrow of the first words is gone");

        // The screen still shows the first words and the person presses
        // «Done» on them.
        let stale = confirm(&env, &shown.token, None).await.expect_err("not the words that wait");
        assert_eq!(stale.code, words::REISSUE_NOT_PREPARED);
        assert!(waiting(&device).await.waits(), "the words that wait are not confirmed by it");
        assert!(!opens_the_lock(&device, &for_people.words).await, "and are not in force");

        confirm(&env, &for_people.token, None).await.expect("confirmed");
        assert!(opens_the_lock(&device, &for_people.words).await);
        assert_eq!(
            escrow::load_rk(&device.boxed).await.expect("rk"),
            Some(RecoveryKey::from_words(&for_people.words).expect("rk"))
        );
        device.db.close().await;
    }

    // ── B1: vstore keeps two escrows of an account ───────────────────────

    /// B1, scenario 1, two devices of one account at one vstore. A has
    /// words in force and new ones prepared. B knows of no key: its first
    /// issue is refused — the storage holds an escrow of the account — and
    /// writes nothing. Issued on purpose (`anyway`) with no room, B's
    /// words are handed out and nothing is written or pushed out (round
    /// 4: nothing of another set goes before the person confirms); B
    /// gives them up and all is as it was. Then a third escrow written
    /// without a word, as an app before the words writes, makes vstore
    /// drop the newer of A's two, the one of the words that wait. A's
    /// pass replaces nothing to put it back (round 3, B2) and leaves the
    /// words to their confirmation; the confirmation finds no room
    /// either, stays confirmed and says why. Once the other escrow is
    /// gone it is carried on: the escrow is written anew and seen stored
    /// before the old one goes, and the confirmed words open the account.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_confirmed_open_the_account_whatever_another_device_wrote_meanwhile() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        let first = first_setup(&env_a, PIN, false).await.expect("first");
        let shown = prepare(&env_a, PIN, false).await.expect("prepared");
        assert_eq!(a.objects().len(), 2);

        let b = Device::at(a.vstore.clone(), true).await;
        let env_b = b.env(&NoShares);
        let refused = first_prepare(&env_b, PIN, false, false).await.expect_err("issued elsewhere");
        assert_eq!(refused.code, words::ISSUED_ELSEWHERE);
        assert!(load_pending(&b.boxed).await.expect("pending").is_none());
        assert!(opens_an_escrow(&a, &first.words).await && opens_an_escrow(&a, &shown.words).await, "nothing was written");

        // On purpose, with no room: the words are handed out, nothing is
        // written and nothing pushed out; given up, all is as it was.
        let other = first_prepare(&env_b, PIN, false, true).await.expect("issued anyway");
        assert!(waiting(&b).await.no_room);
        assert!(!opens_an_escrow(&b, &other.words).await, "left to the confirmation");
        assert!(opens_an_escrow(&a, &first.words).await && opens_an_escrow(&a, &shown.words).await, "nothing was pushed out");
        assert!(!tend(&env_a).await.expect("the pass"), "the escrow of the words that wait stands");
        cancel(&env_b, Some(&other.token)).await.expect("B gives up");
        assert!(opens_an_escrow(&a, &first.words).await && opens_an_escrow(&a, &shown.words).await);

        // A third escrow written without a word, as an app before the
        // words writes: it pushes out the words that wait.
        let other = "ab".repeat(32);
        b.store.put(&other, &[1; 64]).await.expect("written");
        assert!(opens_an_escrow(&a, &first.words).await, "the words in force keep their escrow");
        assert!(!opens_an_escrow(&a, &shown.words).await, "the words that wait lost theirs");
        // The pass of A pushes nothing out to put it back, and tries once.
        let full = tend(&env_a).await.expect_err("no room");
        assert_eq!(full.code, words::ESCROW_FULL);
        assert!(waiting(&a).await.no_room);
        let written = a.vstore.count("PUT");
        assert!(!tend(&env_a).await.expect("the pass"));
        assert_eq!(a.vstore.count("PUT"), written, "left to the confirmation");
        assert!(opens_an_escrow(&a, &first.words).await && a.objects().contains(&other), "nothing was pushed out");

        // A confirms on an address that holds nothing: no room, nothing
        // is put in force, and the reissue says why it waits.
        let full = confirm(&env_a, &shown.token, None).await.expect_err("no room");
        assert_eq!(full.code, words::ESCROW_FULL);
        let pending = load_pending(&a.boxed).await.expect("pending").expect("confirmed");
        assert!(pending.confirmed());
        assert_eq!(pending.stuck.as_deref(), Some(words::ESCROW_FULL));
        assert!(opens_the_lock(&a, &first.words).await && opens_an_escrow(&a, &first.words).await);
        assert!(a.objects().contains(&other));

        // The other escrow goes: the pass of A carries the confirmation on.
        b.store.delete(&other).await.expect("deleted");
        assert!(resume(&env_a).await.expect("carried on"));
        assert!(opens_an_escrow(&a, &shown.words).await, "the confirmed words open the account");
        assert!(opens_the_lock(&a, &shown.words).await);
        assert!(!opens_an_escrow(&a, &first.words).await, "the old escrow is gone");
        a.db.close().await;
        b.db.close().await;
    }

    // ── Round 3: two devices and the two escrows of an account ──────────

    /// The hourly pass as the app makes it (`recovery::settle_reissue`):
    /// a confirmation carried on, the retired escrows, and, while words
    /// wait, the look at the escrow in force and at theirs.
    async fn pass(device: &Device, env: &Env<'_>) {
        let _ = resume(env).await;
        let _ = retire(env).await;
        if load_pending(&device.boxed).await.expect("pending").is_some_and(|p| p.waits()) {
            let _ = device.check().await;
            let _ = tend(env).await;
        }
    }

    /// Round 3, B2. A and B hold the same words. B prepares new ones and
    /// the card is left. A cannot issue beside the two escrows without the
    /// person's word (`escrow_full`, nothing written); on that word the
    /// words are handed out and still nothing is written (round 4), and
    /// A confirms: its new escrow replaces the one of B's waiting words,
    /// never the one in force, and the old escrow is deleted. B's passes then
    /// push nothing out, day after day: its escrow in force is gone and
    /// another one of the account stands, so B learns that its words were
    /// replaced, writes no escrow of them again and gives up the words
    /// that waited. A's words open their escrow all along, and A reissues
    /// as ever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_device_never_pushes_out_the_words_confirmed_on_the_first() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        let first = first_setup(&env_a, PIN, false).await.expect("first");
        let b = Device::at(a.vstore.clone(), true).await;
        b.restored(&first.words).await;
        let env_b = b.env(&NoShares);
        let left = prepare(&env_b, PIN, false).await.expect("prepared on B");

        let full = prepare(&env_a, PIN, false).await.expect_err("two escrows stand");
        assert_eq!(full.code, words::ESCROW_FULL);
        assert!(load_pending(&a.boxed).await.expect("pending").is_none(), "no words are handed out");
        assert!(opens_an_escrow(&a, &first.words).await && opens_an_escrow(&a, &left.words).await, "nothing was pushed out");

        let new = prepare_anyway(&env_a, PIN, false).await.expect("issued anew on the person's word");
        assert!(waiting(&a).await.no_room);
        assert!(
            opens_an_escrow(&a, &first.words).await && opens_an_escrow(&a, &left.words).await,
            "nothing goes before the person confirms"
        );
        confirm(&env_a, &new.token, None).await.expect("confirmed");
        assert_eq!(a.objects(), vec![new.token.clone()]);

        for day in 0..3 {
            pass(&b, &env_b).await;
            let _ = b.check().await;
            assert!(opens_an_escrow(&a, &new.words).await, "day {day}: the words in force keep their escrow");
            assert_eq!(a.objects(), vec![new.token.clone()], "day {day}: B wrote nothing back");
        }
        assert!(load_pending(&b.boxed).await.expect("pending").is_none(), "the words that waited on B are given up");
        assert!(escrow::replaced_elsewhere(&b.boxed).await.expect("state"), "B knows its words were replaced");
        let refused = prepare(&env_b, PIN, false).await.expect_err("replaced elsewhere");
        assert_eq!(refused.code, words::ISSUED_ELSEWHERE);
        assert_eq!(a.objects(), vec![new.token.clone()]);

        let next = reissue(&env_a, PIN, false).await.expect("A reissues as ever");
        pass(&b, &env_b).await;
        let _ = b.check().await;
        assert_eq!(a.objects(), vec![next.token.clone()]);
        assert!(opens_an_escrow(&a, &next.words).await);
        a.db.close().await;
        b.db.close().await;
    }

    /// Round 3, B2 (2): the person comes back to the card on B after A
    /// replaced the words. The confirmation puts nothing in force — the
    /// words were made to replace what is in force no more — and they are
    /// given up; the refusal is the one the screen offers «issue anew» on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_that_waited_while_the_words_in_force_were_replaced_are_not_confirmed() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        let first = first_setup(&env_a, PIN, false).await.expect("first");
        let b = Device::at(a.vstore.clone(), true).await;
        b.restored(&first.words).await;
        let env_b = b.env(&NoShares);
        let left = prepare(&env_b, PIN, false).await.expect("prepared on B");
        let new = prepare_anyway(&env_a, PIN, false).await.expect("anew on A");
        confirm(&env_a, &new.token, None).await.expect("confirmed on A");

        let refused = confirm(&env_b, &left.token, None).await.expect_err("replaced meanwhile");
        assert_eq!(refused.code, words::ISSUED_ELSEWHERE);
        assert!(load_pending(&b.boxed).await.expect("pending").is_none());
        assert_eq!(a.objects(), vec![new.token.clone()], "nothing of B is written");
        assert!(opens_an_escrow(&a, &new.words).await);
        a.db.close().await;
        b.db.close().await;
    }

    /// Round 3, B2 (3): what a device does when its escrow is gone. With
    /// nothing else of the account in the storage it writes it again (the
    /// storage lost it). With another escrow there it does not: its words
    /// were replaced on another device, the state says so, a reissue is
    /// refused with `issued_elsewhere`, and no look writes anything — until
    /// an escrow stands at its address again (another device that holds
    /// the same words wrote it), or the person issues anew here: those
    /// words stand beside the other device's until they are confirmed,
    /// and are the account's one set from then on (round 4).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_whose_escrow_is_gone_asks_whether_its_words_are_still_the_accounts() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        let first = first_setup(&env_a, PIN, false).await.expect("first");
        let old = escrow::load_state(&a.boxed).await.expect("state").expect("written").address;
        let b = Device::at(a.vstore.clone(), true).await;
        b.restored(&first.words).await;
        let env_b = b.env(&NoShares);

        // Lost by the storage: nothing else stands, it is written again.
        let kept = a.vstore.objects.lock().expect("objects").remove(&old).expect("there");
        assert!(b.check().await.expect("written again"));
        assert!(opens_an_escrow(&b, &first.words).await);
        assert!(!escrow::replaced_elsewhere(&b.boxed).await.expect("state"));

        // Replaced on A.
        let new = reissue(&env_a, PIN, false).await.expect("reissued on A");
        assert!(!b.check().await.expect("the look"), "nothing is written");
        assert!(escrow::replaced_elsewhere(&b.boxed).await.expect("state"));
        assert_eq!(b.objects(), vec![new.token.clone()]);
        assert!(!b.check().await.expect("the look"));
        assert!(!crate::overwritten::refresh(&b.sources(), &b.store, &b.boxed, false).await.expect("any write"));
        assert_eq!(b.objects(), vec![new.token.clone()]);
        let refused = prepare(&env_b, PIN, false).await.expect_err("replaced");
        assert_eq!(refused.code, words::ISSUED_ELSEWHERE);
        // And no share of words without an escrow leaves for anybody.
        let refused = crate::overwritten::refresh_announcing(&b.sources(), &b.store, &b.boxed, 2, 3, false).await.expect_err("replaced");
        assert_eq!(refused.code, words::ISSUED_ELSEWHERE);
        assert_eq!(b.objects(), vec![new.token.clone()]);

        // An escrow stands at the address again: the key is the account's.
        a.vstore.objects.lock().expect("objects").insert(old.clone(), kept);
        b.check().await.expect("the look");
        assert!(!escrow::replaced_elsewhere(&b.boxed).await.expect("state"));
        a.vstore.objects.lock().expect("objects").remove(&old);
        assert!(!b.check().await.expect("the look"));
        assert!(escrow::replaced_elsewhere(&b.boxed).await.expect("state"));

        // Issued anew on the person's word: nothing of A goes before
        // the person confirms.
        let anew = prepare_anyway(&env_b, PIN, false).await.expect("anew on B");
        assert!(opens_an_escrow(&b, &anew.words).await && opens_an_escrow(&a, &new.words).await, "nothing of A was pushed out");
        // Nor by the pass that writes a lost escrow of the waiting words
        // again: only a confirmation says the word that replaces.
        a.vstore.objects.lock().expect("objects").remove(&anew.token);
        assert!(tend(&env_b).await.expect("the pass"));
        assert!(opens_an_escrow(&b, &anew.words).await && opens_an_escrow(&a, &new.words).await, "written again beside it");
        // Confirmed: one set of words per account, the last confirmed.
        confirm(&env_b, &anew.token, None).await.expect("confirmed");
        assert!(!escrow::replaced_elsewhere(&b.boxed).await.expect("state"));
        assert_eq!(b.objects(), vec![anew.token.clone()]);
        assert!(opens_an_escrow(&b, &anew.words).await);
        // A learns it at its next look, and writes nothing back.
        assert!(!a.check().await.expect("the look of A"));
        assert!(escrow::replaced_elsewhere(&a.boxed).await.expect("state"));
        assert_eq!(b.objects(), vec![anew.token.clone()]);
        a.db.close().await;
        b.db.close().await;
    }

    /// Round 3, B2 (1), and round 4, B1, on one device: beside the escrow
    /// in force and those of other devices — two of them here, three
    /// records in all, as a storage holds after a replacement that failed
    /// — no words are handed out and nothing is written. On the person's
    /// word to issue anew the words are handed out, and still nothing is
    /// written or replaced: no pass writes, and a cancel leaves every
    /// escrow as it was. Only the confirmation replaces: every other
    /// escrow goes, however many, and the one in force once the lock is
    /// under the new words.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_words_are_handed_out_beside_two_escrows_without_the_persons_word() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        for other in ["ab", "cd"] {
            device.vstore.objects.lock().expect("objects").insert(other.repeat(32), vec![1; 64]);
        }
        let before = device.objects();
        assert_eq!(before.len(), 3);

        let full = prepare(&env, PIN, false).await.expect_err("two escrows stand");
        assert_eq!(full.code, words::ESCROW_FULL);
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert_eq!(device.objects(), before, "nothing was written or pushed out");

        let shown = prepare_anyway(&env, PIN, false).await.expect("issued anew");
        assert_eq!(device.objects(), before, "nothing is written or replaced before the person confirms");
        let pending = waiting(&device).await;
        assert!(pending.waits() && pending.no_room && pending.anyway);
        let written = device.vstore.count("PUT");
        assert!(!tend(&env).await.expect("the pass"));
        assert!(!resume(&env).await.expect("the start"));
        assert_eq!(device.vstore.count("PUT"), written, "no pass writes it");
        assert!(cancel(&env, Some(&shown.token)).await.expect("given up"));
        assert_eq!(device.objects(), before, "a cancel loses nothing of anybody");

        let shown = prepare_anyway(&env, PIN, false).await.expect("issued anew");
        assert_eq!(device.objects(), before);
        confirm(&env, &shown.token, None).await.expect("confirmed");
        assert_eq!(device.objects(), vec![shown.token.clone()], "one set of words: every other escrow went");
        assert!(opens_an_escrow(&device, &shown.words).await && opens_the_lock(&device, &shown.words).await);
        assert!(!opens_the_lock(&device, &first.words).await);
        device.db.close().await;
    }

    // ── Round 4: one set of words per account, the last one confirmed ───

    /// Round 4, B1. Two sets of words stand for one account, as builds
    /// before this round left them: R in force on A (its paper is lost)
    /// and Q in force on C (the only paper there is). A reissues: no
    /// room. «Issue anew» hands the words out and writes nothing: Q opens
    /// the account while the card is open, after a cancel, and after the
    /// app died on the card and came back (the start, the passes of both
    /// devices). Only the confirmation replaces: the escrow of Q goes
    /// with the write of the new one, the one of R once the lock is under
    /// the new words. C then learns that its words were replaced, writes
    /// nothing back and is refused a reissue.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_issued_anew_replace_those_of_another_device_only_once_confirmed() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        let r = first_setup(&env_a, PIN, false).await.expect("R on A");
        let r_bytes = a.vstore.objects.lock().expect("objects").get(&r.token).cloned().expect("there");
        let c = Device::at(a.vstore.clone(), true).await;
        let env_c = c.env(&NoShares);
        let q = first_setup(&env_c, PIN, false).await.expect("Q on C");
        // As a build before the round left the account: both sets stand.
        a.vstore.objects.lock().expect("objects").insert(r.token.clone(), r_bytes);
        let both = a.objects();
        assert_eq!(both.len(), 2);
        assert!(opens_an_escrow(&a, &r.words).await && opens_an_escrow(&c, &q.words).await);

        let full = prepare(&env_a, PIN, false).await.expect_err("two escrows stand");
        assert_eq!(full.code, words::ESCROW_FULL);

        // Issued anew, and the person closes the card.
        let n = prepare_anyway(&env_a, PIN, false).await.expect("issued anew");
        assert_eq!(a.objects(), both, "nothing is written or replaced before the person confirms");
        assert!(cancel(&env_a, Some(&n.token)).await.expect("given up"));
        assert_eq!(a.objects(), both, "a cancel loses nothing of anybody");
        assert!(opens_an_escrow(&c, &q.words).await);

        // Issued anew, and the app dies on the card: the start, and the
        // passes of both devices.
        let n = prepare_anyway(&env_a, PIN, false).await.expect("issued anew");
        assert!(!resume(&env_a).await.expect("the start"));
        for _ in 0..2 {
            pass(&a, &env_a).await;
            pass(&c, &env_c).await;
            let _ = c.check().await;
        }
        assert_eq!(a.objects(), both, "words that wait replace nothing");
        assert!(opens_an_escrow(&c, &q.words).await && opens_the_lock(&a, &r.words).await);
        assert!(!escrow::replaced_elsewhere(&c.boxed).await.expect("state"));
        assert!(waiting(&a).await.waits());

        // The person confirms: the new words are the account's one set.
        confirm(&env_a, &n.token, None).await.expect("confirmed");
        assert_eq!(a.objects(), vec![n.token.clone()], "one set of words");
        assert!(opens_an_escrow(&a, &n.words).await && opens_the_lock(&a, &n.words).await);
        assert!(!opens_an_escrow(&c, &q.words).await && !opens_an_escrow(&a, &r.words).await);

        // C learns it, and writes nothing back, day after day.
        for day in 0..2 {
            assert!(!c.check().await.expect("the look of C"), "day {day}");
            pass(&c, &env_c).await;
            assert_eq!(a.objects(), vec![n.token.clone()], "day {day}: C wrote nothing back");
        }
        assert!(escrow::replaced_elsewhere(&c.boxed).await.expect("state"));
        let refused = prepare(&env_c, PIN, false).await.expect_err("replaced elsewhere");
        assert_eq!(refused.code, words::ISSUED_ELSEWHERE);
        a.db.close().await;
        c.db.close().await;
    }

    /// Round 4, B1 (2): an old escrow whose `DELETE` is not answered yet
    /// stands beside the one in force of A. A device that holds no words
    /// (signed in by the key) issues anew: there is no room, and its
    /// escrow is not written in place of A's fresh one — nothing is
    /// written at all. Confirmed while the storage cannot remove the
    /// others, the words are not put in force: the confirmation stays
    /// under way and says why. Their escrow is stored by then (round 5:
    /// seen at once, whatever the answer said), so the words are the
    /// account's and are not given up; the write is made again until
    /// the storage says that every other escrow went. It ends once the
    /// storage can; then A learns that its words were replaced and
    /// writes nothing back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_without_words_that_issues_anew_never_pushes_out_the_escrow_in_force_of_another() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        first_setup(&env_a, PIN, false).await.expect("first");
        *a.vstore.fail_delete.lock().expect("fail") = true;
        let fresh = reissue(&env_a, PIN, false).await.expect("reissued on A");
        let both = a.objects();
        assert_eq!(both.len(), 2, "the old escrow waits for its delete");

        let c = Device::at(a.vstore.clone(), true).await;
        let env_c = c.env(&NoShares);
        let anew = first_prepare(&env_c, PIN, false, true).await.expect("issued anew on C");
        assert_eq!(a.objects(), both, "nothing is written in place of the words in force of A");
        assert!(opens_an_escrow(&a, &fresh.words).await);
        assert!(waiting(&c).await.no_room);

        // Confirmed, and the storage cannot remove what stands: never
        // «in force» over a set that still stands.
        let e = confirm(&env_c, &anew.token, None).await.expect_err("the others stand");
        let pending = waiting(&c).await;
        assert!(pending.confirmed() && !pending.committed);
        assert_eq!(pending.stuck.as_deref(), Some(e.code.as_str()));
        assert_eq!(escrow::load_rk(&c.boxed).await.expect("rk"), None, "not in force");
        assert!(!opens_the_lock(&c, &anew.words).await);
        assert!(opens_an_escrow(&a, &fresh.words).await, "the words of A open the account still");
        assert!(pending.replaced && !pending.swept, "stored, and the others are not known gone");
        assert!(opens_an_escrow(&c, &anew.words).await);
        assert_eq!(cancel(&env_c, None).await.expect_err("not given up").code, words::REISSUE_PENDING);
        assert_eq!(resume(&env_c).await.expect_err("the others still stand").code, e.code);
        assert!(!waiting(&c).await.swept);

        *a.vstore.fail_delete.lock().expect("fail") = false;
        assert!(resume(&env_c).await.expect("carried on"));
        assert_eq!(c.objects(), vec![anew.token.clone()], "one set of words");
        assert!(opens_the_lock(&c, &anew.words).await && opens_an_escrow(&c, &anew.words).await);
        assert!(!a.check().await.expect("the look of A"));
        assert!(escrow::replaced_elsewhere(&a.boxed).await.expect("state"));
        assert_eq!(c.objects(), vec![anew.token.clone()], "A writes nothing back");
        a.db.close().await;
        c.db.close().await;
    }

    /// Round 4, B1 (3): no write of this crate goes without a word of
    /// what it knows. The escrow of a key that was never written (the box
    /// holds the key and no state of a write) replaces nothing beside two
    /// that stand: it is refused, and written once there is room.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_escrow_never_written_replaces_nothing_beside_two_that_stand() {
        let device = Device::new(true).await;
        for other in ["ab", "cd"] {
            device.vstore.objects.lock().expect("objects").insert(other.repeat(32), vec![1; 64]);
        }
        let before = device.objects();
        let rk = RecoveryKey::generate().expect("rk");
        escrow::save_rk(&device.boxed, &rk, 1).await.expect("rk");

        let full = crate::overwritten::refresh(&device.sources(), &device.store, &device.boxed, true).await.expect_err("no room");
        assert_eq!(full.code, words::ESCROW_FULL);
        assert_eq!(device.objects(), before, "nothing was written or replaced");

        device.vstore.objects.lock().expect("objects").remove(&"cd".repeat(32));
        assert!(crate::overwritten::refresh(&device.sources(), &device.store, &device.boxed, true).await.expect("written"));
        assert!(device.objects().contains(&"ab".repeat(32)) && opens_an_escrow(&device, &rk.words()).await);
        device.db.close().await;
    }

    /// Round 4, m3: an escrow in force that is merely not in the storage
    /// (one answer of a `HEAD`) is not «replaced on another device». Words
    /// that wait are not given up for it: the escrow in force is written
    /// again, by the pass and by the confirmation; what cannot be written
    /// is an error that gives nothing up and leaves the write owed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_that_wait_are_not_given_up_for_an_escrow_in_force_the_storage_lost() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");

        device.vstore.objects.lock().expect("objects").remove(&first.token);
        tend(&env).await.expect("the pass");
        assert!(waiting(&device).await.waits(), "the words still wait");
        assert!(opens_an_escrow(&device, &first.words).await, "the escrow in force was written again");
        assert!(!escrow::replaced_elsewhere(&device.boxed).await.expect("state"));

        device.vstore.objects.lock().expect("objects").remove(&first.token);
        *device.vstore.refuse_put.lock().expect("refuse") = true;
        confirm(&env, &shown.token, None).await.expect_err("the storage takes no write");
        assert!(waiting(&device).await.waits(), "not given up, and not confirmed");
        assert!(escrow::write_owed(&device.boxed).await.expect("state"), "the escrow in force is owed its write");
        *device.vstore.refuse_put.lock().expect("refuse") = false;

        confirm(&env, &shown.token, None).await.expect("confirmed");
        assert!(opens_the_lock(&device, &shown.words).await && opens_an_escrow(&device, &shown.words).await);
        assert_eq!(device.objects(), vec![shown.token.clone()]);
        device.db.close().await;
    }

    /// Round 4, m4: a device that learnt its words were replaced owes its
    /// escrow no write — whatever owed one on the way to learning it —
    /// and asks nothing of the storage between the daily looks.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_whose_words_were_replaced_asks_nothing_of_the_storage_between_the_looks() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        let first = first_setup(&env_a, PIN, false).await.expect("first");
        let b = Device::at(a.vstore.clone(), true).await;
        b.restored(&first.words).await;
        let env_b = b.env(&NoShares);
        prepare(&env_b, PIN, false).await.expect("prepared on B");
        let new = prepare_anyway(&env_a, PIN, false).await.expect("anew on A");
        confirm(&env_a, &new.token, None).await.expect("confirmed on A");

        // The pass of B finds its escrow gone, owes it a write, looks,
        // and learns that another one took its place.
        assert!(!tend(&env_b).await.expect("the pass"));
        assert!(load_pending(&b.boxed).await.expect("pending").is_none(), "the words that waited are given up");
        assert!(escrow::replaced_elsewhere(&b.boxed).await.expect("state"));
        assert!(!escrow::write_owed(&b.boxed).await.expect("state"), "no write is owed to an address nothing is written at");
        let asked = b.vstore.requests.lock().expect("requests").len();
        for _ in 0..3 {
            assert!(!crate::overwritten::refresh(&b.sources(), &b.store, &b.boxed, false).await.expect("no write"));
        }
        assert_eq!(b.vstore.requests.lock().expect("requests").len(), asked, "nothing is asked of the storage");
        assert_eq!(a.objects(), vec![new.token.clone()]);
        a.db.close().await;
        b.db.close().await;
    }

    /// Round 4, m5: the write owed to the escrow in force is written down
    /// before the unfinished words are given up. A start that dies in
    /// between finds the reissue again; it never leaves an escrow in
    /// force that nothing looks at until the daily pass.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_escrow_in_force_is_owed_its_write_before_unfinished_words_are_given_up() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        first_setup(&env, PIN, false).await.expect("first");
        prepare(&env, PIN, false).await.expect("prepared");
        let mut pending = waiting(&device).await;
        pending.stage = Stage::UnderWay;
        save_pending(&device.boxed, &pending).await.expect("as the death left it");

        // The start dies while it gives the words up.
        *device.boxed.fail_put.lock().expect("fail") = Some(KEY_RETIRED.to_string());
        tidy(&env).await.expect_err("died while giving up");
        assert!(escrow::write_owed(&device.boxed).await.expect("state"), "owed already");
        assert!(load_pending(&device.boxed).await.expect("pending").is_some(), "the reissue is found again");
        assert!(tidy(&env).await.expect("the next start"));
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert!(escrow::write_owed(&device.boxed).await.expect("state"));
        device.db.close().await;
    }

    /// Round 3, M1: a storage that does not know the words of a `PUT`
    /// (before 0.4.2) drops the newer escrow for a third address — here
    /// the one in force, written after another device's. The pass that
    /// writes the escrow of the waiting words again looks at the one in
    /// force after it, writes that again, and leaves the waiting words to
    /// their confirmation: the words in force never stay without an
    /// escrow, and the two are not written over each other every hour.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn on_a_storage_before_the_words_the_pass_leaves_the_words_in_force_their_escrow() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let in_force = escrow::load_state(&device.boxed).await.expect("state").expect("written").address;
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        // Another device's escrow took the place of the waiting one, and
        // is older than the one in force as the storage counts.
        {
            let mut objects = device.vstore.objects.lock().expect("objects");
            objects.remove(&shown.token);
            objects.insert("ab".repeat(32), vec![1; 64]);
            *device.vstore.order.lock().expect("order") = vec!["ab".repeat(32), in_force.clone()];
        }
        *device.vstore.before_the_words.lock().expect("old") = true;

        let e = tend(&env).await.expect_err("no room for both");
        assert_eq!(e.code, words::ESCROW_NOT_STORED);
        assert!(opens_an_escrow(&device, &first.words).await, "the escrow in force was written again");
        let pending = waiting(&device).await;
        assert!(pending.waits() && pending.no_room, "the words wait for their confirmation");
        let written = device.vstore.count("PUT");
        assert!(!tend(&env).await.expect("the next pass"));
        device.check().await.expect("the look");
        assert_eq!(device.vstore.count("PUT"), written, "nothing is written over every hour");
        assert!(opens_an_escrow(&device, &first.words).await);
        device.db.close().await;
    }

    /// Round 3, M1 (2): the process died between the `PUT` of the new
    /// escrow and the look at the one in force, which the storage dropped
    /// for it. The next start gives the unfinished words up and owes the
    /// escrow in force a write: the next write of any kind puts it back,
    /// not only the daily look.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_given_up_after_a_death_at_their_write_owe_the_escrow_in_force_a_write() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let in_force = escrow::load_state(&device.boxed).await.expect("state").expect("written").address;
        prepare(&env, PIN, false).await.expect("prepared");
        let mut pending = waiting(&device).await;
        pending.stage = Stage::UnderWay;
        save_pending(&device.boxed, &pending).await.expect("as the death left it");
        device.vstore.objects.lock().expect("objects").remove(&in_force);

        assert!(tidy(&env).await.expect("the start"));
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert!(crate::overwritten::refresh(&device.sources(), &device.store, &device.boxed, false).await.expect("the next write"));
        assert!(opens_an_escrow(&device, &first.words).await);
        device.db.close().await;
    }

    /// Shares during whose delivery the storage loses the escrow at
    /// `lost` and takes no write any more.
    struct Losing {
        vstore: Arc<FakeVstore>,
        lost: Mutex<Option<String>>,
    }

    impl ShareDelivery for Losing {
        fn deliver<'a>(&'a self, _rk: &'a RecoveryKey, _generation: u32, _floor: u32) -> SeamFuture<'a, ()> {
            if let Some(lost) = self.lost.lock().expect("lost").take() {
                self.vstore.objects.lock().expect("objects").remove(&lost);
                *self.vstore.refuse_put.lock().expect("refuse") = true;
            }
            Box::pin(async { Ok(()) })
        }
        fn revoke(&self, _generation: u32) -> SeamFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    /// Round 3, m3: the escrow of the new words is looked at once more
    /// after the wait for the trusted people, before the lock changes. One
    /// the storage lost meanwhile is written again first; while that
    /// cannot be done step 6 is not made — the old words stay in force —
    /// and the confirmation is carried on later.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_escrow_lost_while_the_people_were_waited_for_is_written_again_before_the_lock_changes() {
        let device = Device::new(true).await;
        let shares = Losing { vstore: device.vstore.clone(), lost: Mutex::new(None) };
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        *shares.lost.lock().expect("lost") = Some(shown.token.clone());

        confirm(&env, &shown.token, None).await.expect_err("the escrow is gone and cannot be written");
        assert!(opens_the_lock(&device, &first.words).await, "the lock did not change");
        assert!(!opens_the_lock(&device, &shown.words).await);
        assert!(waiting(&device).await.confirmed());
        assert!(opens_an_escrow(&device, &first.words).await);

        *device.vstore.refuse_put.lock().expect("refuse") = false;
        assert!(resume(&env).await.expect("carried on"));
        assert!(opens_an_escrow(&device, &shown.words).await && opens_the_lock(&device, &shown.words).await);
        device.db.close().await;
    }

    /// Round 3, m3 (2): past the point of no return the old escrow is
    /// deleted only once the new one is seen stored. One the storage lost
    /// is written again first; while that fails the old escrow stays, and
    /// goes with the pass that sees the new one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_old_escrow_goes_only_once_the_new_one_is_seen_stored() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        // As a confirmation leaves the box and the lock after step 6.
        let mut pending = waiting(&device).await;
        device.lock.recovery_store_wrap_v2(pending.wrap.as_ref().expect("a wrap")).await.expect("step 6");
        pending.stage = Stage::Confirming;
        pending.committed = true;
        save_pending(&device.boxed, &pending).await.expect("pending");
        device.vstore.objects.lock().expect("objects").remove(&shown.token);
        *device.vstore.refuse_put.lock().expect("refuse") = true;

        assert!(resume(&env).await.expect("finished"));
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert!(opens_an_escrow(&device, &first.words).await, "the old escrow stays while the new one is not stored");
        assert_eq!(load_retired(&device.boxed).await.expect("retired").len(), 1);

        *device.vstore.refuse_put.lock().expect("refuse") = false;
        assert_eq!(retire(&env).await.expect("the pass"), 0);
        assert_eq!(device.objects(), vec![shown.token.clone()]);
        assert!(opens_an_escrow(&device, &shown.words).await);
        device.db.close().await;
    }

    /// Round 3, m7: the process died between step 6 and its mark — the key
    /// row opens with the new words, the box still says «confirming». The
    /// next start stores the same wrap again (the row is of the same key),
    /// asks no secret and finishes: the new words are in force, the old
    /// escrow is gone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_that_died_after_the_lock_changed_is_finished_by_the_next_start() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        let mut pending = waiting(&device).await;
        pending.stage = Stage::Confirming;
        save_pending(&device.boxed, &pending).await.expect("the person's word");
        device.lock.recovery_store_wrap_v2(pending.wrap.as_ref().expect("a wrap")).await.expect("step 6");
        assert!(opens_the_lock(&device, &shown.words).await && !waiting(&device).await.committed);

        assert!(resume(&env).await.expect("the start"));
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert_eq!(
            escrow::load_rk(&device.boxed).await.expect("rk"),
            Some(RecoveryKey::from_words(&shown.words).expect("rk"))
        );
        assert!(opens_the_lock(&device, &shown.words).await && !opens_the_lock(&device, &first.words).await);
        assert_eq!(device.objects(), vec![shown.token.clone()]);
        assert_eq!(*shares.revoked.lock().expect("revoked"), vec![1], "only the old shares");
        device.db.close().await;
    }

    /// Round 3, m7 (2): the same death, and the person presses «Cancel».
    /// The words are in force by the key row — the row is asked once, on
    /// the person's word — so nothing is given up: the reissue is
    /// finished, the escrow of the new words stays, and the answer says
    /// that nothing was taken back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_in_force_by_the_key_row_are_not_given_up_by_a_cancel() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        let mut pending = waiting(&device).await;
        pending.stage = Stage::Confirming;
        save_pending(&device.boxed, &pending).await.expect("the person's word");
        device.lock.recovery_store_wrap_v2(pending.wrap.as_ref().expect("a wrap")).await.expect("step 6");

        assert!(!cancel(&env, Some(&shown.token)).await.expect("nothing to take back"));
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert!(opens_an_escrow(&device, &shown.words).await, "the words the lock opens with keep their escrow");
        assert!(!opens_an_escrow(&device, &first.words).await);
        assert_eq!(
            escrow::load_rk(&device.boxed).await.expect("rk"),
            Some(RecoveryKey::from_words(&shown.words).expect("rk"))
        );
        assert!(shares.revoked.lock().expect("revoked").iter().all(|g| *g == 1), "the new shares are not revoked");
        device.db.close().await;
    }

    /// Round 3, m4: why a confirmation did not end is kept in the reissue
    /// for the screen — a word of the transport, which the pass gets over
    /// by itself, or one that needs the person, as the secret of the lock
    /// asked again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn why_a_confirmation_waits_is_kept_for_the_screen() {
        let device = Device::new(true).await;
        let shares = Shares::default();
        let env = device.env(&shares);
        first_setup(&env, PIN, false).await.expect("first");
        let shown = prepare(&env, PIN, false).await.expect("prepared");
        assert_eq!(waiting(&device).await.stuck, None);

        *shares.fail.lock().expect("fail") = true;
        confirm(&env, &shown.token, None).await.expect_err("the relay is away");
        assert_eq!(waiting(&device).await.stuck.as_deref(), Some("transport"));

        // The wrap is of no use any more: the secret is asked again.
        *shares.fail.lock().expect("fail") = false;
        let mut pending = waiting(&device).await;
        pending.wrap = None;
        save_pending(&device.boxed, &pending).await.expect("pending");
        let e = resume(&env).await.expect_err("the secret is needed");
        assert_eq!(e.code, words::REISSUE_SECRET_NEEDED);
        assert_eq!(waiting(&device).await.stuck.as_deref(), Some(words::REISSUE_SECRET_NEEDED));

        confirm(&env, &shown.token, Some(PIN)).await.expect("with the secret");
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        device.db.close().await;
    }

    /// B1, scenario 2: the old escrow of an earlier reissue is still in
    /// vstore (its `DELETE` failed) beside the escrow in force. A third
    /// address would push out the newer of the two — the one in force — so
    /// no new words are prepared until the old one is deleted; the words
    /// in force open their escrow all along.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_words_are_prepared_while_an_old_escrow_is_not_deleted() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        first_setup(&env, PIN, false).await.expect("first");
        *device.vstore.fail_delete.lock().expect("fail") = true;
        let second = reissue(&env, PIN, false).await.expect("reissued");
        assert_eq!(device.objects().len(), 2, "the old escrow stays, retired");

        let refused = prepare(&env, PIN, false).await.expect_err("no third escrow");
        assert_eq!(refused.code, words::ESCROW_NOT_RETIRED);
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert!(opens_an_escrow(&device, &second.words).await, "the words in force open their escrow");

        *device.vstore.fail_delete.lock().expect("fail") = false;
        let third = prepare(&env, PIN, false).await.expect("prepared");
        assert_eq!(device.objects().len(), 2);
        assert!(opens_an_escrow(&device, &second.words).await && opens_an_escrow(&device, &third.words).await);
        device.db.close().await;
    }

    /// B1: a storage of a version that does not know the word «keep»
    /// drops the newer of two escrows for a third — here the one in force,
    /// beside an older record of another device. The first step sees that
    /// the escrow in force is gone: it gives the new words up, writes the
    /// escrow in force again and hands out nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_escrow_in_force_a_storage_dropped_is_written_again_and_no_words_are_handed_out() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        let first = first_setup(&env, PIN, false).await.expect("first");
        // An older record of the account, of another device's words (a
        // record put there by hand is older than every one written).
        device.vstore.objects.lock().expect("objects").insert("ab".repeat(32), vec![1; 64]);
        *device.vstore.before_the_words.lock().expect("old") = true;

        let refused = prepare(&env, PIN, false).await.expect_err("the escrow in force was dropped");
        assert_eq!(refused.code, words::ESCROW_NOT_STORED);
        assert!(load_pending(&device.boxed).await.expect("pending").is_none());
        assert!(opens_an_escrow(&device, &first.words).await, "the words in force open their escrow again");
        assert!(opens_the_lock(&device, &first.words).await);
        device.db.close().await;
    }

    /// m4: a lock that cannot tell whether the words of a reissue found
    /// being made open it is no «they do not»: nothing is undone on it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lock_that_cannot_tell_undoes_nothing() {
        let device = Device::new(true).await;
        let env = device.env(&NoShares);
        first_setup(&env, PIN, false).await.expect("first");
        prepare(&env, PIN, false).await.expect("prepared");
        // As a build before the two steps left it under way.
        let mut pending = waiting(&device).await;
        pending.stage = Stage::UnderWay;
        save_pending(&device.boxed, &pending).await.expect("pending");
        device.db.close().await;

        assert!(tidy(&env).await.is_err(), "the data file does not answer");
        assert!(load_pending(&device.boxed).await.expect("pending").is_some(), "nothing was undone");
        assert_eq!(device.objects().len(), 2, "its escrow stands");
    }

    fn marks_of(boxed: &MemoryBox) -> Vec<escrow::ShareMark> {
        let bytes = boxed.values.lock().expect("values").get(escrow::KEY_SHARES).cloned().expect("marks");
        serde_json::from_slice(&bytes).expect("json")
    }

    /// Finding 9 of the re-review: reissues rolled back drop the marks of
    /// their keys, and the mark of the key in force is never the one that
    /// gives way — eight rolled-back reissues leave the hybrid key its mark.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rolled_back_reissues_never_push_out_the_mark_of_the_key_in_force() {
        let y = Device::with_pq().await;
        y.pq().hold(1, PQS);
        first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let address = y.state().await.address;
        crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true).await.expect("announce");
        escrow::mark_sent_hybrid(&y.boxed, &address).await.expect("sent");
        let failing = Shares { fail: Mutex::new(true), ..Shares::default() };
        for _ in 0..9 {
            assert!(reissue(&y.env(&failing), PIN, false).await.is_err(), "rolled back");
        }
        let marks = marks_of(&y.boxed);
        assert_eq!(marks.iter().map(|m| m.address.as_str()).collect::<Vec<_>>(), [address.as_str()], "{marks:?}");
        assert!(escrow::shares_hybrid(&y.boxed, &address).await.expect("hybrid"));
        // Nine other keys marked (retired ones): the oldest of them go.
        for n in 0..9u8 {
            escrow::mark_new_key(&y.boxed, &format!("{n:02x}").repeat(32), escrow::NewKey::Classical).await.expect("mark");
        }
        let marks = marks_of(&y.boxed);
        assert_eq!(marks.len(), 8);
        assert!(escrow::shares_hybrid(&y.boxed, &address).await.expect("hybrid"), "the key in force stays");
        y.db.close().await;
    }

    /// N2 of the second re-review: a device to be confirmed under a hybrid
    /// key whose escrow carries a secret older than the record reads it
    /// once (each read is a card «someone has your 12 words» on every
    /// device of the owner) and not again for the same record and object,
    /// whatever the checks; a new record reads it again. A secret that
    /// fails on its way to the messenger is not read again at once either.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stale_secret_under_a_hybrid_key_is_read_once_for_a_record() {
        let y = Device::with_pq().await;
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let address = y.state().await.address;
        crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true).await.expect("announce");
        escrow::mark_sent_hybrid(&y.boxed, &address).await.expect("sent");
        *y.pq().secret.lock().expect("secret") = None;
        y.pq().confirm_needed(2);
        let gets = || y.vstore.count("GET");
        let before = gets();
        for _ in 0..3 {
            assert_eq!(word_of(y.refresh().await).as_deref(), Some(veydan_shell::seams::pq_code::NEEDS_CONFIRM));
            let _ = y.check().await;
        }
        assert_eq!(gets(), before + 1, "read once");
        y.pq().confirm_needed(3);
        let _ = y.refresh().await;
        assert_eq!(gets(), before + 2, "a new record reads it again");

        // On its way to the messenger the secret fails: not read again.
        let x = y.beside(true).await;
        x.restored(&issued.words).await;
        *x.pq().secret.lock().expect("secret") = None;
        x.pq().confirm_needed(1);
        *x.pq().adopt_fails.lock().expect("fails") = true;
        let before = x.vstore.count("GET");
        for _ in 0..3 {
            assert!(x.refresh().await.is_err());
        }
        assert_eq!(x.vstore.count("GET"), before + 1, "no read again at once after a failure");
        y.db.close().await;
        x.db.close().await;
    }

    /// Round 8 of the review of the branch, 6: two devices with the same
    /// words; one dealt shares under a higher generation and wrote its
    /// escrow. The other, at its daily look, takes that generation and does
    /// not write its own older one over it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_takes_the_higher_generation_another_wrote_under_the_same_words() {
        let y = Device::with_pq().await;
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let x = y.beside(true).await;
        x.restored(&issued.words).await;
        let rk = RecoveryKey::from_words(&issued.words).expect("rk");
        escrow::save_rk(&y.boxed, &rk, 5).await.expect("dealt higher");
        assert!(y.refresh().await.expect("refresh"), "the escrow under 5");
        crate::overwritten::refresh(&x.sources(), &x.store, &x.boxed, true).await.expect("look");
        assert_eq!(escrow::load_generation(&x.boxed).await.expect("generation"), 5);
        assert_eq!(y.escrow_of(&issued.words).await.generation, 5, "not written over with 1");
        y.db.close().await;
        x.db.close().await;
    }

    /// Third review, 10: a secret that failed on its way to the messenger
    /// is read again at once when the object at the address or the record
    /// of the account changed (a `HEAD` tells, no `GET`); with neither, an
    /// hour after the failure, then two, and so on up to a day.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_secret_is_read_again_for_a_new_object_or_record_and_after_a_growing_wait() {
        let y = Device::with_pq().await;
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let x = y.beside(true).await;
        x.restored(&issued.words).await;
        *x.pq().secret.lock().expect("secret") = None;
        x.pq().confirm_needed(1);
        *x.pq().adopt_fails.lock().expect("fails") = true;
        let gets = || x.vstore.count("GET");
        let before = gets();
        assert!(x.refresh().await.is_err());
        assert!(x.refresh().await.is_err());
        assert_eq!(gets(), before + 1, "not again at once");
        x.pq().confirm_needed(2);
        assert!(x.refresh().await.is_err());
        assert_eq!(gets(), before + 2, "a new record reads it again");
        assert!(x.refresh().await.is_err());
        assert_eq!(gets(), before + 2);
        y.pq().hold(2, PQS_NEXT);
        assert!(y.refresh().await.expect("refresh"), "another device writes a new object");
        assert!(x.refresh().await.is_err());
        assert_eq!(gets(), before + 3, "a new object reads it again");
        // The time of the failure moved back, as the clock moves on.
        let x = &x;
        let back = |secs: u64| async move {
            let s = x.state().await;
            let at = s.pq_tried_at.expect("tried");
            escrow::save_state(&x.boxed, &EscrowState { pq_tried_at: Some(at - secs), ..s }).await.expect("state");
        };
        back(3_601).await;
        assert!(x.refresh().await.is_err());
        assert_eq!(gets(), before + 4, "an hour after the first failure");
        back(3_601).await;
        assert!(x.refresh().await.is_err());
        assert_eq!(gets(), before + 4, "the second failure waits two hours");
        back(3_600).await;
        assert!(x.refresh().await.is_err());
        assert_eq!(gets(), before + 5);
        y.db.close().await;
        x.db.close().await;
    }

    /// Third review, 9: the write a restore with a classical answer owes is
    /// paid by a `PUT` alone. Another hand puts the very fields again (an
    /// object of another sha256, the same plaintext): reading it pays
    /// nothing, and the write is still made.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_write_a_classical_answer_owes_is_paid_only_by_a_put() {
        let y = Device { pq: Some(crate::escrow::testing::FakePq::default()), ..Device::new(false).await };
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let address = y.state().await.address;
        crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true).await.expect("announce");
        escrow::mark_sent_hybrid(&y.boxed, &address).await.expect("sent");
        let c = y.beside(false).await;
        c.restored_with(&issued.words, &escrow::ClassicalAnswers { indexes: vec![3], k: 2 }).await;
        assert!(c.refresh().await.expect("refresh"), "the write owed");
        assert!(!c.refresh().await.expect("refresh"), "paid");
        escrow::write_once_more(&c.boxed, &address).await.expect("owed again");
        let rk = RecoveryKey::from_words(&issued.words).expect("rk");
        let (_, same) = c.plain_of(&issued.words).await;
        let body = escrow::seal_plain(&rk, &same).await.expect("sealed");
        c.store.put(&address, &body).await.expect("the same fields again");
        assert!(c.refresh().await.expect("refresh"), "an object read with the same fields pays nothing");
        assert!(!c.refresh().await.expect("refresh"), "paid by the put");
        y.db.close().await;
        c.db.close().await;
    }

    /// N9 of the second re-review: the mark of the Recovery Key in the box
    /// stays whatever the count, also before any state of its escrow.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_mark_of_the_key_in_the_box_never_gives_way() {
        let boxed = MemoryBox::default();
        let rk = RecoveryKey::generate().expect("rk");
        escrow::save_rk(&boxed, &rk, 1).await.expect("rk");
        let address = escrow::address_of_key(&rk).expect("address");
        escrow::mark_new_key(&boxed, &address, escrow::NewKey::Hybrid { worded: true }).await.expect("mark");
        for n in 0..9u8 {
            escrow::mark_new_key(&boxed, &format!("{n:02x}").repeat(32), escrow::NewKey::Classical).await.expect("mark");
        }
        assert!(marks_of(&boxed).iter().any(|m| m.address == address));
    }

    /// Finding 6 of the re-review: the count of classical answers is per
    /// device. Y counted one (below k) and kept the secret out; C restores
    /// with another one and only reads `pq: null`. When Y reads an object
    /// without the secret that another device wrote, its «answers» become
    /// «shares»: the escrow that carried the secret is called exposed, on
    /// the safe side. C is a real restore (N1 of the second re-review): the
    /// same identity, vault, lock and numbers as Y, so the plaintext it
    /// would write is Y's to the byte — the restore with a classical answer
    /// still makes it write once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn answers_counted_here_become_shares_once_another_device_writes_the_escrow_without_the_secret() {
        let y = Device { pq: Some(crate::escrow::testing::FakePq::default()), ..Device::new(false).await };
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let address = y.state().await.address;
        crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true).await.expect("announce");
        escrow::mark_sent_hybrid(&y.boxed, &address).await.expect("sent");
        let one = |index: u8| escrow::ClassicalAnswers { indexes: vec![index], k: 2 };
        escrow::mark_answered_classically(&y.boxed, &address, &one(1)).await.expect("mark");
        assert!(y.refresh().await.expect("refresh"));
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), None);
        assert!(!escrow::exposed_to_shares(&y.boxed, &address).await.expect("exposed"), "one is below k");

        let c = y.beside(false).await;
        c.restored_with(&issued.words, &one(3)).await;
        assert!(c.refresh().await.expect("refresh"), "C writes its own object");
        let (_, written) = y.plain_of(&issued.words).await;
        assert_eq!(escrow::fingerprint_of(&written), y.state().await.fingerprint, "the same plaintext as Y's");
        assert!(!escrow::exposed_to_shares(&c.boxed, &address).await.expect("exposed"), "C never carried");

        y.check().await.expect("check");
        assert_eq!(
            escrow::shares_withhold(&y.boxed, &address).await.expect("withhold"),
            Some(escrow::WITHHELD_SHARES)
        );
        assert!(escrow::exposed_to_shares(&y.boxed, &address).await.expect("exposed"), "Y says it");
        y.db.close().await;
        c.db.close().await;
    }

    /// Rule of point 3, the set all hybrid. Every share of the words left
    /// hybrid: the escrow keeps the secret beside the numbers, D25 has
    /// nothing to refuse though the escrow carried the secret, and a
    /// device that restores from it learns the same from the escrow
    /// itself and keeps the secret there too. One share that comes back
    /// classically to a restore turns the words classical for good: the
    /// secret leaves the escrow (`answers`), the status calls the old
    /// object exposed, and the device that set the people up learns it
    /// from the escrow (`pq: null`) and keeps the secret out as well.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_set_all_hybrid_keeps_the_secret_in_the_escrow_until_a_share_comes_back_classically() {
        let y = Device::with_pq().await;
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let address = y.state().await.address;
        assert!(escrow::carried_at(&y.boxed, &address).await.expect("carried"));

        // The set all hybrid, under a key whose escrow carried the secret.
        assert!(crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true)
            .await
            .expect("a hybrid set is not refused"));
        let (version, plain) = y.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, Some((1, PQS)), (2, 3)));
        assert_eq!(y.state().await.pq_withheld, None);
        // The set under way: the secret that stood there stays.
        assert!(!escrow::shares_hybrid(&y.boxed, &address).await.expect("hybrid"));
        assert_eq!(escrow::shares_withhold(&y.boxed, &address).await.expect("withhold"), None);
        // Its last share left (`Social::send_shares`).
        escrow::mark_sent_hybrid(&y.boxed, &address).await.expect("sent");
        assert!(escrow::shares_hybrid(&y.boxed, &address).await.expect("hybrid"));
        assert_eq!(escrow::shares_withhold(&y.boxed, &address).await.expect("withhold"), None);
        assert!(!escrow::exposed_to_shares(&y.boxed, &address).await.expect("exposed"));
        // A set with one classical share is refused under the same words.
        let refused = crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, false).await;
        assert_eq!(word_of(refused).as_deref(), Some(escrow::words::REISSUE_FIRST));
        assert!(escrow::shares_hybrid(&y.boxed, &address).await.expect("hybrid"), "the refusal marks nothing");

        // X restores from that escrow: the secret beside the numbers is
        // the word of its writer that every share went hybrid.
        let x = y.beside(false).await;
        x.restored(&issued.words).await;
        assert!(escrow::shares_hybrid(&x.boxed, &address).await.expect("hybrid"));
        x.refresh().await.expect("refresh");
        assert_eq!(carried(&x.plain_of(&issued.words).await.1), Some((1, PQS)));

        // A share came back to X's restore in a NIP-44 wrap: one, below
        // the threshold — the secret leaves, the old object is not called
        // exposed (R4); the same share again in another request counts
        // once; a second one makes k.
        let one = |index: u8| escrow::ClassicalAnswers { indexes: vec![index], k: 2 };
        escrow::mark_answered_classically(&x.boxed, &address, &one(1)).await.expect("mark");
        assert_eq!(
            escrow::shares_withhold(&x.boxed, &address).await.expect("withhold"),
            Some(escrow::WITHHELD_ANSWERS)
        );
        assert!(!escrow::exposed_to_shares(&x.boxed, &address).await.expect("exposed"));
        escrow::mark_answered_classically(&x.boxed, &address, &one(1)).await.expect("mark");
        assert!(!escrow::exposed_to_shares(&x.boxed, &address).await.expect("exposed"));
        escrow::mark_answered_classically(&x.boxed, &address, &one(3)).await.expect("mark");
        assert!(escrow::exposed_to_shares(&x.boxed, &address).await.expect("exposed"));
        assert!(x.refresh().await.expect("refresh"));
        let (version, plain) = x.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (2, 3)));
        assert_eq!(x.state().await.pq_withheld.as_deref(), Some(escrow::WITHHELD_ANSWERS));

        // Y reads the object without the secret: classical from then on,
        // and no later word of its own lifts it.
        y.check().await.expect("check");
        assert!(!escrow::shares_hybrid(&y.boxed, &address).await.expect("hybrid"));
        assert!(escrow::shares_withhold(&y.boxed, &address).await.expect("withhold").is_some());
        escrow::mark_set(&y.boxed, &address, true).await.expect("mark");
        assert!(!escrow::shares_hybrid(&y.boxed, &address).await.expect("hybrid"), "classical is for good");
        reset_of_a_mismatch(&y.db, &y.lock).await;
        y.refresh().await.expect("refresh");
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), None);
        for device in [y, x] {
            device.db.close().await;
        }
    }

    /// Rule of point 3, the set not all hybrid: one share in a NIP-44 wrap
    /// and the escrow is written without the secret, as before task 5б;
    /// the mark says why, and a later all-hybrid set does not lift it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_classical_share_keeps_the_secret_out_for_good() {
        let y = Device::with_pq().await;
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let address = y.state().await.address;
        assert!(crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, false)
            .await
            .expect("announce"));
        y.pq().hold(1, PQS);
        reset_of_a_mismatch(&y.db, &y.lock).await;
        assert!(y.refresh().await.expect("refresh"));
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), None);
        assert_eq!(y.state().await.pq_withheld.as_deref(), Some(escrow::WITHHELD_SHARES));
        assert!(crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true)
            .await
            .is_ok());
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), None, "the earlier share is out");
        assert_eq!(
            escrow::classical_at(&y.boxed, &address).await.expect("classical").as_deref(),
            Some(escrow::WITHHELD_SHARES)
        );
        y.db.close().await;
    }

    /// Finding 10 of the re-review: a device to be confirmed reissues the
    /// words even when every trusted person has a key record: it cannot
    /// put the secret in, so the new key is a classical one from its first
    /// byte (`pq: null`, nothing carried) rather than a refusal.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_to_be_confirmed_reissues_classical_words_when_every_trusted_person_has_a_key() {
        let y = Device::with_pq().await;
        first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        y.people_set_up(2, 3).await;
        y.pq().confirm_needed(1);
        let issued = reissue(&y.env(&Formed(Ok(Some(true)))), PIN, false).await.expect("reissue");
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), None);
        let address = y.state().await.address;
        let mark = marks_of(&y.boxed).into_iter().find(|m| m.address == address).expect("mark");
        assert!(mark.issued && !mark.hybrid && !mark.carried, "{mark:?}");
        assert_eq!(mark.classical.as_deref(), Some(escrow::WITHHELD_SHARES));
        y.db.close().await;
    }

    /// Point 4: a reissue to hybrid. Words classical for their shares; the
    /// trusted people in place all have a key record now: the new key is
    /// marked hybrid before its escrow is sealed, the escrow carries the
    /// secret again, and the status of the new words says nothing is
    /// withheld. A set with someone without a key record gets new words
    /// without the secret, and relays that do not answer refuse the
    /// reissue before anything is made.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reissue_to_hybrid_carries_the_secret_again() {
        let y = Device::with_pq().await;
        first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        y.people_set_up(2, 3).await;
        y.pq().hold(1, PQS);
        reset_of_a_mismatch(&y.db, &y.lock).await;
        assert!(y.refresh().await.expect("refresh"));
        assert_eq!(y.state().await.pq_withheld.as_deref(), Some(escrow::WITHHELD_SHARES));

        let before = asked(&y);
        let silent = reissue(&y.env(&Formed(Err(code::TRANSPORT))), PIN, false).await;
        assert_eq!(word_of(silent).as_deref(), Some(code::TRANSPORT));
        assert_eq!(asked(&y).2, before.2, "nothing was written");

        let classical = reissue(&y.env(&Formed(Ok(Some(false)))), PIN, false).await.expect("reissue");
        assert_eq!(carried(&y.plain_of(&classical.words).await.1), None);
        assert_eq!(y.state().await.pq_withheld.as_deref(), Some(escrow::WITHHELD_SHARES));

        let hybrid = reissue(&y.env(&Formed(Ok(Some(true)))), PIN, false).await.expect("reissue");
        assert_eq!(carried(&y.plain_of(&hybrid.words).await.1), Some((1, PQS)));
        let address = y.state().await.address;
        assert_eq!(y.state().await.pq_withheld, None);
        assert!(escrow::shares_hybrid(&y.boxed, &address).await.expect("hybrid"));
        let mark = marks_of(&y.boxed).into_iter().find(|m| m.address == address).expect("mark");
        assert!(mark.issued && mark.hybrid && mark.carried && mark.classical.is_none());
        y.db.close().await;
    }

    /// Marks of a build from before the count of the wraps: a key whose
    /// shares went out is classical, whatever else the mark says; a key
    /// none of whose shares went out stays as it was.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn marks_of_before_the_count_of_the_wraps_are_classical() {
        let boxed = MemoryBox::default();
        let old = serde_json::json!([
            { "address": "aa", "issued": true },
            { "address": "bb", "issued": true, "hybrid": true },
            { "address": "cc", "issued": false, "carried": true },
        ]);
        boxed.put(escrow::KEY_SHARES, old.to_string().as_bytes()).await.expect("put");
        for address in ["aa", "bb"] {
            assert!(!escrow::shares_hybrid(&boxed, address).await.expect("hybrid"));
            assert_eq!(
                escrow::shares_withhold(&boxed, address).await.expect("withhold"),
                Some(escrow::WITHHELD_SHARES)
            );
        }
        assert_eq!(escrow::shares_withhold(&boxed, "cc").await.expect("withhold"), None);
        // Written back in the form of now, the version as it was: only a
        // mark this build makes says 1.
        escrow::mark_carried(&boxed, "dd").await.expect("mark");
        let v = |address: &str| marks_of(&boxed).into_iter().find(|m| m.address == address).map(|m| m.v);
        assert_eq!([v("aa"), v("bb"), v("cc"), v("dd")], [Some(0), Some(0), Some(0), Some(1)]);
        assert_eq!(
            marks_of(&boxed).iter().find(|m| m.address == "bb").and_then(|m| m.classical.clone()).as_deref(),
            Some(escrow::WITHHELD_SHARES)
        );
        // «Not issued» of an older build proves nothing (R1): a set all
        // hybrid makes that key a classical one; of this build, a hybrid one.
        escrow::mark_set(&boxed, "cc", true).await.expect("mark");
        escrow::mark_sent_hybrid(&boxed, "cc").await.expect("sent");
        assert_eq!(escrow::classical_at(&boxed, "cc").await.expect("classical").as_deref(), Some(escrow::WITHHELD_SHARES));
        escrow::mark_set(&boxed, "dd", true).await.expect("mark");
        escrow::mark_sent_hybrid(&boxed, "dd").await.expect("sent");
        assert!(escrow::shares_hybrid(&boxed, "dd").await.expect("hybrid"));
    }

    /// R6: a device to be confirmed writes nothing under a key whose
    /// shares all went hybrid (`pq_needs_confirm`): its `pq: null` would
    /// make the key a classical one for every reader. The refusal comes
    /// after the look (finding 2): here the escrow carries an older
    /// generation than the record, nothing to take, so the refresh still
    /// refuses. Under a classical key it writes `pq: null` as before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_to_be_confirmed_writes_nothing_under_a_hybrid_key() {
        let y = Device::with_pq().await;
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let address = y.state().await.address;
        crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true).await.expect("announce");
        escrow::mark_sent_hybrid(&y.boxed, &address).await.expect("sent");
        y.pq().confirm_needed(2);
        let recovery = veydan_recovery::RecoveryParams { k: 2, n: 3, generation: 1 };
        let base = escrow::gather(&y.sources(), 1, recovery).await.expect("gather");
        let refused = escrow::plain_of(&y.sources(), &y.boxed, &address, base.clone(), false).await;
        assert_eq!(refused.err().map(|e| e.code).as_deref(), Some(veydan_shell::seams::pq_code::NEEDS_CONFIRM));
        assert_eq!(word_of(y.refresh().await).as_deref(), Some(veydan_shell::seams::pq_code::NEEDS_CONFIRM));
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), Some((1, PQS)), "the escrow as it was");

        escrow::mark_answered_classically(&y.boxed, &address, &escrow::ClassicalAnswers { indexes: vec![1], k: 2 })
            .await
            .expect("classical");
        let plain = escrow::plain_of(&y.sources(), &y.boxed, &address, base, false).await.expect("plain");
        assert!(plain.pq.is_none() && plain.sealed_off);
        y.db.close().await;
    }

    /// Finding 2: under a hybrid key a device to be confirmed still looks
    /// at its escrow, and takes the secret of the record's generation
    /// another device wrote there: the refresh ends with it a holder.
    /// Only what it would write itself is refused, after the look.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_to_be_confirmed_under_a_hybrid_key_still_takes_the_secret_of_its_escrow() {
        let y = Device::with_pq().await;
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let address = y.state().await.address;
        crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true).await.expect("announce");
        escrow::mark_sent_hybrid(&y.boxed, &address).await.expect("sent");
        // The secret made anew (generation 2) lies in the escrow; this
        // device no longer holds it and is to be confirmed.
        let newer = [0x5a; 32];
        y.pq().hold(2, newer);
        assert!(y.refresh().await.expect("refresh"));
        *y.pq().secret.lock().expect("secret") = None;
        y.pq().confirm_needed(2);
        y.refresh().await.expect("the look takes the secret");
        assert_eq!(*y.pq().secret.lock().expect("secret"), Some((2, newer)), "a holder again");
        assert_eq!(carried(&y.plain_of(&issued.words).await.1), Some((2, newer)));
        y.db.close().await;
    }

    /// R1: a set made by a released build — trusted people in the box,
    /// an escrow state, no mark at all — and then every share sent again
    /// hybrid (the daily check, a person replaced): the old NIP-44 shares
    /// still rebuild the key, so the escrow stays `pq: null` for good. The
    /// same for a key nothing is known of (`Unknown`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_set_of_a_released_build_stays_classical_whatever_leaves_hybrid_after() {
        for trustees_in_the_box in [true, false] {
            let y = Device::with_pq().await;
            let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
            let address = y.state().await.address;
            if trustees_in_the_box {
                y.people_set_up(2, 3).await;
            }
            // The released build kept no marks.
            y.boxed.delete(escrow::KEY_SHARES).await.expect("no marks");
            let unknown = if trustees_in_the_box { escrow::Shares::Issued } else { escrow::Shares::Unknown };
            assert_eq!(escrow::shares_of(&y.boxed, &address).await.expect("shares"), unknown);
            // The update: the account gets the secret.
            y.pq().hold(1, PQS);
            reset_of_a_mismatch(&y.db, &y.lock).await;
            y.refresh().await.expect("refresh");
            assert_eq!(carried(&y.plain_of(&issued.words).await.1), None);
            // Every share again, all hybrid: announced, sent, written.
            crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true).await.expect("announce");
            escrow::mark_sent_hybrid(&y.boxed, &address).await.expect("sent");
            y.refresh().await.expect("refresh");
            let (version, plain) = y.plain_of(&issued.words).await;
            assert_eq!((version, carried(&plain)), (2, None), "trustees in the box: {trustees_in_the_box}");
            assert!(!escrow::shares_hybrid(&y.boxed, &address).await.expect("hybrid"));
            assert_eq!(
                escrow::classical_at(&y.boxed, &address).await.expect("classical").as_deref(),
                Some(escrow::WITHHELD_SHARES)
            );
            y.db.close().await;
        }
    }

    /// R7: a set all hybrid announced under a key whose escrow never
    /// carried the secret writes the numbers only; the set breaks off
    /// after its first share. No `carried` is left behind, and the next
    /// set, with a classical share, is not refused (D25 has nothing to
    /// refuse). Once a set all hybrid is out, the next write puts the
    /// secret in.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hybrid_set_that_breaks_off_leaves_nothing_carried() {
        let y = Device::with_pq().await;
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), PIN, true).await.expect("for the people");
        let address = y.state().await.address;
        assert!(!escrow::carried_at(&y.boxed, &address).await.expect("carried"));
        crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true).await.expect("announce");
        let (version, plain) = y.plain_of(&issued.words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, None, (2, 3)));
        assert!(!escrow::carried_at(&y.boxed, &address).await.expect("carried"), "nothing carried");
        // The second share failed: no `mark_sent_hybrid`. A classical set
        // goes.
        crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, false)
            .await
            .expect("not refused");
        assert_eq!(
            escrow::classical_at(&y.boxed, &address).await.expect("classical").as_deref(),
            Some(escrow::WITHHELD_SHARES)
        );

        // Another key for the people, a set all hybrid that is out: the
        // secret goes in at the write after it.
        let fresh = reissue(&y.env(&NoShares), PIN, true).await.expect("reissue");
        let address = y.state().await.address;
        crate::overwritten::refresh_announcing(&y.sources(), &y.store, &y.boxed, 2, 3, true).await.expect("announce");
        assert_eq!(carried(&y.plain_of(&fresh.words).await.1), None);
        escrow::mark_sent_hybrid(&y.boxed, &address).await.expect("sent");
        assert!(y.refresh().await.expect("refresh"));
        assert_eq!(carried(&y.plain_of(&fresh.words).await.1), Some((1, PQS)));
        assert!(escrow::carried_at(&y.boxed, &address).await.expect("carried"));
        y.db.close().await;
    }

    /// Point 6: an account without the protection. What the escrow says
    /// is the same, field for field, whether the shares of its words left
    /// hybrid or not: version 1, the numbers, nothing withheld.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn without_the_protection_the_wrap_of_the_shares_changes_nothing_in_the_escrow() {
        let classical = Device::with_pq().await;
        first_setup(&classical.env(&NoShares), PIN, false).await.expect("first");
        let address = classical.state().await.address;
        let recovery = veydan_recovery::RecoveryParams { k: 2, n: 3, generation: 1 };
        let base = escrow::gather(&classical.sources(), 1, recovery).await.expect("gather");
        escrow::mark_set(&classical.boxed, &address, false).await.expect("mark");
        let as_classical =
            escrow::plain_of(&classical.sources(), &classical.boxed, &address, base.clone(), false).await.expect("plain");
        classical.boxed.delete(escrow::KEY_SHARES).await.expect("forget");
        escrow::mark_shares(&classical.boxed, &address, false).await.expect("never");
        escrow::mark_set(&classical.boxed, &address, true).await.expect("mark");
        let as_hybrid =
            escrow::plain_of(&classical.sources(), &classical.boxed, &address, base, false).await.expect("plain");
        assert!(as_classical == as_hybrid, "the same escrow");
        assert_eq!((as_hybrid.version(), as_hybrid.withheld), (1, None));
        // And the key a reissue makes, whatever the form of its shares (R5).
        for how in [escrow::NewKey::Hybrid { worded: true }, escrow::NewKey::Hybrid { worded: false }, escrow::NewKey::Classical, escrow::NewKey::ForShares] {
            classical.boxed.delete(escrow::KEY_SHARES).await.expect("forget");
            escrow::mark_new_key(&classical.boxed, &address, how).await.expect("mark");
            let made = escrow::plain_of(&classical.sources(), &classical.boxed, &address, as_hybrid.base.clone(), false)
                .await
                .expect("plain");
            assert!(made == as_hybrid, "{how:?}");
        }
        classical.db.close().await;
    }

    // ── Round 5 of the review of row 134: the replace after the shares ───

    /// The box of `device` holds `pending` as its reissue under way.
    async fn put_pending(device: &Device, pending: &Pending) {
        save_pending(&device.boxed, pending).await.expect("pending");
    }

    /// The wrap the words that wait on `device` were shown with is of no
    /// use at step 6 (what the box kept is not a wrap): the lock does not
    /// follow the words until its secret is given again.
    async fn spoil_wrap(device: &Device) {
        let mut pending = waiting(device).await;
        pending.wrap.as_mut().expect("a wrap").wrapped = "not a wrap".into();
        put_pending(device, &pending).await;
    }

    /// Round 5, B1 (step 5) and M1: a device that holds no words issues
    /// anew and the person confirms, but the trusted people do not
    /// answer. Nothing of another set is touched before the shares are
    /// with the people: the words of the first device open the account,
    /// pass after pass, and a cancel — whenever the person gives up
    /// waiting — leaves them the account's. Since when the confirmation
    /// waits is kept from its first failure.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nothing_of_another_set_goes_before_the_shares_are_with_the_people() {
        let a = Device::new(true).await;
        let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let b = Device::at(a.vstore.clone(), true).await;
        let shares = Shares::default();
        let env_b = b.env(&shares);
        let anew = first_prepare(&env_b, PIN, false, true).await.expect("issued anew on B");

        *shares.fail.lock().expect("fail") = true;
        let e = confirm(&env_b, &anew.token, None).await.expect_err("the people do not answer");
        assert_eq!(e.code, "transport");
        let mut pending = waiting(&b).await;
        assert!(pending.confirmed() && pending.anchored && !pending.replaces(), "nothing is replaced yet");
        assert!(pending.stuck_since.is_some());
        assert!(opens_an_escrow(&a, &first.words).await, "the words of A open the account");
        // Days of passes: since when it waits is the first failure.
        pending.stuck_since = Some(7);
        put_pending(&b, &pending).await;
        for _ in 0..2 {
            assert_eq!(resume(&env_b).await.expect_err("still away").code, "transport");
            assert!(opens_an_escrow(&a, &first.words).await);
        }
        let pending = waiting(&b).await;
        assert_eq!((pending.stuck.as_deref(), pending.stuck_since), (Some("transport"), Some(7)));
        assert!(!pending.replaces());

        assert!(cancel(&env_b, Some(&anew.token)).await.expect("given up"));
        assert_eq!(a.objects(), vec![first.token.clone()], "the other set is as it was");
        assert!(opens_an_escrow(&a, &first.words).await && opens_the_lock(&a, &first.words).await);
        assert!(!a.check().await.expect("the look of A"), "nothing to write: its escrow stands");
        assert!(!escrow::replaced_elsewhere(&a.boxed).await.expect("state"));
        a.db.close().await;
        b.db.close().await;
    }

    /// Round 5, B1 (step 6): the shares are with the people, the escrow of
    /// the new words took the place of every other one, and the lock
    /// cannot follow yet (the wrap kept is of no use: the secret is asked
    /// again).
    /// From here the words are never given up — a cancel is refused and
    /// deletes nothing —, or the account would be left without words that
    /// open it. The passes keep the escrow, and the confirmation ends once
    /// the secret is given.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_that_took_the_place_of_the_others_are_never_given_up() {
        let a = Device::new(true).await;
        let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let b = Device::at(a.vstore.clone(), true).await;
        let shares = Shares::default();
        let env_b = b.env(&shares);
        let anew = first_prepare(&env_b, PIN, false, true).await.expect("issued anew on B");
        assert_eq!(a.objects().len(), 2, "beside the words of A until confirmed");

        spoil_wrap(&b).await;
        let e = confirm(&env_b, &anew.token, None).await.expect_err("the wrap is of no use");
        assert_eq!(e.code, words::REISSUE_SECRET_NEEDED);
        let pending = waiting(&b).await;
        assert!(pending.confirmed() && pending.replaced && pending.swept && pending.replaces());
        assert_eq!(b.objects(), vec![anew.token.clone()], "one set of words: the old ones open nothing");
        assert!(!opens_an_escrow(&a, &first.words).await);

        for token in [Some(anew.token.as_str()), None] {
            let refused = cancel(&env_b, token).await.expect_err("not given up");
            assert_eq!(refused.code, words::REISSUE_PENDING);
        }
        assert!(waiting(&b).await.confirmed(), "the confirmation stands");
        assert_eq!(b.objects(), vec![anew.token.clone()], "a cancel deletes nothing");
        assert!(opens_an_escrow(&b, &anew.words).await, "the account keeps words that open it");
        assert!(shares.revoked.lock().expect("revoked").is_empty());

        // The passes, and the look of the other device: nothing changes.
        assert_eq!(resume(&env_b).await.expect_err("the secret is asked").code, words::REISSUE_SECRET_NEEDED);
        assert!(!a.check().await.expect("the look of A"));
        assert_eq!(b.objects(), vec![anew.token.clone()]);

        confirm(&env_b, &anew.token, Some(PIN)).await.expect("with the secret of the lock");
        assert!(opens_the_lock(&b, &anew.words).await && opens_an_escrow(&b, &anew.words).await);
        assert_eq!(b.objects(), vec![anew.token.clone()]);
        assert!(load_pending(&b.boxed).await.expect("pending").is_none());
        a.db.close().await;
        b.db.close().await;
    }

    /// Round 5, B2: the last words confirmed are the account's. C
    /// confirmed its words and waits for the trusted people for days;
    /// meanwhile the person issues anew on A and confirms there. C's late
    /// pass — the people answer at last — removes nothing of A: the
    /// escrow of C's words, which stood, is gone beside another one, so
    /// other words were confirmed since. C's confirmation ends as
    /// `issued_elsewhere`, its words are given up, and nothing is written
    /// back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_that_waited_never_removes_words_confirmed_after_it() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        first_setup(&env_a, PIN, false).await.expect("first");
        let c = Device::at(a.vstore.clone(), true).await;
        let shares = Shares::default();
        let env_c = c.env(&shares);
        let stale = first_prepare(&env_c, PIN, false, true).await.expect("issued anew on C");
        *shares.fail.lock().expect("fail") = true;
        confirm(&env_c, &stale.token, None).await.expect_err("the people do not answer");
        assert!(waiting(&c).await.anchored);

        // Later, on A: beside two escrows only on the person's word.
        assert_eq!(prepare(&env_a, PIN, false).await.expect_err("two stand").code, words::ESCROW_FULL);
        let last = prepare_anyway(&env_a, PIN, false).await.expect("issued anew on A");
        confirm(&env_a, &last.token, None).await.expect("confirmed on A");
        assert_eq!(a.objects(), vec![last.token.clone()]);

        // The people of C answer.
        *shares.fail.lock().expect("fail") = false;
        let ended = resume(&env_c).await.expect_err("other words were confirmed since");
        assert_eq!(ended.code, words::ISSUED_ELSEWHERE);
        assert!(load_pending(&c.boxed).await.expect("pending").is_none(), "the confirmation of C ended");
        assert_eq!(a.objects(), vec![last.token.clone()], "nothing of A is removed, nothing of C written back");
        assert!(opens_an_escrow(&a, &last.words).await && opens_the_lock(&a, &last.words).await);
        assert!(!opens_the_lock(&c, &stale.words).await);
        for _ in 0..2 {
            pass(&c, &env_c).await;
            assert_eq!(a.objects(), vec![last.token.clone()]);
        }
        assert_eq!(
            confirm(&env_c, &stale.token, None).await.expect_err("given up").code,
            words::REISSUE_NOT_PREPARED
        );
        assert!(!a.check().await.expect("the look of A"));
        assert!(!escrow::replaced_elsewhere(&a.boxed).await.expect("state"));
        a.db.close().await;
        c.db.close().await;
    }

    /// Round 5, B2 after the replace: C's words took the place of the
    /// others and C waits for the secret of its lock; meanwhile the
    /// person issues anew on A and confirms there, which removes C's
    /// escrow. C never sends the word that replaces a second time: its
    /// escrow is written with the word `alone`, refused beside A's, and
    /// C's confirmation ends as `issued_elsewhere`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_that_replaced_the_others_give_way_to_words_confirmed_after_them() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        first_setup(&env_a, PIN, false).await.expect("first");
        let c = Device::at(a.vstore.clone(), true).await;
        let shares = Shares::default();
        let env_c = c.env(&shares);
        let stale = first_prepare(&env_c, PIN, false, true).await.expect("issued anew on C");
        spoil_wrap(&c).await;
        confirm(&env_c, &stale.token, None).await.expect_err("the secret of the lock is asked");
        assert!(waiting(&c).await.replaced);
        assert_eq!(c.objects(), vec![stale.token.clone()]);

        assert!(!a.check().await.expect("the look of A"));
        let last = prepare_anyway(&env_a, PIN, false).await.expect("issued anew on A");
        confirm(&env_a, &last.token, None).await.expect("confirmed on A");
        assert_eq!(a.objects(), vec![last.token.clone()]);

        let ended = resume(&env_c).await.expect_err("other words were confirmed since");
        assert_eq!(ended.code, words::ISSUED_ELSEWHERE);
        assert!(load_pending(&c.boxed).await.expect("pending").is_none());
        assert_eq!(a.objects(), vec![last.token.clone()], "the words confirmed last stand alone");
        assert!(opens_an_escrow(&a, &last.words).await && opens_the_lock(&a, &last.words).await);
        assert!(!cancel(&env_c, None).await.expect("nothing to give up"));
        pass(&c, &env_c).await;
        assert_eq!(a.objects(), vec![last.token.clone()]);
        a.db.close().await;
        c.db.close().await;
    }

    /// Round 5: the process dies between the mark of the replacing write
    /// and its answer. The next try asks the storage what became of it.
    /// The escrow stands with the body of that write: the words are the
    /// account's, the write is made again (its answer never said that
    /// every other escrow went) and the confirmation goes on to the
    /// lock. Until then the words are not given up either.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replace_whose_answer_was_lost_is_found_stored_and_finished() {
        let a = Device::new(true).await;
        first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let c = Device::at(a.vstore.clone(), true).await;
        let shares = Shares::default();
        let env_c = c.env(&shares);
        let anew = first_prepare(&env_c, PIN, false, true).await.expect("issued anew on C");
        spoil_wrap(&c).await;
        confirm(&env_c, &anew.token, None).await.expect_err("the secret of the lock is asked");
        // As the box was when the request had left and no answer came.
        let mut died = waiting(&c).await;
        died.replacing = Some(died.sealed_sha256.clone());
        died.replaced = false;
        died.swept = false;
        put_pending(&c, &died).await;
        assert_eq!(cancel(&env_c, None).await.expect_err("it may be stored").code, words::REISSUE_PENDING);

        assert_eq!(resume(&env_c).await.expect_err("the secret is asked").code, words::REISSUE_SECRET_NEEDED);
        let pending = waiting(&c).await;
        assert!(pending.replaced && pending.swept && pending.replacing.is_none());
        assert_eq!(c.objects(), vec![anew.token.clone()]);
        confirm(&env_c, &anew.token, Some(PIN)).await.expect("with the secret");
        assert!(opens_the_lock(&c, &anew.words).await && opens_an_escrow(&c, &anew.words).await);
        a.db.close().await;
        c.db.close().await;
    }

    /// Round 5: the same death, and words are confirmed on another device
    /// before this one starts again — its escrow is gone and theirs
    /// stands. The write whose answer was lost is never made again as a
    /// new one: nothing of the other set is removed, and this
    /// confirmation ends as `issued_elsewhere`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replace_whose_answer_was_lost_never_removes_words_confirmed_since() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        first_setup(&env_a, PIN, false).await.expect("first");
        let c = Device::at(a.vstore.clone(), true).await;
        let shares = Shares::default();
        let env_c = c.env(&shares);
        let stale = first_prepare(&env_c, PIN, false, true).await.expect("issued anew on C");
        spoil_wrap(&c).await;
        confirm(&env_c, &stale.token, None).await.expect_err("the secret of the lock is asked");
        let mut died = waiting(&c).await;
        died.replacing = Some(died.sealed_sha256.clone());
        died.replaced = false;
        died.swept = false;
        // The secret was given since: only the storage is in the way.
        died.wrap = None;
        put_pending(&c, &died).await;

        assert!(!a.check().await.expect("the look of A"));
        let last = prepare_anyway(&env_a, PIN, false).await.expect("issued anew on A");
        confirm(&env_a, &last.token, None).await.expect("confirmed on A");

        let ended = confirm(&env_c, &stale.token, Some(PIN)).await.expect_err("other words were confirmed since");
        assert_eq!(ended.code, words::ISSUED_ELSEWHERE);
        assert!(load_pending(&c.boxed).await.expect("pending").is_none());
        assert_eq!(a.objects(), vec![last.token.clone()], "the words confirmed last stand");
        assert!(opens_an_escrow(&a, &last.words).await && opens_the_lock(&a, &last.words).await);
        a.db.close().await;
        c.db.close().await;
    }

    /// Round 5: the process dies after the mark and before the request
    /// leaves. The escrow stands with the body written before: nothing
    /// was replaced — the words of the other device open the account —,
    /// the mark is taken back, and the confirmation goes on: its escrow
    /// stood all along, so no other set was confirmed since, and the
    /// pass makes the replace.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replace_that_never_left_is_made_by_the_next_try() {
        let a = Device::new(true).await;
        let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let c = Device::at(a.vstore.clone(), true).await;
        let shares = Shares::default();
        let env_c = c.env(&shares);
        let anew = first_prepare(&env_c, PIN, false, true).await.expect("issued anew on C");
        *shares.fail.lock().expect("fail") = true;
        confirm(&env_c, &anew.token, None).await.expect_err("the people do not answer");
        let mut died = waiting(&c).await;
        died.replacing = Some("00".repeat(32));
        put_pending(&c, &died).await;
        assert_eq!(cancel(&env_c, None).await.expect_err("it may be stored").code, words::REISSUE_PENDING);
        assert!(opens_an_escrow(&a, &first.words).await);

        // Still without the people: the storage is asked, the mark goes.
        assert_eq!(resume(&env_c).await.expect_err("still away").code, "transport");
        assert!(!waiting(&c).await.replaces(), "nothing was replaced");
        assert!(opens_an_escrow(&a, &first.words).await);

        *shares.fail.lock().expect("fail") = false;
        assert!(resume(&env_c).await.expect("carried on"));
        assert_eq!(c.objects(), vec![anew.token.clone()]);
        assert!(opens_the_lock(&c, &anew.words).await && opens_an_escrow(&c, &anew.words).await);
        a.db.close().await;
        c.db.close().await;
    }

    /// Round 5: words issued anew where the storage had no room were
    /// never written, so nothing proves that no other set was confirmed
    /// while they waited for the people. A pass delivers the shares and
    /// stops: `reissue_confirm_again`, nothing replaced. The person's own
    /// word makes the replace.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_that_never_stood_are_put_in_place_of_the_others_only_by_the_person() {
        let a = Device::new(true).await;
        let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let other = "ab".repeat(32);
        a.vstore.objects.lock().expect("objects").insert(other.clone(), vec![1; 64]);
        let both = a.objects();
        let c = Device::at(a.vstore.clone(), true).await;
        let shares = Shares::default();
        let env_c = c.env(&shares);
        let anew = first_prepare(&env_c, PIN, false, true).await.expect("issued anew on C");
        assert!(waiting(&c).await.no_room);

        *shares.fail.lock().expect("fail") = true;
        confirm(&env_c, &anew.token, None).await.expect_err("the people do not answer");
        *shares.fail.lock().expect("fail") = false;
        let asked = resume(&env_c).await.expect_err("left to the person");
        assert_eq!(asked.code, words::REISSUE_CONFIRM_AGAIN);
        let pending = waiting(&c).await;
        assert!(pending.confirmed() && !pending.anchored && !pending.replaces());
        assert_eq!(pending.stuck.as_deref(), Some(words::REISSUE_CONFIRM_AGAIN));
        assert_eq!(a.objects(), both, "nothing is written, nothing replaced");
        assert!(opens_an_escrow(&a, &first.words).await);
        assert_eq!(*shares.delivered.lock().expect("delivered"), vec![pending.generation]);

        confirm(&env_c, &anew.token, None).await.expect("the person says it again");
        assert_eq!(c.objects(), vec![anew.token.clone()]);
        assert!(opens_the_lock(&c, &anew.words).await && opens_an_escrow(&c, &anew.words).await);
        a.db.close().await;
        c.db.close().await;
    }

    /// Round 5, B2 without a footprint: C's words never stood (no room)
    /// and C waits for the people; meanwhile the person issues anew on A
    /// and confirms there, which leaves room. C's pass does not write
    /// its escrow into that room — it would stand beside A's as if
    /// nothing had been confirmed since, and the replace would follow —:
    /// asked to be the only one, it is refused, and the pass stops at
    /// `reissue_confirm_again` with A's words untouched.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_that_never_stood_are_not_written_into_room_made_by_words_confirmed_since() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        first_setup(&env_a, PIN, false).await.expect("first");
        a.vstore.objects.lock().expect("objects").insert("ab".repeat(32), vec![1; 64]);
        let c = Device::at(a.vstore.clone(), true).await;
        let shares = Shares::default();
        let env_c = c.env(&shares);
        let stale = first_prepare(&env_c, PIN, false, true).await.expect("issued anew on C");
        *shares.fail.lock().expect("fail") = true;
        confirm(&env_c, &stale.token, None).await.expect_err("the people do not answer");
        assert!(!waiting(&c).await.anchored);

        let last = prepare_anyway(&env_a, PIN, false).await.expect("issued anew on A");
        confirm(&env_a, &last.token, None).await.expect("confirmed on A");
        assert_eq!(a.objects(), vec![last.token.clone()], "room for a second escrow");

        *shares.fail.lock().expect("fail") = false;
        for _ in 0..2 {
            let asked = resume(&env_c).await.expect_err("left to the person");
            assert_eq!(asked.code, words::REISSUE_CONFIRM_AGAIN);
            assert_eq!(a.objects(), vec![last.token.clone()], "nothing of C is written, nothing of A removed");
        }
        assert!(!waiting(&c).await.replaces());
        assert!(opens_an_escrow(&a, &last.words).await && opens_the_lock(&a, &last.words).await);
        assert!(cancel(&env_c, None).await.expect("given up"));
        assert_eq!(a.objects(), vec![last.token.clone()]);
        a.db.close().await;
        c.db.close().await;
    }

    /// Round 5: a confirmation ends once the words it was said over were
    /// replaced. A and B hold the same words; A issues anew where there
    /// is no room, confirms, and waits for the people. B does the same
    /// and ends at once: its words are the account's, the old escrow is
    /// deleted. A's pass finds the escrow it was to keep gone and
    /// another one in its place: `issued_elsewhere`, nothing written.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_ends_once_the_words_it_was_said_over_were_replaced() {
        let a = Device::new(true).await;
        let shares = Shares::default();
        let env_a = a.env(&shares);
        let first = first_setup(&env_a, PIN, false).await.expect("first");
        let b = Device::at(a.vstore.clone(), true).await;
        b.restored(&first.words).await;
        let env_b = b.env(&NoShares);
        a.vstore.objects.lock().expect("objects").insert("ab".repeat(32), vec![1; 64]);

        let stale = prepare_anyway(&env_a, PIN, false).await.expect("issued anew on A");
        *shares.fail.lock().expect("fail") = true;
        confirm(&env_a, &stale.token, None).await.expect_err("the people do not answer");
        let pending = waiting(&a).await;
        assert_eq!(pending.kept.as_deref(), Some(first.token.as_str()), "said over the words in force");
        assert!(!pending.anchored);

        let last = prepare_anyway(&env_b, PIN, false).await.expect("issued anew on B");
        confirm(&env_b, &last.token, None).await.expect("confirmed on B");
        assert_eq!(b.objects(), vec![last.token.clone()]);

        *shares.fail.lock().expect("fail") = false;
        let ended = resume(&env_a).await.expect_err("the words in force were replaced");
        assert_eq!(ended.code, words::ISSUED_ELSEWHERE);
        assert!(load_pending(&a.boxed).await.expect("pending").is_none());
        assert!(escrow::replaced_elsewhere(&a.boxed).await.expect("state"));
        assert_eq!(b.objects(), vec![last.token.clone()], "nothing of A is written");
        assert!(opens_an_escrow(&b, &last.words).await);
        a.db.close().await;
        b.db.close().await;
    }

    /// Round 5: a confirmation that ends for words confirmed elsewhere
    /// tells the device at once that its own were replaced — the screen
    /// says «issued on another device» without waiting for the daily
    /// look, and a reissue is refused until asked anew.
    ///
    /// And the messenger is told at once that nothing is known here of the
    /// words in force, never what the escrow of the words replaced carried
    /// (№3 of the review of 2026-12-12, the review of the seams).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_confirmation_that_ended_tells_the_device_its_words_were_replaced() {
        let a = Device::with_pq().await;
        let shares = Shares::default();
        let env_a = a.env(&shares);
        first_setup(&env_a, PIN, false).await.expect("first");
        assert_eq!(a.pq().kept_note(), Some((0, None)), "the words in force carry no secret");
        let stale = prepare_anyway(&env_a, PIN, false).await.expect("issued anew on A");
        *shares.fail.lock().expect("fail") = true;
        confirm(&env_a, &stale.token, None).await.expect_err("the people do not answer");
        assert!(waiting(&a).await.anchored);
        // Words confirmed on another device that holds the same words in
        // force: their escrow stands, A's new one is gone, the old one is
        // not deleted yet.
        {
            let mut objects = a.vstore.objects.lock().expect("objects");
            objects.remove(&stale.token).expect("there");
            objects.insert("ab".repeat(32), vec![1; 64]);
        }
        *shares.fail.lock().expect("fail") = false;
        let ended = resume(&env_a).await.expect_err("other words were confirmed since");
        assert_eq!(ended.code, words::ISSUED_ELSEWHERE);
        assert!(load_pending(&a.boxed).await.expect("pending").is_none());
        assert!(escrow::replaced_elsewhere(&a.boxed).await.expect("state"), "told at once");
        assert_eq!(a.pq().kept_note(), None, "and the messenger with it");
        assert_eq!(prepare(&env_a, PIN, false).await.expect_err("replaced").code, words::ISSUED_ELSEWHERE);
        assert!(!a.objects().contains(&stale.token), "nothing is written back");
        a.db.close().await;
    }

    /// Round 5: the replace keeps the escrow in force of the device that
    /// makes it. The lock is still under the old words until step 6, so
    /// their escrow stays — they open the account as the lock — while
    /// every escrow of another set goes; it is deleted only once the lock
    /// is under the new words.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_escrow_in_force_of_the_device_stays_until_the_lock_follows() {
        let a = Device::new(true).await;
        let env_a = a.env(&NoShares);
        let first = first_setup(&env_a, PIN, false).await.expect("first");
        let other = "ab".repeat(32);
        a.vstore.objects.lock().expect("objects").insert(other.clone(), vec![1; 64]);
        let anew = prepare_anyway(&env_a, PIN, false).await.expect("issued anew on A");
        spoil_wrap(&a).await;
        let e = confirm(&env_a, &anew.token, None).await.expect_err("the wrap is of no use");
        assert_eq!(e.code, words::REISSUE_SECRET_NEEDED);
        let pending = waiting(&a).await;
        assert!(pending.replaced && pending.swept);
        assert_eq!(pending.kept.as_deref(), Some(first.token.as_str()));
        let mut both = vec![first.token.clone(), anew.token.clone()];
        both.sort();
        assert_eq!(a.objects(), both, "the other set went, the one in force of this device stays");
        assert!(opens_an_escrow(&a, &first.words).await && opens_the_lock(&a, &first.words).await);
        assert!(opens_an_escrow(&a, &anew.words).await && !opens_the_lock(&a, &anew.words).await);

        confirm(&env_a, &anew.token, Some(PIN)).await.expect("with the secret");
        assert_eq!(a.objects(), vec![anew.token.clone()], "the old escrow goes with the lock");
        assert!(opens_the_lock(&a, &anew.words).await && !opens_the_lock(&a, &first.words).await);
        a.db.close().await;
    }

    /// What becomes of the replacing write on its way, for the tests of
    /// round 5: the storage is the real one behind it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Lost {
        /// It goes through.
        Nothing,
        /// Stored, and the answer never comes.
        Answer,
        /// Never reaches the storage.
        Request,
        /// The storage refuses it before it stores anything.
        Refused,
    }

    /// A store that looks into the box when a replacing write leaves:
    /// the mark of it there, and the sha256 of the body sent.
    struct AtTheReplace<'a> {
        inner: &'a crate::escrow::HttpEscrowStore,
        boxed: &'a MemoryBox,
        lost: Mutex<Lost>,
        marks: Mutex<Vec<(Option<String>, String)>>,
    }

    impl EscrowStore for AtTheReplace<'_> {
        fn put<'a>(&'a self, address: &'a str, body: &'a [u8]) -> SeamFuture<'a, ()> {
            self.inner.put(address, body)
        }
        fn put_with<'a>(&'a self, address: &'a str, body: &'a [u8], words: escrow::PutWords<'a>) -> SeamFuture<'a, ()> {
            Box::pin(async move {
                if !words.replace {
                    return self.inner.put_with(address, body, words).await;
                }
                let mark = load_pending(self.boxed).await?.and_then(|p| p.replacing);
                self.marks.lock().expect("marks").push((mark, escrow::sha256_hex(body)));
                let lost = std::mem::replace(&mut *self.lost.lock().expect("lost"), Lost::Nothing);
                match lost {
                    Lost::Nothing => self.inner.put_with(address, body, words).await,
                    Lost::Answer => {
                        self.inner.put_with(address, body, words).await?;
                        Err(CloudError::new(code::TRANSPORT, "the answer was lost"))
                    }
                    Lost::Request => Err(CloudError::new(code::TRANSPORT, "the request was lost")),
                    Lost::Refused => Err(CloudError::new("quota_exceeded", "no room in the plan")),
                }
            })
        }
        fn get<'a>(&'a self, auth: &'a veydan_recovery::AuthKey) -> SeamFuture<'a, Vec<u8>> {
            self.inner.get(auth)
        }
        fn head<'a>(&'a self, address: &'a str) -> SeamFuture<'a, Option<String>> {
            self.inner.head(address)
        }
        fn held(&self) -> SeamFuture<'_, Option<escrow::HeldEscrows>> {
            self.inner.held()
        }
        fn delete<'a>(&'a self, address: &'a str) -> SeamFuture<'a, bool> {
            self.inner.delete(address)
        }
    }

    /// Round 5: the replacing write is written down before it leaves —
    /// the box names the very body the request carries —, and what its
    /// failure leaves is told by the storage, not guessed. Stored with
    /// its answer lost: the words are the account's at once and never
    /// given up. Lost on its way: nothing was replaced, yet nothing says
    /// so for certain, and the words are not given up until the next try
    /// has asked. Refused by the storage: nothing was written, the mark
    /// is taken back, and a cancel leaves the other set as it was.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_replacing_write_is_written_down_before_it_leaves() {
        for lost in [Lost::Answer, Lost::Request, Lost::Refused] {
            let a = Device::new(true).await;
            let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
            let c = Device::at(a.vstore.clone(), true).await;
            let store = AtTheReplace { inner: &c.store, boxed: &c.boxed, lost: Mutex::new(lost), marks: Mutex::new(Vec::new()) };
            let env_c = Env { sources: c.sources(), store: &store, boxed: &c.boxed, shares: &NoShares };
            let anew = first_prepare(&env_c, PIN, false, true).await.expect("issued anew on C");

            let e = confirm(&env_c, &anew.token, None).await.expect_err("the replacing write fails");
            let marks = store.marks.lock().expect("marks").clone();
            assert_eq!(marks.len(), 1, "{lost:?}: one replacing write");
            assert_eq!(marks[0].0.as_deref(), Some(marks[0].1.as_str()), "{lost:?}: the box named the body before it left");
            let pending = waiting(&c).await;
            assert!(pending.confirmed() && !pending.committed, "{lost:?}");
            match lost {
                Lost::Answer => {
                    assert_eq!(e.code, code::TRANSPORT);
                    assert!(pending.replaced && !pending.swept && pending.replacing.is_none(), "seen stored");
                    assert_eq!(pending.sealed_sha256, marks[0].1);
                    assert_eq!(c.objects(), vec![anew.token.clone()]);
                    assert_eq!(cancel(&env_c, None).await.expect_err("never given up").code, words::REISSUE_PENDING);
                    assert!(resume(&env_c).await.expect("carried on"));
                    assert_eq!(store.marks.lock().expect("marks").len(), 2, "made again: its answer never said the others went");
                }
                Lost::Request => {
                    assert_eq!(e.code, code::TRANSPORT);
                    assert!(pending.replaces() && !pending.replaced, "not known either way");
                    assert!(opens_an_escrow(&a, &first.words).await, "nothing was replaced");
                    assert_eq!(cancel(&env_c, None).await.expect_err("not until it is known").code, words::REISSUE_PENDING);
                    assert!(resume(&env_c).await.expect("the next try asks, and makes the replace"));
                }
                Lost::Refused | Lost::Nothing => {
                    assert_eq!(e.code, "quota_exceeded");
                    assert!(!pending.replaces(), "nothing was written: the mark is taken back");
                    assert!(opens_an_escrow(&a, &first.words).await);
                    assert!(cancel(&env_c, None).await.expect("given up"));
                    assert_eq!(a.objects(), vec![first.token.clone()], "the other set is as it was");
                    a.db.close().await;
                    c.db.close().await;
                    continue;
                }
            }
            assert_eq!(c.objects(), vec![anew.token.clone()], "{lost:?}: one set of words");
            assert!(opens_the_lock(&c, &anew.words).await && opens_an_escrow(&c, &anew.words).await, "{lost:?}");
            a.db.close().await;
            c.db.close().await;
        }
    }

    // ── Round 6 of the review of row 134 ─────────────────────────────────

    /// A box of a device that dies when the mark of step 6 is to be
    /// written: that write fails, and every write and delete after it.
    struct DiesAtTheMark<'a> {
        inner: &'a MemoryBox,
        dead: Mutex<bool>,
    }

    impl DiesAtTheMark<'_> {
        fn died(&self, now: bool) -> Result<(), CloudError> {
            let mut dead = self.dead.lock().expect("dead");
            *dead |= now;
            if *dead {
                return Err(CloudError::new(code::STORAGE, "the process died"));
            }
            Ok(())
        }
    }

    impl LockBox for DiesAtTheMark<'_> {
        fn get<'a>(&'a self, key: &'a str) -> SeamFuture<'a, Option<Zeroizing<Vec<u8>>>> {
            self.inner.get(key)
        }
        fn put<'a>(&'a self, key: &'a str, value: &'a [u8]) -> SeamFuture<'a, ()> {
            Box::pin(async move {
                let mark = key == KEY_PENDING && serde_json::from_slice::<Pending>(value).is_ok_and(|p| p.committed);
                self.died(mark)?;
                self.inner.put(key, value).await
            })
        }
        fn delete<'a>(&'a self, key: &'a str) -> SeamFuture<'a, ()> {
            Box::pin(async move {
                self.died(false)?;
                self.inner.delete(key).await
            })
        }
    }

    /// Round 6, m1: a confirmation made step 6 — the lock is under the
    /// new words — and the process died before the mark of it was
    /// written; words were confirmed on another device before this one
    /// started again. The confirmation is not given up as one that never
    /// reached the lock: the row is asked, the reissue is finished — the
    /// box holds the words the lock opens with —, the device knows that
    /// another set took their place in the storage, and nothing of that
    /// set is touched. For words issued anew (their escrow had replaced
    /// the others) and for an ordinary reissue. And the try that could
    /// write neither the mark nor the end does not answer «done». The
    /// messenger of that device is told that nothing is known there of the
    /// words in force, not what the escrow of the finished words carried
    /// (№3 of the review of 2026-12-12, the review of the seams).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn words_the_lock_is_under_are_not_given_up_when_others_were_confirmed_since() {
        for anew in [true, false] {
            let a = Device::with_pq().await;
            first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
            let c = a.beside(true).await;
            // Issued anew on a device without words, or the device with
            // the words in force issues its next ones.
            let (dying, other) = if anew { (&c, &a) } else { (&a, &c) };
            let dies = DiesAtTheMark { inner: &dying.boxed, dead: Mutex::new(false) };
            let env_dies = Env { sources: dying.sources(), store: &dying.store, boxed: &dies, shares: &NoShares };
            let shown = if anew {
                first_prepare(&env_dies, PIN, false, true).await.expect("issued anew")
            } else {
                prepare(&env_dies, PIN, false).await.expect("prepared")
            };
            let e = confirm(&env_dies, &shown.token, None).await.expect_err("neither the mark nor the end was written");
            assert_eq!(e.code, code::STORAGE, "anew {anew}");
            assert!(opens_the_lock(dying, &shown.words).await, "anew {anew}: step 6 was made");
            let pending = waiting(dying).await;
            assert!(pending.confirmed() && !pending.committed, "anew {anew}: the box does not know");
            assert_eq!(pending.replaced, anew);

            // Words are confirmed on the other device meanwhile.
            let env_other = other.env(&NoShares);
            let last = if anew {
                let _ = other.check().await;
                prepare_anyway(&env_other, PIN, false).await.expect("issued anew on the other")
            } else {
                first_prepare(&env_other, PIN, false, true).await.expect("issued anew on the other")
            };
            confirm(&env_other, &last.token, None).await.expect("confirmed on the other");
            assert_eq!(a.objects(), vec![last.token.clone()], "anew {anew}");

            // The device that died starts again.
            let env = dying.env(&NoShares);
            assert!(resume(&env).await.expect("finished: the lock is under these words"), "anew {anew}");
            assert!(load_pending(&dying.boxed).await.expect("pending").is_none(), "anew {anew}");
            let rk = RecoveryKey::from_words(&shown.words).expect("rk");
            assert_eq!(escrow::load_rk(&dying.boxed).await.expect("rk"), Some(rk), "anew {anew}: the box holds the words of the lock");
            assert_eq!(dying.state().await.address, shown.token);
            assert!(escrow::replaced_elsewhere(&dying.boxed).await.expect("state"), "anew {anew}: the device knows");
            assert_eq!(dying.pq().told.lock().expect("told").last(), Some(&None), "anew {anew}: and its messenger");
            assert!(opens_the_lock(dying, &shown.words).await);
            assert_eq!(a.objects(), vec![last.token.clone()], "anew {anew}: nothing of the other set is touched");
            pass(dying, &env).await;
            assert_eq!(a.objects(), vec![last.token.clone()], "anew {anew}: nor by the passes after");
            assert!(opens_an_escrow(other, &last.words).await && opens_the_lock(other, &last.words).await);
            a.db.close().await;
            c.db.close().await;
        }
    }

    /// Round 6, n1: since when a confirmation waits is counted for the
    /// code its tries end with now — another code starts the count anew,
    /// the same one keeps it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_wait_of_a_confirmation_is_counted_from_the_code_it_ends_with_now() {
        let c = Device::new(true).await;
        let env = c.env(&NoShares);
        let shown = first_prepare(&env, PIN, false, true).await.expect("prepared");
        spoil_wrap(&c).await;
        let e = confirm(&env, &shown.token, None).await.expect_err("the secret of the lock is asked");
        assert_eq!(e.code, words::REISSUE_SECRET_NEEDED);
        let mut pending = waiting(&c).await;
        assert_eq!(pending.stuck.as_deref(), Some(words::REISSUE_SECRET_NEEDED));
        assert!(pending.stuck_since.is_some());

        // The tries ended with another code, long ago.
        pending.stuck = Some(code::TRANSPORT.into());
        pending.stuck_since = Some(1);
        put_pending(&c, &pending).await;
        resume(&env).await.expect_err("the secret is asked");
        let mut pending = waiting(&c).await;
        assert_eq!(pending.stuck.as_deref(), Some(words::REISSUE_SECRET_NEEDED));
        assert!(pending.stuck_since.is_some_and(|since| since > 1), "another code: counted anew");

        // The same code, long ago: the count stands.
        pending.stuck_since = Some(1);
        put_pending(&c, &pending).await;
        resume(&env).await.expect_err("the secret is asked");
        assert_eq!(waiting(&c).await.stuck_since, Some(1));
        c.db.close().await;
    }

    // ── Round 7 of the review of row 134 ─────────────────────────────────

    /// Round 7, m1: the trusted people do not answer, and between the
    /// tries that say so the app starts without the network. Such a try
    /// never reached the people: it changes nothing — not the code the
    /// confirmation waits with, not since when —, so the silence of the
    /// people is counted from the first try that met it to the latest,
    /// however the tries alternate. What needs the person is still said
    /// at once, and the count goes on under it. Only a step 5 that
    /// passed forgets it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_silence_of_the_people_is_counted_through_tries_that_never_reached_them() {
        const SILENT: &str = crate::social::words::SHARES_NOT_ACKED;
        let a = Device::new(true).await;
        first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let b = Device::at(a.vstore.clone(), true).await;
        let shares = Shares::default();
        let env = b.env(&shares);
        let anew = first_prepare(&env, PIN, false, true).await.expect("issued anew on B");

        *shares.silent.lock().expect("silent") = true;
        assert_eq!(confirm(&env, &anew.token, None).await.expect_err("the people do not answer").code, SILENT);
        let mut pending = waiting(&b).await;
        assert_eq!(pending.stuck.as_deref(), Some(SILENT));
        assert!(pending.people_since.is_some() && pending.people_last == pending.people_since);
        // A confirmation that waited for the people under a build that
        // counted by the code alone: its count is taken over.
        (pending.stuck_since, pending.people_since, pending.people_last) = (Some(3), None, None);
        put_pending(&b, &pending).await;
        assert_eq!(resume(&env).await.expect_err("the people do not answer").code, SILENT);
        let mut pending = waiting(&b).await;
        assert_eq!((pending.stuck_since, pending.people_since), (Some(3), Some(3)));
        // As if the first such try was long ago, and the code a little
        // younger.
        (pending.stuck_since, pending.people_since, pending.people_last) = (Some(5), Some(1), Some(1));
        put_pending(&b, &pending).await;

        let day = 24 * 60 * 60;
        for round in 0..3 {
            // A start without the network, twice.
            *shares.fail.lock().expect("fail") = true;
            for _ in 0..2 {
                assert_eq!(resume(&env).await.expect_err("no network").code, code::TRANSPORT);
                let pending = waiting(&b).await;
                assert_eq!(pending.stuck.as_deref(), Some(SILENT), "round {round}: the code stays the people's");
                assert_eq!((pending.stuck_since, pending.people_since), (Some(5), Some(1)), "round {round}");
                assert_eq!(pending.people_last.is_some_and(|last| last > 1), round > 0, "round {round}: nothing was learnt");
            }
            // The people are asked again, and do not answer.
            *shares.fail.lock().expect("fail") = false;
            assert_eq!(resume(&env).await.expect_err("the people do not answer").code, SILENT);
            let pending = waiting(&b).await;
            assert_eq!((pending.stuck.as_deref(), pending.stuck_since, pending.people_since), (Some(SILENT), Some(5), Some(1)));
            assert!(pending.people_last.is_some_and(|last| last.saturating_sub(1) >= day), "round {round}: seen silent now, counted from the first");
        }
        assert!(!waiting(&b).await.replaces(), "nothing was replaced meanwhile");

        // What needs the person is said at once; the count goes on.
        let mut pending = waiting(&b).await;
        let wrap = pending.wrap.take();
        put_pending(&b, &pending).await;
        assert_eq!(resume(&env).await.expect_err("the secret is asked").code, words::REISSUE_SECRET_NEEDED);
        let mut pending = waiting(&b).await;
        assert_eq!(pending.stuck.as_deref(), Some(words::REISSUE_SECRET_NEEDED));
        assert_eq!(pending.people_since, Some(1));

        // The people answer: step 5 passes, and the count is forgotten
        // whatever the try ends with after it.
        pending.wrap = wrap;
        put_pending(&b, &pending).await;
        spoil_wrap(&b).await;
        *shares.silent.lock().expect("silent") = false;
        assert_eq!(resume(&env).await.expect_err("the secret is asked").code, words::REISSUE_SECRET_NEEDED);
        let pending = waiting(&b).await;
        assert!(pending.replaced, "past step 5");
        assert_eq!((pending.people_since, pending.people_last), (None, None));
        a.db.close().await;
        b.db.close().await;
    }

    // ── Round 8 of the review of row 134 ─────────────────────────────────

    /// The screen and the reissue hold one list of what passes by itself
    /// (`PASSES_BY_ITSELF` of `ui/src/lib/cloud/recoveryKey.ts`; the
    /// screen's has `shares_not_acked` besides, counted on its own): a
    /// code in one and not in the other would let a start without the
    /// network take the place of the code the people are waited with, or
    /// keep the row of the people from showing.
    #[test]
    fn the_screen_and_the_reissue_agree_on_what_passes_by_itself() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/src/lib/cloud/recoveryKey.ts");
        let ts = std::fs::read_to_string(path).expect("recoveryKey.ts of the UI");
        let list = ts
            .split("const PASSES_BY_ITSELF = new Set([")
            .nth(1)
            .and_then(|rest| rest.split("]);").next())
            .expect("the list of the screen");
        let mut screen: Vec<&str> = list
            .split('\'')
            .skip(1)
            .step_by(2)
            .filter(|code| *code != crate::social::words::SHARES_NOT_ACKED)
            .collect();
        let mut here = PASSES_BY_ITSELF.to_vec();
        screen.sort_unstable();
        here.sort_unstable();
        assert!(list.contains("'shares_not_acked'"), "the screen counts the people apart");
        assert_eq!(screen, here);
    }

    impl Device {
        /// A holder of the secret whose escrow carries it, with the server
        /// of the account at hand: the account of `fake` answers under the
        /// identity of the device. The device, its words, its address.
        async fn with_account(fake: &crate::fake::Fake) -> (Self, String, String) {
            let device = Self { api: Some(fake.client()), ..Self::with_pq().await };
            fake.add_account();
            fake.name_account(&device.me().await);
            device.pq().hold(1, PQS);
            let issued = first_setup(&device.env(&NoShares), PIN, false).await.expect("first");
            let address = device.state().await.address;
            assert_eq!(carried(&device.plain_of(&issued.words).await.1), Some((1, PQS)));
            assert_eq!(device.shares().await, escrow::Shares::Never);
            (device, issued.words.to_string(), address)
        }

        async fn me(&self) -> String {
            self.signer.pubkey().await.expect("pubkey")
        }

        /// The account as the server answered it for `npub` a while ago,
        /// kept in the box (`account::keep` after `GET /account`).
        async fn told_of_trusted_people(&self, npub: &str, trusted: Option<bool>, deal: Option<&str>) {
            let kept = crate::account::KeptAccount {
                v: 1,
                npub: npub.to_string(),
                state: crate::api::AccountState::Paid,
                plan: "plus".into(),
                until: None,
                grace_until: None,
                limits: Default::default(),
                usage: None,
                last_seen_at: None,
                refreshed_at: 1,
                trusted,
                deal: deal.map(str::to_string),
            };
            crate::account::write(&self.boxed, &kept).await.expect("account");
            assert_eq!(crate::account::read(&self.boxed).await.expect("read"), Some(kept), "the kept account reads");
        }

        /// What the box keeps of the trusted people of the account now.
        async fn kept(&self) -> (Option<bool>, Option<String>) {
            let kept = crate::account::read(&self.boxed).await.expect("read").expect("kept");
            (kept.trusted, kept.deal)
        }
    }

    /// Third review of pq/recreate-fixes, M4; the fourth, MJ1. An app from
    /// before version 2 of the escrow sets up trusted people while an
    /// escrow with the secret stands: its shares leave in NIP-44 wraps,
    /// and the escrow of version 1 that would say so is refused by the
    /// server. A device of this build learns of it from the account alone
    /// — «configured, with no deal» — and only in a pass that compares
    /// with the server, from the server asked now, with the escrow in
    /// force read now and silent on the shares: then the secret leaves the
    /// escrow and the vault is told; the status does not call the object
    /// that stood exposed on that word alone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trusted_people_only_the_account_tells_of_take_the_secret_out_of_the_escrow() {
        let fake = crate::fake::Fake::start(2).await;
        let (y, words, address) = Device::with_account(&fake).await;
        let me = y.me().await;
        fake.set_config(2, 3, 1);
        fake.set_deal(None);

        // Not in a pass that compares nothing, and not by a kept account
        // of another identity, without a word, «not configured» or with a
        // deal: the server is not asked, the escrow is not read.
        y.told_of_trusted_people(&me, Some(true), None).await;
        let before = (fake.requests(), asked(&y));
        assert!(!y.refresh().await.expect("refresh"));
        assert_eq!((fake.requests(), asked(&y)), before, "a refresh takes nothing on the word of the account");
        let deal = "d0".repeat(32);
        for (npub, trusted, deal) in [
            ("ab".repeat(32), Some(true), None),
            (me.clone(), None, None),
            (me.clone(), Some(false), None),
            (me.clone(), Some(true), Some(deal.as_str())),
        ] {
            y.told_of_trusted_people(&npub, trusted, deal).await;
            let (requests, gets) = (fake.requests(), y.vstore.count("GET"));
            assert!(!y.check().await.expect("check"), "{trusted:?} {deal:?}");
            assert_eq!((fake.requests(), y.vstore.count("GET")), (requests, gets), "{trusted:?} {deal:?}");
            assert_eq!(y.shares().await, escrow::Shares::Never, "{trusted:?} {deal:?}");
        }

        // The server asked now, the escrow read though this device wrote
        // it, and nothing in it of the shares.
        y.told_of_trusted_people(&me, Some(true), None).await;
        let (requests, gets) = (fake.requests(), y.vstore.count("GET"));
        assert!(y.check().await.expect("check"), "the escrow is written again");
        assert_eq!((fake.requests(), y.vstore.count("GET")), (requests + 1, gets + 1));
        let (version, plain) = y.plain_of(&words).await;
        assert_eq!((version, carried(&plain)), (2, None), "the secret is out of the escrow");
        assert_eq!(y.shares().await, escrow::Shares::Issued);
        assert_eq!(y.state().await.pq_withheld.as_deref(), Some(escrow::WITHHELD_SHARES));
        assert_eq!(crate::vault::shares_out(&y.db).await, Some(true), "the vault is told");
        assert!(escrow::carried_at(&y.boxed, &address).await.expect("carried"));
        assert!(!escrow::exposed_to_shares(&y.boxed, &address).await.expect("exposed"), "not on the word of the account alone");
        // Once: the mark is for good, and nothing more is asked.
        let before = (fake.requests(), asked(&y));
        assert!(!y.refresh().await.expect("refresh"));
        assert!(!y.check().await.expect("check"));
        assert_eq!(fake.requests(), before.0);
        assert_eq!(y.vstore.count("GET"), before.1 .1);
        y.db.close().await;
    }

    /// Nothing was taken on the word of the account: the key is as it
    /// was, and the secret is in the escrow.
    async fn untouched(y: &Device, words: &str, address: &str) {
        assert_eq!(y.shares().await, escrow::Shares::Never);
        assert_eq!(escrow::classical_at(&y.boxed, address).await.expect("classical"), None);
        assert_eq!(carried(&y.plain_of(words).await.1), Some((1, PQS)), "the secret stays");
    }

    /// The fourth review, MJ1 (b), (c): what the box keeps of the account
    /// is up to a day old. The server asked now says that the people are
    /// turned off, or that the set is of an app that deals with a deal
    /// (it is under way on another device, or was made since), or does not
    /// answer: nothing is taken, and what the server said is kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_kept_word_of_the_account_is_asked_again_before_a_key_is_taken_for_classical() {
        let fake = crate::fake::Fake::start(2).await;
        let (y, words, address) = Device::with_account(&fake).await;
        let me = y.me().await;
        // Turned off since.
        fake.clear_config();
        y.told_of_trusted_people(&me, Some(true), None).await;
        let requests = fake.requests();
        assert!(!y.check().await.expect("check"));
        assert_eq!(fake.requests(), requests + 1, "asked now");
        assert_eq!(y.kept().await, (Some(false), None), "and kept");
        untouched(&y, &words, &address).await;

        // A set of an app that records its deal.
        let deal = "d0".repeat(32);
        fake.set_config(2, 3, 1);
        fake.set_deal(Some(&deal));
        y.told_of_trusted_people(&me, Some(true), None).await;
        assert!(!y.check().await.expect("check"));
        assert_eq!(y.kept().await, (Some(true), Some(deal)));
        untouched(&y, &words, &address).await;

        // No answer now.
        fake.set_deal(None);
        fake.go_down();
        y.told_of_trusted_people(&me, Some(true), None).await;
        assert!(!y.check().await.expect("check"));
        untouched(&y, &words, &address).await;
        fake.come_back();

        // The account of another identity answers (the key was replaced
        // between the kept answer and this one).
        fake.name_account(&"ab".repeat(32));
        assert!(!y.check().await.expect("check"));
        untouched(&y, &words, &address).await;
        y.db.close().await;
    }

    /// The fourth review, MJ1 (a), (d): only an escrow that stands and
    /// opens says nothing of the shares. Words whose escrow is gone — the
    /// designed way of decision D25: another device issued new words for
    /// the trusted people — and an object that does not open leave the
    /// key as it was, whatever the account says; and what a read escrow
    /// says of the shares is taken before the word of the account.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_an_escrow_in_force_that_is_silent_leaves_the_word_of_the_account() {
        // (d) B issues new words for the trusted people and sets them up
        // under those. A is still on the words before. A server from
        // before 0.4.2 names no deal: A reads «configured, no deal».
        let fake = crate::fake::Fake::start(2).await;
        let (a, words, address) = Device::with_account(&fake).await;
        let me = a.me().await;
        let b = a.beside(true).await;
        b.restored(&words).await;
        let anew = reissue(&b.env(&NoShares), PIN, true).await.expect("reissue");
        assert!(anew.words.to_string() != words);
        assert!(!a.objects().contains(&address), "the escrow of the words before is gone");
        fake.set_config(2, 3, 1);
        fake.set_deal(None);
        a.told_of_trusted_people(&me, Some(true), None).await;
        let requests = fake.requests();
        a.check().await.expect("check");
        assert_eq!(fake.requests(), requests + 1, "the account was asked");
        assert_eq!(a.shares().await, escrow::Shares::Never, "words retired are not marked");
        assert_eq!(escrow::classical_at(&a.boxed, &address).await.expect("classical"), None);
        assert!(!escrow::exposed_to_shares(&a.boxed, &address).await.expect("exposed"));
        // One set of words per account: another escrow of the account
        // stands, so the words of A were replaced and nothing of A's is
        // written back — that day or later, and the account is not asked
        // again for words found retired.
        assert!(!a.objects().contains(&address), "nothing is written back beside the words that replaced these");
        assert!(escrow::replaced_elsewhere(&a.boxed).await.expect("replaced"));
        for day in 2..4 {
            assert_eq!(a.kept().await, (Some(true), None), "day {day}");
            let requests = fake.requests();
            a.check().await.expect("check");
            assert_eq!(fake.requests(), requests, "day {day}: the account is not asked");
            assert!(!a.objects().contains(&address), "day {day}");
            assert_eq!(a.shares().await, escrow::Shares::Never, "day {day}");
            assert!(!escrow::exposed_to_shares(&a.boxed, &address).await.expect("exposed"));
        }
        for device in [a, b] {
            device.db.close().await;
        }

        // (d′) The fifth review, n3. The escrow is gone and no other of
        // the account stands (a storage that lost it; a set of words
        // given up elsewhere): the pass that finds the empty place writes
        // the escrow of A there again, and the check of the next day
        // reads it — an escrow in force, silent on the shares, under an
        // account that still says «configured, no deal». It is the object
        // of A itself: the words were found with no escrow, and no word
        // of the account is taken for them, that day or later.
        let fake = crate::fake::Fake::start(2).await;
        let (a, words, address) = Device::with_account(&fake).await;
        let me = a.me().await;
        fake.set_config(2, 3, 1);
        fake.set_deal(None);
        a.told_of_trusted_people(&me, Some(true), None).await;
        a.vstore.objects.lock().expect("objects").remove(&address);
        let requests = fake.requests();
        a.check().await.expect("check");
        assert_eq!(fake.requests(), requests + 1, "the account was asked");
        assert_eq!(a.shares().await, escrow::Shares::Never, "words with no escrow are not marked");
        assert!(a.objects().contains(&address), "A wrote its escrow under its words again");
        for day in 2..4 {
            assert_eq!(a.kept().await, (Some(true), None), "day {day}");
            let requests = fake.requests();
            a.check().await.expect("check");
            assert_eq!(fake.requests(), requests, "day {day}: the account is not asked");
            untouched(&a, &words, &address).await;
            assert!(!escrow::exposed_to_shares(&a.boxed, &address).await.expect("exposed"));
        }
        a.db.close().await;

        // (a) An object that does not open: healed by the holder as ever,
        // and no word of the account taken over it.
        let fake = crate::fake::Fake::start(2).await;
        let (y, words, address) = Device::with_account(&fake).await;
        let me = y.me().await;
        fake.set_config(2, 3, 1);
        fake.set_deal(None);
        y.vstore.objects.lock().expect("objects").insert(address.clone(), b"\x02nobody opens this".to_vec());
        y.told_of_trusted_people(&me, Some(true), None).await;
        assert!(y.check().await.expect("check"), "the holder writes over it");
        assert_eq!(carried(&y.plain_of(&words).await.1), Some((1, PQS)));
        assert_eq!(y.shares().await, escrow::Shares::Never);
        y.db.close().await;

        // What the escrow says comes first: a device of this build set
        // the people up, every share hybrid, and its config has no deal
        // on a server that names none.
        let fake = crate::fake::Fake::start(2).await;
        let (y, words, address) = Device::with_account(&fake).await;
        let me = y.me().await;
        let x = y.beside(false).await;
        x.restored(&words).await;
        assert!(crate::overwritten::refresh_announcing(&x.sources(), &x.store, &x.boxed, 2, 3, true).await.expect("announce"));
        escrow::mark_sent_hybrid(&x.boxed, &address).await.expect("sent");
        fake.set_config(2, 3, 1);
        fake.set_deal(None);
        assert_eq!(y.shares().await, escrow::Shares::Never);
        y.told_of_trusted_people(&me, Some(true), None).await;
        y.check().await.expect("check");
        let (version, plain) = y.plain_of(&words).await;
        assert_eq!((version, carried(&plain), numbers(&plain)), (2, Some((1, PQS)), (2, 3)));
        assert_eq!(y.shares().await, escrow::Shares::Issued, "read in the escrow");
        assert_eq!(escrow::classical_at(&y.boxed, &address).await.expect("classical"), None);
        for device in [y, x] {
            device.db.close().await;
        }
    }
    /// The fifth review of pq/recreate-fixes, n2. The secret kept out on
    /// the word of the account was written in the form «kept out on
    /// purpose», and that form is the word «shares are out» of a device
    /// that knew: every other device with those words took the key for
    /// one whose shares went classically, and one that had seen the
    /// secret under it called the secret exposed, while the device that
    /// drew the inference said nothing. Now the form says «on the word of
    /// the account» beside it, a reader takes no more than that, writes
    /// the same, and what is known later — a classical set of another
    /// device — takes the place of the word on every device.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_secret_kept_out_on_the_word_of_the_account_says_so_to_its_readers() {
        let fake = crate::fake::Fake::start(2).await;
        let (x, words, address) = Device::with_account(&fake).await;
        let me = x.me().await;
        // Y restored by the words while the escrow carried the secret.
        let y = x.beside(true).await;
        y.restored(&words).await;
        assert!(escrow::carried_at(&y.boxed, &address).await.expect("carried"));
        // X takes the word of the account at its daily check.
        fake.set_config(2, 3, 1);
        fake.set_deal(None);
        x.told_of_trusted_people(&me, Some(true), None).await;
        assert!(x.check().await.expect("check"));
        let said = |plain: &escrow::Plain| (plain.version(), carried(plain), plain.sealed_off, plain.by_account);
        assert_eq!(said(&x.plain_of(&words).await.1), (2, None, true, true), "the form with its word");
        /// Why the key is a classical one here, and whether the secret
        /// that stood under it is called exposed.
        async fn classical(device: &Device) -> (Option<String>, bool) {
            let address = device.state().await.address;
            (
                escrow::classical_at(&device.boxed, &address).await.expect("classical"),
                escrow::exposed_to_shares(&device.boxed, &address).await.expect("exposed"),
            )
        }
        assert_eq!(classical(&x).await, (Some(escrow::WITHHELD_ACCOUNT.to_string()), false));

        // Y reads it at its own check: the same word and no more, and
        // what Y writes keeps the word.
        y.check().await.expect("check");
        assert_eq!(classical(&y).await, (Some(escrow::WITHHELD_ACCOUNT.to_string()), false), "as the writer");
        assert_eq!(y.shares().await, escrow::Shares::Issued);
        assert!(y.refresh().await.is_ok());
        assert_eq!(said(&y.plain_of(&words).await.1), (2, None, true, true), "not washed off");
        // And what X wrote, read back by X, changes nothing.
        x.check().await.expect("check");
        assert_eq!(classical(&x).await, (Some(escrow::WITHHELD_ACCOUNT.to_string()), false));

        // A third device restores by the words and gives a classical set
        // out under them: it knows, and its escrow says so without the
        // word of the account.
        let z = x.beside(false).await;
        z.restored(&words).await;
        assert_eq!(classical(&z).await.0.as_deref(), Some(escrow::WITHHELD_ACCOUNT));
        assert!(crate::overwritten::refresh_announcing(&z.sources(), &z.store, &z.boxed, 2, 3, false).await.expect("announce"));
        assert_eq!(classical(&z).await.0.as_deref(), Some(escrow::WITHHELD_SHARES), "what it does itself");
        let (_, plain) = z.plain_of(&words).await;
        assert_eq!((said(&plain), numbers(&plain)), ((2, None, true, false), (2, 3)));
        // Read by the others, it takes the place of the word: the secret
        // that stood under the key is exposed, and each says so.
        for device in [&y, &x] {
            device.check().await.expect("check");
            assert_eq!(classical(device).await, (Some(escrow::WITHHELD_SHARES.to_string()), true));
        }
        assert!(!z.plain_of(&words).await.1.by_account, "and no device writes the word back");
        for device in [x, y, z] {
            device.db.close().await;
        }
    }

    /// The sixth review of pq/recreate-fixes, 1. The word «on the word of
    /// the account» beside the form was no field to the decision to
    /// write: a device that knew of shares given out under the words read
    /// the object with the word, found the fields its own and left it
    /// there, so the device that drew the inference, and every reader
    /// after it, kept the word and never called the secret exposed. The
    /// second device here has the lock and the vault of the first, as
    /// sync gives them: the same data file under another box.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_that_knows_of_the_shares_writes_the_word_of_the_account_off() {
        let fake = crate::fake::Fake::start(2).await;
        let (a, words, address) = Device::with_account(&fake).await;
        let me = a.me().await;
        // B restored by the words while the escrow carried the secret,
        // and gave a classical set out under them that its escrow never
        // told of.
        let b_box = MemoryBox::default();
        let b_pq = crate::escrow::testing::FakePq::default();
        let b = Sources { pq: Some(&b_pq), api: None, ..a.sources() };
        let rk = RecoveryKey::from_words(&words).expect("rk");
        let auth = rk.escrow_auth().expect("auth");
        let bytes = a.store.get(&auth).await.expect("get");
        let sha256 = escrow::sha256_hex(&bytes);
        let plain = escrow::open_any(&rk, bytes).await.expect("open");
        escrow::save_rk(&b_box, &rk, plain.base.generation).await.expect("rk");
        escrow::note_restored(&b_box, &address, &plain, sha256, &escrow::ClassicalAnswers::default())
            .await
            .expect("restored");
        b_pq.hold(1, PQS);
        escrow::mark_set(&b_box, &address, false).await.expect("a classical set");
        assert_eq!(escrow::classical_at(&b_box, &address).await.expect("b").as_deref(), Some(escrow::WITHHELD_SHARES));

        // A takes the word of the account at its daily check.
        fake.set_config(2, 3, 1);
        fake.set_deal(None);
        a.told_of_trusted_people(&me, Some(true), None).await;
        assert!(a.check().await.expect("check"));
        let said = |plain: &escrow::Plain| (plain.version(), carried(plain), plain.sealed_off, plain.by_account);
        assert_eq!(said(&a.plain_of(&words).await.1), (2, None, true, true), "the form with its word");
        let of_a = || async {
            (
                escrow::classical_at(&a.boxed, &address).await.expect("classical"),
                escrow::exposed_to_shares(&a.boxed, &address).await.expect("exposed"),
            )
        };
        assert_eq!(of_a().await, (Some(escrow::WITHHELD_ACCOUNT.to_string()), false));

        // B reads it at its check: what B knows stands, and the object is
        // written again without the word, every other field as it was.
        let before = a.plain_of(&words).await.1;
        assert!(crate::overwritten::check(&b, &a.store, &b_box).await.expect("check"), "written again for the word alone");
        assert_eq!(escrow::classical_at(&b_box, &address).await.expect("b").as_deref(), Some(escrow::WITHHELD_SHARES));
        let after = a.plain_of(&words).await.1;
        assert_eq!(said(&after), (2, None, true, false), "without the word");
        let same = |plain: &escrow::Plain| {
            let mut base = plain.base.clone();
            base.created_at = 0;
            base.to_cbor()
        };
        assert!(same(&before) == same(&after), "nothing else is new");
        assert!(!crate::overwritten::check(&b, &a.store, &b_box).await.expect("check"), "once");

        // A reads that: the word gives way, and the secret that stood
        // under the key is called exposed.
        assert!(!a.check().await.expect("check"), "nothing of A's to write");
        assert_eq!(of_a().await, (Some(escrow::WITHHELD_SHARES.to_string()), true));
        assert!(!a.plain_of(&words).await.1.by_account, "and the word is not written back");
        a.db.close().await;
    }

    /// The same review, 1, the other half: a device that took the word of
    /// the account and then came to know more by itself left its own
    /// object as it stood, the word in it, for every reader after.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_that_comes_to_know_more_writes_its_own_word_off() {
        let fake = crate::fake::Fake::start(2).await;
        let (a, words, address) = Device::with_account(&fake).await;
        let me = a.me().await;
        fake.set_config(2, 3, 1);
        fake.set_deal(None);
        a.told_of_trusted_people(&me, Some(true), None).await;
        assert!(a.check().await.expect("check"));
        assert!(a.plain_of(&words).await.1.by_account);
        assert!(!a.refresh().await.expect("refresh"), "nothing new: nothing written");

        // A share of the key leaves this device in a NIP-44 wrap.
        escrow::mark_set(&a.boxed, &address, false).await.expect("a classical set");
        assert_eq!(escrow::classical_at(&a.boxed, &address).await.expect("a").as_deref(), Some(escrow::WITHHELD_SHARES));
        assert!(a.refresh().await.expect("refresh"), "its own object, written again for the word alone");
        let plain = a.plain_of(&words).await.1;
        assert_eq!((plain.version(), plain.sealed_off, plain.by_account), (2, true, false));
        assert!(!a.refresh().await.expect("refresh"), "once");
        assert!(escrow::exposed_to_shares(&a.boxed, &address).await.expect("exposed"));
        a.db.close().await;
    }

    // ── Round 7 of pq/recreate-fixes: the integration ────────────────────

    /// n5 of the fifth review. Y holds the secret and knows of no share
    /// of its words; it looks at the escrow, finds its own and decides to
    /// write the secret there. Between that look and its write X, with
    /// the same words, writes the escrow that says its trusted people are
    /// being set up (`recovery::announce_shares`): shares of the words
    /// leave in NIP-44 wraps. The write of Y is made only over what its
    /// look saw: the storage refuses it, Y looks again, reads what X
    /// said and keeps the secret out. Before, its `PUT` wrote the secret
    /// over X's escrow: under words whose shares were on their way.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_secret_is_not_written_over_shares_announced_since_the_look() {
        let y = Device::with_pq().await;
        let issued = first_setup(&y.env(&NoShares), PIN, false).await.expect("first");
        let x = y.beside(false).await;
        x.restored(&issued.words).await;
        let address = x.state().await.address;
        let rk = RecoveryKey::from_words(&issued.words).expect("rk");
        let object = |device: &Device| device.vstore.objects.lock().expect("objects").get(&address).cloned().expect("escrow");

        // What X writes before its first share leaves — taken out of the
        // storage again, to arrive right before the write of Y.
        let before = object(&y);
        assert!(crate::overwritten::refresh_announcing(&x.sources(), &x.store, &x.boxed, 2, 3, false)
            .await
            .expect("announce"));
        let announced = object(&x);
        y.vstore.objects.lock().expect("objects").insert(address.clone(), before.clone());
        *y.vstore.before_put.lock().expect("before_put") = Some((address.clone(), announced.clone()));

        // The protection is turned on: Y has the secret to write, and its
        // mark says that no share ever went out.
        assert_eq!(y.shares().await, escrow::Shares::Never);
        y.pq().hold(1, PQS);
        let puts = y.vstore.count("PUT");
        y.refresh().await.expect("refresh");
        assert!(y.vstore.before_put.lock().expect("before_put").is_none(), "X's write arrived in between");
        assert!(y.vstore.count("PUT") > puts, "Y's write was sent, and refused");

        // No object under these words ever carried the secret, for a
        // storage that keeps what was.
        let history = y.vstore.history.lock().expect("history").clone();
        for (at, body) in history {
            assert_eq!(at, address);
            let plain = escrow::open_any(&rk, body).await.expect("open");
            assert_eq!(carried(&plain), None, "the secret under words whose shares are out");
        }
        let (_, plain) = y.plain_of(&issued.words).await;
        assert_eq!((carried(&plain), numbers(&plain)), (None, (2, 3)), "the numbers X announced stand");
        // Y knows of the shares now, and of no escrow with the secret.
        assert_eq!(y.shares().await, escrow::Shares::Issued);
        let state = y.state().await;
        assert_eq!((state.pq_generation, state.pq_withheld.as_deref()), (0, Some(escrow::WITHHELD_SHARES)));
        // The body with the secret reached the storage, which says it
        // stored nothing: its word alone (round 8, G). The mark of Y stays
        // — no share of this key leaves Y, and its status says that the
        // words are to be issued anew: the safe side of a race.
        assert!(escrow::carried_at(&y.boxed, &address).await.expect("carried"), "the mark outlives the refusal");
        assert!(escrow::exposed_to_shares(&y.boxed, &address).await.expect("exposed"));
        assert!(escrow::needs_reissue(&y.boxed, &address).await.expect("needs"));
        assert!(!y.check().await.expect("check"), "what stands is what Y would write");
        y.db.close().await;
        x.db.close().await;
    }

    /// Step 1 of the same round: `replace=1&over=…`. The replacing write
    /// of words the person confirmed removes what the device saw at its
    /// look right before it, and nothing that came since.
    ///
    /// (a) The escrow of the words stood. Between the look and the write
    /// another device writes an escrow of the account: the storage
    /// refuses the write, nothing is written or removed, and the next
    /// pass — which looks anew, the escrow of the words still standing —
    /// makes the replace. Before, the write removed the escrow it never
    /// saw.
    /// (b) The escrow never stood (there was no room): refused the same
    /// way, the words wait for the person's word once more — a pass
    /// proves nothing for them.
    /// (c) At the look the escrow of the words, which stood, is gone
    /// and another one stands: other words were confirmed since. Nothing
    /// is sent, and the next try ends the confirmation. Before, the write
    /// put the escrow back and removed the one confirmed after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_replacing_write_removes_only_the_escrows_the_device_saw() {
        let (third, fourth) = ("ab".repeat(32), "cd".repeat(32));
        // (a)
        let a = Device::new(true).await;
        let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let c = Device::at(a.vstore.clone(), true).await;
        let env = c.env(&NoShares);
        let anew = first_prepare(&env, PIN, false, true).await.expect("issued anew on C");
        assert_eq!(c.objects().len(), 2, "the words wait beside the ones in force");
        *c.vstore.before_replace.lock().expect("before_replace") = Some((third.clone(), vec![1; 64]));
        let refused = confirm(&env, &anew.token, None).await.expect_err("an escrow came since the look");
        assert_eq!(refused.code, words::ESCROW_NOT_STORED, "what the next pass gets past");
        let mut all = vec![first.token.clone(), anew.token.clone(), third.clone()];
        all.sort();
        assert_eq!(c.objects(), all, "nothing written over, nothing removed");
        let pending = waiting(&c).await;
        assert!(pending.confirmed() && !pending.replaces() && pending.over.is_none(), "the mark is taken back");
        assert!(resume(&env).await.expect("the pass looks anew"));
        assert_eq!(c.objects(), vec![anew.token.clone()], "one set of words");
        assert!(opens_the_lock(&c, &anew.words).await && opens_an_escrow(&c, &anew.words).await);
        a.db.close().await;
        c.db.close().await;

        // (b)
        let a = Device::new(true).await;
        let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        a.vstore.objects.lock().expect("objects").insert(third.clone(), vec![1; 64]);
        let c = Device::at(a.vstore.clone(), true).await;
        let env = c.env(&NoShares);
        let anew = first_prepare(&env, PIN, false, true).await.expect("issued anew on C");
        assert!(waiting(&c).await.no_room, "two escrows stand: nothing is written before the person's word");
        *c.vstore.before_replace.lock().expect("before_replace") = Some((fourth.clone(), vec![1; 64]));
        let refused = confirm(&env, &anew.token, None).await.expect_err("an escrow came since the look");
        assert_eq!(refused.code, words::REISSUE_CONFIRM_AGAIN);
        let mut all = vec![first.token.clone(), third.clone(), fourth.clone()];
        all.sort();
        assert_eq!(c.objects(), all, "nothing written, nothing removed");
        assert_eq!(resume(&env).await.expect_err("no pass replaces for them").code, words::REISSUE_CONFIRM_AGAIN);
        assert_eq!(c.objects(), all);
        confirm(&env, &anew.token, None).await.expect("the person's word once more");
        assert_eq!(c.objects(), vec![anew.token.clone()], "one set of words");
        a.db.close().await;
        c.db.close().await;

        // (c)
        let a = Device::new(true).await;
        let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let c = Device::at(a.vstore.clone(), true).await;
        let env = c.env(&NoShares);
        let anew = first_prepare(&env, PIN, false, true).await.expect("issued anew on C");
        *c.vstore.before_usage.lock().expect("before_usage") = Some(escrow::testing::Meanwhile {
            gone: vec![first.token.clone(), anew.token.clone()],
            came: (third.clone(), vec![1; 64]),
        });
        let puts = c.vstore.count("PUT");
        let refused = confirm(&env, &anew.token, None).await.expect_err("the escrow of the words is gone at the look");
        assert_eq!(refused.code, words::ESCROW_NOT_STORED);
        assert_eq!(c.objects(), vec![third.clone()], "the set confirmed since stands alone");
        // (The writes before the look: the escrow beside what stood.)
        let sent = c.vstore.count("PUT");
        assert_eq!(resume(&env).await.expect_err("ended").code, words::ISSUED_ELSEWHERE);
        assert_eq!(c.objects(), vec![third.clone()], "and is not removed by words confirmed before it");
        assert!(c.vstore.count("PUT") > puts && c.vstore.count("PUT") == sent + 1, "one write, with the word alone, refused");
        assert!(load_pending(&c.boxed).await.expect("box").is_none(), "the words are given up");
        a.db.close().await;
        c.db.close().await;
    }

    /// The same, the repeat (`keep` of its own address): a replacing
    /// write that was stored while the storage could not remove the
    /// other escrow is made again. An escrow that came in between —
    /// words that wait on another device — is not what the person
    /// confirmed over: the storage refuses the repeat, the device
    /// removes what the first write was sent to remove, and what came
    /// since stays. Before, the repeat removed it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_repeat_of_a_replacing_write_removes_what_the_first_was_sent_to_remove() {
        let later = "ab".repeat(32);
        let a = Device::new(true).await;
        let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let c = Device::at(a.vstore.clone(), true).await;
        let env = c.env(&NoShares);
        let anew = first_prepare(&env, PIN, false, true).await.expect("issued anew on C");
        *c.vstore.fail_delete.lock().expect("fail_delete") = true;
        let failed = confirm(&env, &anew.token, None).await.expect_err("the other escrow could not be removed");
        assert_eq!(failed.code, code::STORAGE);
        let pending = waiting(&c).await;
        assert!(pending.replaced && !pending.swept, "stored, the rest not removed");
        assert_eq!(pending.over, Some(vec![first.token.clone()]), "what it was sent to remove");
        *c.vstore.fail_delete.lock().expect("fail_delete") = false;

        // Words of another device wait beside them since.
        c.vstore.objects.lock().expect("objects").insert(later.clone(), vec![1; 64]);
        assert!(resume(&env).await.expect("carried on"));
        let mut both = vec![anew.token.clone(), later.clone()];
        both.sort();
        assert_eq!(c.objects(), both, "the old escrow went, the one that came since stays");
        assert!(opens_the_lock(&c, &anew.words).await && opens_an_escrow(&c, &anew.words).await);
        a.db.close().await;
        c.db.close().await;
    }

    // ── Round 8 of pq/recreate-fixes ─────────────────────────────────────

    /// H. The replacing write is made over what the device saw at the
    /// address of its words too (`was`).
    ///
    /// (a) C saw the old escrow, its own and one of words that wait on
    /// another device, and is sent to remove the two others. Between its
    /// look and its write the person confirms those other words: their
    /// replace removes the escrow of C and the old one. Every record the
    /// storage holds now is one C saw — but the escrow of its words is no
    /// longer what it saw: refused, C looks again, finds it gone and
    /// ends. Before, the write of C put its escrow back and removed the
    /// one confirmed after it: the last write in place of the last word.
    /// (b) The escrow of the words never stood, and one arrives at their
    /// address right before the write (`was=none`): refused, looked at
    /// again, and written over what the second look saw.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_replacing_write_is_made_over_the_escrow_of_its_words_as_seen() {
        let third = "ab".repeat(32);
        // (a)
        let a = Device::new(true).await;
        let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let c = Device::at(a.vstore.clone(), true).await;
        let env = c.env(&NoShares);
        let anew = first_prepare(&env, PIN, false, true).await.expect("issued anew on C");
        c.vstore.objects.lock().expect("objects").insert(third.clone(), vec![1; 64]);
        *c.vstore.gone_before_replace.lock().expect("gone") = vec![first.token.clone(), anew.token.clone()];
        let puts = c.vstore.count("PUT");
        let refused = confirm(&env, &anew.token, None).await.expect_err("the escrow of the words changed since the look");
        assert_eq!(refused.code, words::ESCROW_NOT_STORED, "what the next pass gets past");
        // (The write before the look: the escrow beside what stood.)
        assert_eq!(c.vstore.count("PUT"), puts + 2, "one replacing write, refused; the second look sent none");
        assert_eq!(c.objects(), vec![third.clone()], "the words confirmed since stand alone");
        let pending = waiting(&c).await;
        assert!(pending.confirmed() && !pending.replaces(), "the mark is taken back");
        assert_eq!(resume(&env).await.expect_err("ended").code, words::ISSUED_ELSEWHERE);
        assert_eq!(c.objects(), vec![third.clone()], "and are not removed by words confirmed before them");
        assert!(load_pending(&c.boxed).await.expect("box").is_none(), "the words are given up");
        a.db.close().await;
        c.db.close().await;

        // (b)
        let a = Device::new(true).await;
        first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        a.vstore.objects.lock().expect("objects").insert(third.clone(), vec![1; 64]);
        let c = Device::at(a.vstore.clone(), true).await;
        let env = c.env(&NoShares);
        let anew = first_prepare(&env, PIN, false, true).await.expect("issued anew on C");
        assert!(waiting(&c).await.no_room, "two escrows stand: nothing is written before the person's word");
        *c.vstore.before_replace.lock().expect("before_replace") = Some((anew.token.clone(), vec![1; 64]));
        let puts = c.vstore.count("PUT");
        confirm(&env, &anew.token, None).await.expect("looked at again, and written");
        // (The write before the look, for which there was no room.)
        assert_eq!(c.vstore.count("PUT"), puts + 3, "the first replacing write saw nothing there and was refused");
        assert_eq!(c.objects(), vec![anew.token.clone()], "one set of words");
        assert!(opens_the_lock(&c, &anew.words).await && opens_an_escrow(&c, &anew.words).await);
        a.db.close().await;
        c.db.close().await;
    }

    /// H, the repeat. The replacing write of C was stored and the old
    /// escrow could not be removed; words of another device wait beside
    /// them since. The repeat is refused for that record and writes
    /// nothing; C removes the old escrow itself — and meanwhile the
    /// person confirms the other words, whose replace removes the escrow
    /// of C. The escrow is looked at once more before the lock changes:
    /// it is gone beside another one, and the confirmation ends. Before,
    /// the pass went on and put the lock under words no escrow holds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_repeat_that_wrote_nothing_looks_at_its_escrow_once_more() {
        let later = "ab".repeat(32);
        let a = Device::new(true).await;
        let first = first_setup(&a.env(&NoShares), PIN, false).await.expect("first");
        let c = Device::at(a.vstore.clone(), true).await;
        let env = c.env(&NoShares);
        let anew = first_prepare(&env, PIN, false, true).await.expect("issued anew on C");
        *c.vstore.fail_delete.lock().expect("fail_delete") = true;
        let failed = confirm(&env, &anew.token, None).await.expect_err("the other escrow could not be removed");
        assert_eq!(failed.code, code::STORAGE);
        let pending = waiting(&c).await;
        assert!(pending.replaced && !pending.swept, "stored, the rest not removed");
        *c.vstore.fail_delete.lock().expect("fail_delete") = false;

        c.vstore.objects.lock().expect("objects").insert(later.clone(), vec![1; 64]);
        *c.vstore.gone_after_delete.lock().expect("gone") = vec![anew.token.clone()];
        assert_eq!(resume(&env).await.expect_err("ended").code, words::ISSUED_ELSEWHERE);
        assert!(!c.objects().contains(&first.token), "what the first write was sent to remove went");
        assert_eq!(c.objects(), vec![later.clone()], "the words confirmed since stand alone");
        assert!(load_pending(&c.boxed).await.expect("box").is_none(), "the words are given up");
        assert!(!opens_the_lock(&c, &anew.words).await, "the lock is not under words without an escrow");
        a.db.close().await;
        c.db.close().await;
    }

    /// QA 2026-12-10, SW-1: another key signs on a device whose box keeps
    /// the Recovery Key of the account before. Nothing is written under
    /// it, and nothing is asked of vstore for it: the key and all that
    /// goes with it are forgotten, the shares kept for others too, and the
    /// new account has no words until it issues its own — which works.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_words_of_another_account_are_forgotten_and_never_written_under() {
        let a = Device::new(false).await;
        let first = first_setup(&a.env(&NoShares), "", false).await.expect("words of A");
        let holder = crate::second_wrap::holder(&a.boxed).await.expect("box");
        assert_eq!(holder, Some(a.signer.pubkey().await.expect("pubkey")), "the words are A's");
        a.lock.secret_box(crate::trustee::BOX_SHARES).put("share-of-a-friend", b"given to A").await.expect("share");

        // B on the same device: the storage answers B alone.
        let b = signer([0x43; 32]);
        *a.vstore.identity.lock().expect("identity") = Some(b.pubkey().await.expect("pubkey"));
        let store = crate::escrow::HttpEscrowStore::new(a.vstore.clone(), b.clone());
        let sources = Sources { signer: b.as_ref(), ..a.sources() };
        let asked = a.vstore.requests.lock().expect("requests").len();
        let refused = crate::overwritten::refresh(&sources, &store, &a.boxed, true).await.expect_err("never under A's words");
        assert_eq!(refused.code, words::ESCROW_TAKEN);
        assert_eq!(a.vstore.requests.lock().expect("requests").len(), asked, "nothing asked of vstore");
        assert!(escrow::load_rk(&a.boxed).await.expect("box").is_none(), "A's key is forgotten");
        assert!(escrow::load_state(&a.boxed).await.expect("box").is_none());
        assert!(crate::second_wrap::holder(&a.boxed).await.expect("box").is_none());
        assert!(a.lock.secret_box(crate::trustee::BOX_SHARES).names().await.expect("names").is_empty());
        assert!(a.objects().contains(&first.token), "A's escrow stands, untouched");
        assert!(!crate::overwritten::refresh(&sources, &store, &a.boxed, true).await.expect("no words, nothing to do"));

        // B's own words: issued and written under B.
        let env = Env { sources, store: &store, boxed: &a.boxed, shares: &NoShares };
        let issued = first_setup(&env, "", false).await.expect("words of B");
        assert_eq!(crate::second_wrap::holder(&a.boxed).await.expect("box"), Some(b.pubkey().await.expect("pubkey")));
        assert!(a.objects().contains(&issued.token));
        a.db.close().await;
    }

    /// QA 2026-12-10, AL-1: a device that waits for a confirmation by a
    /// link reads no escrow to confirm itself — each read is a card «someone
    /// read your 12 words» on the other devices —, nor once the link
    /// brought the secret, nor when it joins a vault after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_link_confirmation_reads_no_escrow() {
        let y = Device { pq: Some(crate::escrow::testing::FakePq::default()), ..Device::new(false).await };
        y.pq().hold(1, PQS);
        let issued = first_setup(&y.env(&NoShares), "", false).await.expect("first");

        let x = y.beside(false).await;
        x.restored(&issued.words).await;
        *x.pq().secret.lock().expect("secret") = None;
        x.pq().confirm_needed(1);
        let until = crate::api::now().expect("now") + 600;
        crate::link::note_confirming(&x.db, Some(until)).await;
        let gets = y.vstore.count("GET");
        let _ = x.refresh().await;
        let _ = crate::overwritten::refresh(&x.sources(), &x.store, &x.boxed, true).await;
        assert_eq!(y.vstore.count("GET"), gets, "nothing read while the link confirms");

        // The link brought the secret.
        x.pq().hold(1, PQS);
        crate::link::note_confirming(&x.db, None).await;
        let _ = crate::overwritten::refresh(&x.sources(), &x.store, &x.boxed, true).await;
        assert_eq!(y.vstore.count("GET"), gets, "nothing read once confirmed");

        // And a vault joined after it: the escrow names it, read for nothing.
        save_binding(
            &x.db,
            &VaultBinding {
                vault_id: "7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f".into(),
                vmk_b64: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x78; 32]),
            },
        )
        .await
        .expect("binding");
        assert!(x.refresh().await.expect("written with the vault"));
        assert_eq!(y.vstore.count("GET"), gets, "nothing read for the join");
        let (_, plain) = x.plain_of(&issued.words).await;
        assert_eq!(plain.base.sync.vault_id, "7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f");
        assert_eq!(carried(&plain), Some((1, PQS)), "the secret stays in the escrow");

        // Without a link under way the same device reads to confirm itself.
        let w = y.beside(false).await;
        w.restored(&issued.words).await;
        *w.pq().secret.lock().expect("secret") = None;
        w.pq().confirm_needed(1);
        let gets = y.vstore.count("GET");
        let _ = w.refresh().await;
        assert_eq!(y.vstore.count("GET"), gets + 1, "the read of a confirmation by the words");
        y.db.close().await;
        x.db.close().await;
        w.db.close().await;
    }
}
