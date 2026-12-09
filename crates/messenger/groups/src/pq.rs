// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The post-quantum care of the key of a private group (task 3б of
//! internal/pq-plan.md; the wire document, «Гибридные конверты ключа
//! группы»).
//!
//! - Which envelope each holder of a key gets is decided where the key is
//!   sealed (`GroupService::envelopes_for`): the hybrid one for whoever
//!   has a post-quantum key this device holds, the classical one for
//!   whoever the relays said has no key record — a whole answer, within
//!   its hour ([`GroupPq::no_record`]) — and none for the rest: silence
//!   is not «no record», so a holder of whom nothing is known waits for
//!   the word ([`Word`]) and is handed the key in a gift wrap when it
//!   came (`serve_owed`). The author says in the signed operation when
//!   every holder got a hybrid envelope (`Op::hybrid`), and that word, of
//!   the key the journal calls current, is the mark «группа защищена»
//!   ([`GroupPqView`]).
//! - A key the journal calls hybrid is never sealed classically by this
//!   device afterwards: a welcome, a delivery of keys and an answer to a
//!   request leave it out for whoever has no post-quantum key here, and
//!   where the current key itself would have to go to such a member the
//!   group gets a new one instead (`maintain`, `operate`), whose
//!   operation says nothing of hybrid: the mark goes off for everybody
//!   by the journal.
//! - A manager's device brings a new key by itself once every holder has
//!   a post-quantum key and the current one is not protected
//!   (`upgrade_due`).
//! - A hybrid envelope this device cannot open (no secret of the account
//!   here, or another one) is kept and tried again when the secret
//!   changes (`keep_envelope`, `retry_kept`); one whose secret did not
//!   read is kept and tried again soon (`pq_retry_round`).
//! - A key that never came is asked of the members who hold it
//!   (`request_keys`, `on_key_request`, `on_key_answer`).

use crate::keys::GroupKey;
use crate::log::OpLog;
use crate::op::{GroupKind, KeyId, Op, OpId};
use crate::roles::Role;
use crate::service::{me_of, GroupService, Outcome, MEMBERSHIP_JOINED};
use crate::wire::{self, SecretEnvelope};
use async_trait::async_trait;
use messenger_core::traits::UiEvent;
use messenger_core::{Context, MessengerError, PubKey, Result};
use messenger_dm::wrap::Wake;
use messenger_store::groups as repo;
use messenger_store::settings;
use nostr::key::Keys;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use veydan_pq::{KemPublicKey, KemSecret};

/// The mark «группа защищена» of a group changed, or who of its members
/// has no post-quantum key: the payload is the [`GroupPqView`]. Not told
/// for the first look at a group (the page reads `group_pq_state` when it
/// opens).
pub const UI_EVENT_GROUP_PQ: &str = "group.pq";

/// The first gap between two retries of what was kept because the secret
/// of the device did not read (`GroupService::pq_retry_round`), doubled
/// while the reads keep failing up to [`UNREAD_MAX_SECS`].
pub const UNREAD_FIRST_SECS: i64 = 5;
/// The longest gap between two such retries.
pub const UNREAD_MAX_SECS: i64 = 300;

/// Hybrid envelopes kept for one group until the secret of the account
/// opens them.
pub const MAX_KEPT_ENVELOPES: usize = 16;
/// Keys of one group remembered as having come here under a classical
/// seal while the journal calls them hybrid (`group.<gid>.pq.classical`).
pub const MAX_CLASSICAL_KEYS: usize = 64;
/// A key is asked for again no sooner than this after the last asking,
/// whatever changed.
pub const KEY_ASK_FLOOR_SECS: i64 = 600;
/// The waits before the second, the third and every later asking for the
/// same keys.
pub const KEY_ASK_GAPS_SECS: [i64; 3] = [3600, 6 * 3600, 24 * 3600];
/// Members one asking goes to: the managers, and from the third asking
/// as many other members.
pub const KEY_ASK_PEERS: usize = 8;
/// One asker is answered once in this long in one group.
pub const KEY_ANSWER_EVERY_SECS: i64 = 300;
/// A request older than this is not answered: the relay's term of a
/// wrap, after which the asker has asked again.
pub const KEY_REQUEST_TTL_SECS: i64 = 7 * 24 * 3600;
/// Keys of one group this device owes to holders it did not seal them
/// to, for want of the word of the relays about them
/// (`group.<gid>.pq.owed`): past this the oldest are forgotten, and their
/// holders ask for the key themselves (`request_keys`).
pub const MAX_OWED_KEYS: usize = 512;
/// After a try that did not end in a protected key, a manager's device
/// brings the new key of an upgrade by itself no sooner than this in
/// one group, doubling after each more.
pub const UPGRADE_EVERY_SECS: i64 = 600;
/// A manager's device brings no new key for a key that came under a
/// classical seal (the journal calls the current key hybrid, and this
/// device does not: `group.<gid>.pq.classical`) sooner than this after
/// the last upgrade it made in the group, whatever came of that one: the
/// upgrades that ended in a protected key count too. A new key costs the
/// manager a hybrid envelope for every holder, and a key sent again under
/// a classical seal costs whoever sends it one small event: without the
/// floor that is a loop the sender drives. The time is kept across
/// restarts (`group.<gid>.pq.upgraded`). An upgrade the journal itself
/// asks for (its last key is not hybrid, and every holder has a key now:
/// somebody who came without one turned the protection on) is not held
/// back: only a manager's operation makes that state.
pub const UPGRADE_FLOOR_SECS: i64 = 3600;
/// A member's device asks the managers for a new key again (the same key,
/// still current and exposed) no sooner than this (`tell_exposed`).
pub const KEY_EXPOSED_AGAIN_SECS: i64 = 24 * 3600;
/// A manager's device takes one `group.key.exposed` of a sender in a group
/// in this long (`on_key_exposed`): the change of key it brings costs a
/// hybrid envelope for every holder.
pub const KEY_EXPOSED_EVERY_SECS: i64 = 24 * 3600;

/// The post-quantum keys as the group service needs them: whose keys
/// this device holds, a look at the relays for those it does not, and
/// the secret of this device. The runtime gives it (`messenger-runtime`,
/// over `pqkeys`); without one every key is unknown and nothing is ever
/// hybrid, as in a build before this.
#[async_trait]
pub trait GroupPq: Send + Sync {
    /// The post-quantum key of `who` this device holds: of its cache
    /// alone, which never forgets a key (the ratchet of the key
    /// records), so a relay that hides a record brings no classical
    /// envelope back. Mine is the key of my account as this device knows
    /// it: the one its gift wraps to myself are sealed to. The same
    /// answer as the directory of the wraps gives (`messenger_dm::pq`),
    /// and as there an `Err` is a failure of this device (its database),
    /// never «no key»: were it taken for one, a broken read would send a
    /// classical envelope to a key held.
    async fn key_of(&self, who: &PubKey, me: &PubKey) -> Result<Option<KemPublicKey>>;

    /// One look at the relays of `server` (`None`: the home set) for the
    /// key records of `who`: bounded in time, at most once in a while
    /// for each of them. What it finds is in `key_of` afterwards; a
    /// lookup that is refused or finds nothing leaves the key unknown.
    async fn ensure(&self, who: &[PubKey], server: Option<&str>, me: &PubKey);

    /// [`Self::ensure`] made now, whenever the keys were asked for before:
    /// for what lets somebody in out of the gate of the ingress
    /// (`GroupService::admit_accepted`), where a look an hour ago that
    /// found nothing must not bring a new key in mixed envelopes.
    ///
    /// Whether the relays were asked: `false` when nothing could be (no
    /// relay connected, silent mode), and then «no key» is no answer.
    async fn ensure_now(&self, who: &[PubKey], server: Option<&str>, me: &PubKey) -> bool {
        self.ensure(who, server, me).await;
        true
    }

    /// Whether the relays of `server` (`None`: the home set) said that
    /// `who` has no key record — a whole answer, lately enough to go by
    /// (the runtime: within the hour, `pqkeys::PqKeys::none_known`; of my
    /// own account, the word of its home relays in this session). The
    /// very answer a wrap with words goes under NIP-44 by
    /// (`messenger_dm::PqDirectory::no_record`), and the only thing a
    /// classical envelope of a key of a private group goes by: a look
    /// that found nothing because a relay said nothing is no such word.
    /// An `Err` is a failure of this device, never «none».
    async fn no_record(&self, who: &PubKey, server: Option<&str>, me: &PubKey) -> Result<bool>;

    /// A key of a group was not sealed to `who` for want of that word:
    /// the host asks the relays behind and tells when the word came (the
    /// runtime: `pqkeys::PqKeys::want_word`, `pq.peer_word`).
    fn word_wanted(&self, who: &PubKey, server: Option<&str>, me: &PubKey);

    /// The post-quantum secret of this device, when it holds one: what
    /// envelopes and wraps are opened with, whatever the account's record
    /// says of it. An `Err` is a failure of this device to read it (its
    /// database, the box of its secrets), never «no secret»: were it taken
    /// for one, a hybrid envelope would wait for a secret that is here.
    async fn secret(&self) -> Result<Option<KemSecret>>;

    /// The secrets this device held before that one, the latest first
    /// (decision D21 of internal/pq-plan.md): an envelope sealed to the
    /// key of an earlier generation that was still on its way when the
    /// secret changed opens with one of them. For opening alone: no
    /// envelope is sealed to them. None where nothing keeps them; an
    /// `Err`, as of [`Self::secret`], is a failure to read them.
    async fn earlier(&self) -> Result<Vec<KemSecret>> {
        Ok(Vec::new())
    }

    /// Whether the secret of this device is the one the key record of the
    /// account `me` names (the runtime's `PqState::Ready`): an answer
    /// sealed to the account's key opens here. Only such a device asks
    /// for a key the journal calls hybrid (`request_keys`); one with an
    /// older secret, another one under the same generation, or none,
    /// would get an answer it cannot open, and ask again for ever.
    /// Opening does not ask this: an envelope sealed to the secret the
    /// device holds opens with it all the same.
    async fn ready(&self, me: &PubKey) -> bool;

    /// Moves whenever the secret of this device does (installed,
    /// replaced, removed): what waited for it is tried again.
    fn secret_changes(&self) -> u64;
}

/// What a device knows of the post-quantum protection of a group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupPqView {
    pub group_id: String,
    /// Whether the mark can be shown at all: a private group I am in. A
    /// public group never has it: its key is the link.
    pub applies: bool,
    /// «Группа защищена»: the operation that brought the current key (the
    /// first that announced it) says every envelope of it was a hybrid
    /// one, and the key did not reach this device under a classical seal
    /// — neither my envelope nor a note that carried it
    /// (`group.<gid>.pq.classical`) — nor sat in a sync vault of this
    /// account that the nsec alone opens (`group.<gid>.pq.exposed`,
    /// `GroupService::pq_vault_closed`). The journal says the first, so
    /// every device of every member answers alike once it has the same
    /// journal; the marks are of this device.
    pub protected: bool,
    /// The members no post-quantum key of whom this device holds (hex,
    /// sorted): who the group waits for. This device's knowledge: while
    /// `protected` it only says a key record has not reached it yet.
    pub missing: Vec<String>,
    /// A hybrid envelope of a key of this group waits here for the
    /// secret of the account, which this device does not hold: it is to
    /// be confirmed by another device of the account (`NeedsConfirm`).
    pub waits_for_secret: bool,
}

impl GroupPqView {
    fn none(group_id: &str) -> Self {
        Self { group_id: group_id.to_string(), applies: false, protected: false, missing: Vec::new(), waits_for_secret: false }
    }

    pub fn event(&self) -> UiEvent {
        UiEvent { name: UI_EVENT_GROUP_PQ.into(), payload: serde_json::to_value(self).unwrap_or_default() }
    }
}

/// A hybrid envelope of mine that does not open yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    /// The operation it came with.
    op: String,
    /// The key it holds.
    key: String,
    /// The envelope as it travelled.
    ct: String,
    /// This device had a secret and it did not open the envelope.
    #[serde(default)]
    other: bool,
    /// Kept because the secret of this device did not read (its
    /// database, the box of its secrets): which secret it waits for is
    /// not known yet, so it waits for no confirmation on another device
    /// (`waits_for_secret`) until a read says.
    #[serde(default)]
    unread: bool,
}

/// The asking for keys that is open for a group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Asked {
    keys: Vec<String>,
    times: u32,
    at: i64,
}

/// A key of the group this device is to hand to `who` once the relays
/// have said whether they have a key record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Owed {
    who: String,
    key: String,
}

/// Keys of a group handed to `who` in a note of an outcome
/// (`GroupService::serve_owed`, [`Outcome::handed`]). They are owed until
/// the host has queued the note and said so
/// ([`GroupService::owed_handed`]): a process that stops between the
/// two hands them over once more, and loses neither the note nor the
/// debt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handed {
    pub group_id: String,
    /// Hex pubkey.
    pub who: String,
    /// Ids of the keys.
    pub keys: Vec<String>,
}

/// What this device knows of the post-quantum key of somebody a key of
/// the group is to go to (`GroupService::pq_word`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Word {
    /// A key of theirs is held: hybrid, whatever a relay says now.
    Key,
    /// The relays said they have no record ([`GroupPq::no_record`]):
    /// classical, by that word.
    NoRecord,
    /// Neither: nothing of the group's keys goes to them until the word
    /// came. It is wanted from now on ([`GroupPq::word_wanted`]).
    Unknown,
}

/// What the care keeps in memory, lost with the process.
#[derive(Default)]
pub(crate) struct PqMem {
    /// The view last computed of each group, and the journal it was
    /// computed from (the version of its state).
    told: HashMap<String, (u64, GroupPqView)>,
    /// The upgrades tried here: when, and how many in a row.
    upgraded: HashMap<String, (i64, u32)>,
    /// When each asker was last answered, by group.
    answered: HashMap<(String, String), i64>,
    /// The rounds of retry of what was kept because the secret of this
    /// device did not read (`GroupService::pq_retry_round`).
    unread: Unread,
}

/// The retry of envelopes kept because the secret did not read: a round
/// is owed after a failed read and taken no sooner than `next`; the gap
/// between rounds doubles from [`UNREAD_FIRST_SECS`] to
/// [`UNREAD_MAX_SECS`] while the reads keep failing, and is forgotten at
/// the first read that succeeds.
#[derive(Default)]
struct Unread {
    rounds: u64,
    owed: bool,
    next: i64,
    gap: i64,
}

fn kept_key(group_id: &str) -> String {
    format!("group.{group_id}.pq.kept")
}

fn asked_key(group_id: &str) -> String {
    format!("group.{group_id}.pq.request")
}

fn classical_key(group_id: &str) -> String {
    format!("group.{group_id}.pq.classical")
}

/// The keys of the group known here to have sat in a sync vault the nsec
/// alone opens (`GroupService::pq_vault_closed`, `on_key_exposed`).
fn exposed_key(group_id: &str) -> String {
    format!("group.{group_id}.pq.exposed")
}

/// The moment of the last pass that looked at the group
/// (`GroupService::pq_vault_closed`).
fn vault_pass_key(group_id: &str) -> String {
    format!("group.{group_id}.pq.vault_pass")
}

/// The key this member's device last asked a new one for, and when
/// (`GroupService::tell_exposed`), JSON of [`Told`].
fn exposed_told_key(group_id: &str) -> String {
    format!("group.{group_id}.pq.exposed_told")
}

/// The senders of `group.key.exposed` taken on this manager's device, and
/// when (`GroupService::on_key_exposed`): JSON, hex → seconds.
fn exposed_from_key(group_id: &str) -> String {
    format!("group.{group_id}.pq.exposed_from")
}

/// What a member's device told of an exposed key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    key: String,
    at: i64,
}

/// When this device last brought the key of an upgrade in the group, in
/// seconds: what [`UPGRADE_FLOOR_SECS`] is counted from after a restart.
fn upgraded_key(group_id: &str) -> String {
    format!("group.{group_id}.pq.upgraded")
}

fn owed_key(group_id: &str) -> String {
    format!("group.{group_id}.pq.owed")
}

/// The welcome to myself of the group was not sent for want of the word
/// of the home relays about my own account
/// (`GroupService::welcome_myself`): the care of the key sends it when
/// the word came.
pub(crate) fn welcome_waits_key(group_id: &str) -> String {
    format!("group.{group_id}.pq.welcome_waits")
}

fn is_key_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl GroupService {
    /// Where the post-quantum keys come from. Without one nothing is
    /// ever hybrid.
    pub fn set_pq(&self, pq: Option<Arc<dyn GroupPq>>) {
        *self.pq.lock().unwrap() = pq;
    }

    pub(crate) fn pq(&self) -> Option<Arc<dyn GroupPq>> {
        self.pq.lock().unwrap().clone()
    }

    /// `GroupPq::secret_changes`, for whoever watches it (the runtime).
    pub fn pq_secret_changes(&self) -> u64 {
        self.pq().map(|pq| pq.secret_changes()).unwrap_or(0)
    }

    /// The rounds of retry of what was kept because the secret of this
    /// device did not read: moves when such a round is due, and then the
    /// watcher (the runtime, every few seconds) tries again the groups
    /// that keep an envelope (`holds_kept`, `pq_refresh`) — soon, and not
    /// only when the secret changes or a session starts. A round is due
    /// at once after the first failed read, then no sooner than
    /// [`UNREAD_FIRST_SECS`] after the round before, the gap doubling up
    /// to [`UNREAD_MAX_SECS`] while the reads keep failing; a read that
    /// succeeds forgets the gap. Asked, not pushed: what is owed is
    /// handed out by the look that finds it due.
    pub fn pq_retry_round(&self) -> u64 {
        let now = self.clock.now().secs();
        let mut mem = self.pq_mem.lock().unwrap();
        let u = &mut mem.unread;
        if u.owed && now >= u.next {
            u.owed = false;
            u.rounds += 1;
            u.gap = if u.gap == 0 {
                UNREAD_FIRST_SECS
            } else {
                (u.gap * 2).min(UNREAD_MAX_SECS)
            };
            u.next = now + u.gap;
        }
        u.rounds
    }

    /// Whether an envelope of `group_id` is kept here, unopened. A list
    /// that did not read may hold one: the group is to be looked at.
    pub async fn holds_kept(&self, group_id: &str) -> bool {
        self.kept(group_id)
            .await
            .map_or(true, |kept| !kept.is_empty())
    }

    /// A round of retry could not look (the list of groups did not read):
    /// it is owed again, no sooner than the gap of the rounds says.
    pub fn pq_retry_owed(&self) {
        self.pq_mem.lock().unwrap().unread.owed = true;
    }

    /// A read of the secret of this device failed: a round of retry is
    /// owed ([`Self::pq_retry_round`]). Said once per round.
    pub(crate) fn pq_unread(&self, e: &MessengerError) {
        let mut mem = self.pq_mem.lock().unwrap();
        if !mem.unread.owed {
            eprintln!("messenger groups: the post-quantum secret of this device did not read, tried again soon: {e}");
        }
        mem.unread.owed = true;
    }

    /// A read of the secret succeeded: the gap of the retries is forgotten.
    fn pq_read(&self) {
        let mut mem = self.pq_mem.lock().unwrap();
        mem.unread.gap = 0;
        mem.unread.next = 0;
    }

    pub(crate) async fn pq_key_of(&self, who: &PubKey, me: &PubKey) -> Result<Option<KemPublicKey>> {
        match self.pq() {
            Some(pq) => pq.key_of(who, me).await,
            None => Ok(None),
        }
    }

    /// `GroupPq::secret`; none without a source of keys. A failed read
    /// owes a round of retry (`pq_unread`); one that succeeds forgets
    /// the gap of the retries (`pq_read`).
    pub(crate) async fn pq_secret(&self) -> Result<Option<KemSecret>> {
        let Some(pq) = self.pq() else { return Ok(None) };
        pq.secret()
            .await
            .inspect(|_| self.pq_read())
            .inspect_err(|e| self.pq_unread(e))
    }

    /// `GroupPq::earlier`; none without a source of keys. A failed read
    /// owes a round of retry (`pq_unread`); one that succeeds forgets
    /// the gap of the retries (`pq_read`).
    pub(crate) async fn pq_earlier(&self) -> Result<Vec<KemSecret>> {
        let Some(pq) = self.pq() else {
            return Ok(Vec::new());
        };
        pq.earlier()
            .await
            .inspect(|_| self.pq_read())
            .inspect_err(|e| self.pq_unread(e))
    }

    /// `GroupPq::ready`; never without a source of keys.
    pub(crate) async fn pq_ready(&self, me: &PubKey) -> bool {
        match self.pq() {
            Some(pq) => pq.ready(me).await,
            None => false,
        }
    }

    /// Whether this device holds no post-quantum key of `who`, having
    /// asked the relays of the group once when it had none — behind the
    /// caller under the gate of the ingress ([`Self::pq_ensure`]), where
    /// the answer is what is held now. What a key the journal calls
    /// hybrid is kept back by (`keys_for`): «no key held» is reason
    /// enough to keep one back, and no reason to seal anything
    /// classically — that goes by [`Self::pq_word`].
    pub(crate) async fn pq_lacks(&self, group_id: &str, who: &PubKey, me: &PubKey) -> Result<bool> {
        let Some(pq) = self.pq() else { return Ok(true) };
        if pq.key_of(who, me).await?.is_some() {
            return Ok(false);
        }
        let server = self.server_of(group_id).await?;
        self.pq_ensure(&pq, std::slice::from_ref(who), server.as_deref(), me).await;
        Ok(pq.key_of(who, me).await?.is_none())
    }

    /// What a key of the group goes to `who` by ([`Word`]): a key of
    /// theirs held here, after one look at the relays of the group when
    /// there was none ([`Self::pq_ensure`]: behind the caller under the
    /// gate of the ingress); else the word of the relays that they have
    /// no record; else nothing — and then the word is wanted. Without a
    /// source of keys everybody is without a record, as in a build
    /// before this.
    ///
    /// About my own account (`who == me`) nobody is looked for: the word
    /// is the one the session keeps of its own record
    /// ([`GroupPq::no_record`] of myself), which its own questions bring.
    pub(crate) async fn pq_word(&self, group_id: &str, who: &PubKey, me: &PubKey) -> Result<Word> {
        let Some(pq) = self.pq() else { return Ok(Word::NoRecord) };
        if pq.key_of(who, me).await?.is_some() {
            return Ok(Word::Key);
        }
        let server = self.server_of(group_id).await?;
        if who != me {
            self.pq_ensure(&pq, std::slice::from_ref(who), server.as_deref(), me).await;
            if pq.key_of(who, me).await?.is_some() {
                return Ok(Word::Key);
            }
        }
        if pq.no_record(who, server.as_deref(), me).await? {
            return Ok(Word::NoRecord);
        }
        pq.word_wanted(who, server.as_deref(), me);
        Ok(Word::Unknown)
    }

    /// The rule of every note that carries keys of a group — a welcome,
    /// `group.keys`, the answer to a request (`dm_keys`), to somebody
    /// else or to my own devices: silence is not «no record». The note is
    /// sealed by what is held (`dm_on`, `Ask::Held`), so it leaves only
    /// when this device holds a post-quantum key of `to` (the hybrid
    /// wrap) or the relays have said, whole and within the hour, that
    /// they have no record (NIP-44 by that word) — of my own account, the
    /// word of this session about its own record. Otherwise it is refused
    /// with the code of a message (`pq_peer_key_unknown`, of myself
    /// `pq_own_key_unknown`) and the word is wanted; who called decides
    /// what waits (row 138 of §11 of internal/pq-plan.md, round 8).
    pub(crate) async fn key_note_word(&self, group_id: &str, to: &PubKey, me: &PubKey) -> Result<()> {
        if self.pq_word(group_id, to, me).await? == Word::Unknown {
            let code = if to == me { messenger_dm::OWN_KEY_UNKNOWN } else { messenger_dm::PEER_KEY_UNKNOWN };
            return Err(MessengerError::Invalid(code.into()));
        }
        Ok(())
    }

    /// Whether the welcome to myself of the group waits for the word
    /// about my own account ([`welcome_waits_key`]).
    pub(crate) async fn welcome_waits(&self, group_id: &str) -> Result<bool> {
        Ok(settings::get(&self.store, &welcome_waits_key(group_id)).await?.is_some())
    }

    // ─── Keys owed until the word of the relays ─────────────────────────────

    /// The keys this device owes in `group_id`; `Err` when the store did
    /// not read, a value that does not parse is none.
    async fn owed(&self, group_id: &str) -> Result<Vec<Owed>> {
        Ok(settings::get(&self.store, &owed_key(group_id)).await?.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default())
    }

    async fn set_owed(&self, group_id: &str, owed: &[Owed]) -> Result<()> {
        if owed.is_empty() {
            return settings::delete(&self.store, &owed_key(group_id)).await;
        }
        settings::set(&self.store, &owed_key(group_id), &serde_json::to_string(owed)?).await
    }

    /// The list of the keys owed in the group, read, changed and written
    /// as one: the care of the key and the operations change it under the
    /// lock of the group, the host that has queued the notes of an
    /// outcome ([`Self::owed_handed`]) without it.
    async fn change_owed(&self, group_id: &str, change: impl FnOnce(&mut Vec<Owed>)) -> Result<()> {
        let _one = self.owed_lock.lock().await;
        let owed = self.owed(group_id).await?;
        let mut left = owed.clone();
        change(&mut left);
        if left != owed {
            self.set_owed(group_id, &left).await?;
        }
        Ok(())
    }

    /// The key `key` of the group was not sealed to `to` — no envelope
    /// in its operation, no answer to their request — because the relays
    /// have not said whether they have a key record: kept with the group
    /// (`group.<gid>.pq.owed`, at most [`MAX_OWED_KEYS`], the oldest
    /// forgotten first) until [`Self::serve_owed`] hands it over.
    pub(crate) async fn owe_keys(&self, group_id: &str, keys: &[KeyId], to: &[PubKey]) -> Result<()> {
        if keys.is_empty() || to.is_empty() {
            return Ok(());
        }
        self.change_owed(group_id, |owed| {
            for who in to {
                for key in keys {
                    let entry = Owed { who: who.as_hex().to_string(), key: key.0.clone() };
                    if !owed.contains(&entry) {
                        owed.push(entry);
                    }
                }
            }
            let skip = owed.len().saturating_sub(MAX_OWED_KEYS);
            owed.drain(..skip);
        })
        .await
    }

    /// The notes of an outcome that handed keys over are queued: those
    /// keys are owed no more ([`Handed`]). Called by the host after it
    /// queued what the outcome publishes, never before.
    pub async fn owed_handed(&self, handed: &[Handed]) -> Result<()> {
        for h in handed {
            self.change_owed(&h.group_id, |owed| owed.retain(|o| !(o.who == h.who && h.keys.contains(&o.key)))).await?;
        }
        Ok(())
    }

    /// Who this device owes a key of the group to (hex, sorted): those a
    /// key was not sealed to for want of the word of the relays, and has
    /// not been handed to since.
    pub async fn pq_owed(&self, group_id: &str) -> Result<Vec<String>> {
        let mut who: Vec<String> = self.owed(group_id).await?.into_iter().map(|o| o.who).collect();
        who.sort();
        who.dedup();
        Ok(who)
    }

    /// The keys owed in the group are handed to those the word has come
    /// about: `group.keys` from a manager (and to my own devices),
    /// `group.key.answer` from anybody else, in the wrap the word allows
    /// — the hybrid one to a key held, a classical one on the word that
    /// they have no record (`dm_keys`: the wrap is sealed by what is
    /// held, read here a moment before). A key the journal calls hybrid
    /// is not handed over on «no record»: it never leaves under a
    /// classical seal. Somebody still unknown stays owed and wanted, and
    /// the group is told to the host to come back
    /// ([`Outcome::waits`]); somebody who is out of the group is owed
    /// nothing more. What a note carries stays owed until the host has
    /// queued the note ([`Outcome::handed`], [`Self::owed_handed`]): the
    /// list is not written first, so a process that stops in between
    /// loses neither. The caller holds the group's lock, out of the gate
    /// of the ingress.
    pub(crate) async fn serve_owed(&self, keys: &Keys, group_id: &str, log: &OpLog, out: &mut Outcome) -> Result<()> {
        let owed = self.owed(group_id).await?;
        if owed.is_empty() {
            return Ok(());
        }
        let Some(pq) = self.pq() else { return self.set_owed(group_id, &[]).await };
        let me = me_of(keys);
        let s = log.state();
        let server = self.server_of(group_id).await?;
        let manager = s.role_of(&me).is_some_and(Role::is_manager);
        let announced = log.announced_keys();
        let mut order: Vec<String> = Vec::new();
        for o in &owed {
            if !order.contains(&o.who) {
                order.push(o.who.clone());
            }
        }
        // What is owed no more whatever is queued: to somebody out of the
        // group, of a key that is not here or may not go by this word.
        let mut gone: Vec<Owed> = Vec::new();
        let mut waits = false;
        for hex in order {
            let theirs: Vec<Owed> = owed.iter().filter(|o| o.who == hex).cloned().collect();
            let Some(who) = PubKey::parse(&hex) else {
                gone.extend(theirs);
                continue;
            };
            if s.disbanded || !(who == me || s.is_member(&who)) {
                gone.extend(theirs);
                continue;
            }
            let held = pq.key_of(&who, &me).await?.is_some();
            if !held && !pq.no_record(&who, server.as_deref(), &me).await? {
                pq.word_wanted(&who, server.as_deref(), &me);
                waits = true;
                continue;
            }
            let mut handed: Vec<GroupKey> = Vec::new();
            for o in &theirs {
                let id = KeyId(o.key.clone());
                let may = announced.get(&id).copied().is_some_and(|hybrid| !hybrid || held);
                match self.key(group_id, &id).await? {
                    Some(key) if may => handed.push(key),
                    _ => gone.push(o.clone()),
                }
            }
            if handed.is_empty() {
                continue;
            }
            let content = if manager || who == me {
                wire::dm_envelope(wire::T_KEYS, &wire::KeyDelivery { group_id: group_id.to_string(), keys: wire::encode_keys(&handed) })?
            } else {
                wire::dm_envelope(wire::T_KEY_ANSWER, &wire::KeyAnswer { group_id: group_id.to_string(), keys: wire::encode_keys(&handed) })?
            };
            match self.dm_keys(keys, group_id, log, &who, &handed, content, Wake::Nobody).await {
                // Owed until the host queued the note (`owed_handed`).
                Ok(publish) => {
                    out.publish.extend(publish);
                    out.handed.push(Handed { group_id: group_id.to_string(), who: hex.clone(), keys: handed.iter().map(|k| k.id().0).collect() });
                }
                Err(e) => {
                    out.notes.push(format!("group: a key owed was not handed over, tried again later: {e}"));
                    waits = true;
                }
            }
        }
        if waits && !out.waits.iter().any(|g| g == group_id) {
            out.waits.push(group_id.to_string());
        }
        if !gone.is_empty() {
            self.change_owed(group_id, |owed| owed.retain(|o| !gone.contains(o))).await?;
        }
        Ok(())
    }

    /// `GroupPq::ensure`, made here, or behind the caller when it runs
    /// under the gate of the ingress (`messenger_core::inbound::gated`): a
    /// handler of an event waits for no relay, for every event after it
    /// would wait too (internal/messenger-wire.md §0, «Под воротами приёма
    /// реле не ждут»; the same as `pqkeys::Directory::key_of` of the
    /// runtime). What the look behind finds is in `key_of` for the next
    /// operation; the caller goes on with what is held. Whether the look
    /// was made here.
    pub(crate) async fn pq_ensure(&self, pq: &Arc<dyn GroupPq>, who: &[PubKey], server: Option<&str>, me: &PubKey) -> bool {
        if messenger_core::inbound::gated() {
            let (pq, who, server, me) = (pq.clone(), who.to_vec(), server.map(str::to_string), me.clone());
            tokio::spawn(async move { pq.ensure(&who, server.as_deref(), &me).await });
            return false;
        }
        pq.ensure(who, server, me).await;
        true
    }

    // ─── Envelopes that wait for the secret ─────────────────────────────────

    /// The envelopes kept for `group_id`; `Err` when the store did not
    /// read, a value that does not parse is none.
    async fn kept(&self, group_id: &str) -> Result<Vec<Kept>> {
        let text = settings::get(&self.store, &kept_key(group_id)).await?;
        Ok(text
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default())
    }

    async fn set_kept(&self, group_id: &str, kept: &[Kept]) -> Result<()> {
        if kept.is_empty() {
            return settings::delete(&self.store, &kept_key(group_id)).await;
        }
        settings::set(&self.store, &kept_key(group_id), &serde_json::to_string(kept)?).await
    }

    /// The operations whose envelope for me is kept here, unopened.
    pub(crate) async fn kept_ops(&self, group_id: &str) -> Result<HashSet<String>> {
        Ok(self
            .kept(group_id)
            .await?
            .into_iter()
            .map(|k| k.op)
            .collect())
    }

    /// My envelope of `op`, opened with what this device holds: the inner
    /// answer is the envelope's. The outer `Err` is a failure of this
    /// device to read its secret (its database, the box of its secrets):
    /// the envelope is then neither opened nor refused nor waiting for a
    /// secret. The caller keeps it (`keep_envelope`), and it is tried
    /// again soon (`pq_retry_round`, `retry_kept`).
    pub(crate) async fn open_mine(
        &self,
        keys: &Keys,
        group_id: &str,
        op: &Op,
        envelope: &SecretEnvelope,
    ) -> Result<Result<Vec<u8>>> {
        let Some(key) = op.key.clone() else {
            return Ok(Err(MessengerError::Invalid(
                "group wire: an envelope of an operation without a key".into(),
            )));
        };
        let context = wire::EnvelopeContext { group_id: group_id.to_string(), key, author: op.author.clone() };
        // The secret is read only for an envelope that needs it.
        let kem = if wire::is_hybrid_envelope(envelope) {
            self.pq_secret().await?
        } else {
            None
        };
        let opened = wire::open_envelope_of(keys, kem.as_ref(), &context, envelope);
        // Not sealed to the secret of now: it may be sealed to one this
        // device held before it (an envelope on its way when the secret
        // changed). The earlier ones are tried in turn; when none opens it
        // the answer is the one of the secret of now, whichever were tried.
        if matches!(&opened, Err(MessengerError::Invalid(code)) if code == wire::ENVELOPE_OTHER_SECRET) {
            for earlier in self.pq_earlier().await? {
                if let Ok(secret) = wire::open_envelope_of(keys, Some(&earlier), &context, envelope) {
                    return Ok(Ok(secret));
                }
            }
        }
        Ok(opened)
    }

    /// A hybrid envelope of mine did not open (`wire::is_envelope_waiting`):
    /// it is kept, the newest [`MAX_KEPT_ENVELOPES`] of a group, and tried
    /// again when the secret of the device changes and at the start of a
    /// session (`retry_kept`). Nothing is wrong with it, and nothing is
    /// asked of anybody while it waits: its page is not asked for again,
    /// and no request for its key goes out from a device without a secret.
    /// One whose secret did not read (the outer `Err` of `open_mine`) is
    /// kept the same way, and tried again soon (`pq_retry_round`).
    pub(crate) async fn keep_envelope(&self, group_id: &str, op: &Op, envelope: &SecretEnvelope, why: &MessengerError) -> Result<()> {
        let Some(key) = &op.key else { return Ok(()) };
        // A secret that did not read says nothing of which secret the
        // envelope waits for: one kept already keeps what it said, a new
        // one is `unread` until a read says.
        let unread = !wire::is_envelope_waiting(why);
        let other = !unread
            && matches!(why, MessengerError::Invalid(code) if code == wire::ENVELOPE_OTHER_SECRET);
        let id = op.id().0;
        let mut kept = self.kept(group_id).await?;
        match kept.iter_mut().find(|k| k.op == id) {
            Some(_) if unread => return Ok(()),
            Some(k) if k.other == other && !k.unread => return Ok(()),
            Some(k) => (k.other, k.unread) = (other, false),
            None => {
                kept.push(Kept {
                    op: id,
                    key: key.0.clone(),
                    ct: envelope.ct.clone(),
                    other,
                    unread,
                });
                let over = kept.len().saturating_sub(MAX_KEPT_ENVELOPES);
                kept.drain(..over);
            }
        }
        self.set_kept(group_id, &kept).await
    }

    /// The envelopes kept for the secret, tried again with the secret this
    /// device holds now. One that opens is checked against its operation
    /// as any envelope is (`take_secret`) and gone; one whose key came
    /// another way, or whose operation the journal refused, is gone too;
    /// one that still waits stays. Whether a key came of it: what waited
    /// for the key has been taken then.
    pub(crate) async fn retry_kept(&self, keys: &Keys, group_id: &str, ctx: &Context, out: &mut Outcome) -> Result<bool> {
        let kept = self.kept(group_id).await?;
        if kept.is_empty() {
            return Ok(false);
        }
        let Some(log) = self.log(group_id).await? else { return Ok(false) };
        let me = &ctx.my_pubkey;
        let mut left = Vec::new();
        let mut new = false;
        for k in &kept {
            let id = OpId(k.op.clone());
            // An operation that still waits for a parent is not in the
            // journal yet: its envelope stays.
            let Some(op) = log.op(&id).cloned() else {
                left.push(k.clone());
                continue;
            };
            if log.rejection(&id).is_some() {
                continue;
            }
            let Some(announced) = op.key.clone() else { continue };
            if self.key(group_id, &announced).await?.is_some() {
                continue;
            }
            let envelope = SecretEnvelope { to: me.clone(), ct: k.ct.clone() };
            match self.open_mine(keys, group_id, &op, &envelope).await {
                Ok(Ok(bytes)) => {
                    new |= self
                        .take_secret(group_id, &op, &bytes)
                        .await?
                        .unwrap_or(false)
                }
                Ok(Err(e)) if wire::is_envelope_waiting(&e) => {
                    let other = matches!(&e, MessengerError::Invalid(code) if code == wire::ENVELOPE_OTHER_SECRET);
                    left.push(Kept {
                        other,
                        unread: false,
                        ..k.clone()
                    })
                }
                Ok(Err(_)) => {}
                // The secret did not read: the envelope stays as it was,
                // and is tried again soon.
                Err(_) => left.push(k.clone()),
            }
        }
        if left != kept {
            self.set_kept(group_id, &left).await?;
        }
        if new {
            self.drain(keys, group_id, ctx, out).await?;
            self.settle(keys, group_id, true, ctx, out).await?;
        }
        Ok(new)
    }

    /// An operation says every envelope of its key is hybrid, and mine is
    /// not: its author's word is false for me. Remembered of that key, so
    /// that this device never shows it as protected.
    pub(crate) async fn note_classical(&self, group_id: &str, op: &Op, mine: &SecretEnvelope) -> Result<()> {
        let Some(key) = &op.key else { return Ok(()) };
        if op.hybrid && !wire::is_hybrid_envelope(mine) {
            self.remember_classical(group_id, std::slice::from_ref(key)).await?;
        }
        Ok(())
    }

    /// The keys of the group that reached this device under a classical
    /// seal although the journal calls them hybrid (or did not know them
    /// yet), oldest first: `group.<gid>.pq.classical`, their ids joined by
    /// commas (a value of before, one id alone, reads as a list of one).
    async fn classical_keys(&self, group_id: &str) -> Result<Vec<String>> {
        self.marked_keys(&classical_key(group_id)).await
    }

    /// The keys of the group known here to have sat in a sync vault that
    /// the nsec alone opens (`pq_vault_closed`), oldest first:
    /// `group.<gid>.pq.exposed`, written as `group.<gid>.pq.classical`.
    async fn exposed_keys(&self, group_id: &str) -> Result<Vec<String>> {
        self.marked_keys(&exposed_key(group_id)).await
    }

    /// A list of key ids kept under the setting `name`, oldest first.
    async fn marked_keys(&self, name: &str) -> Result<Vec<String>> {
        let text = settings::get(&self.store, name).await?.unwrap_or_default();
        Ok(text.split(',').filter(|id| is_key_id(id)).map(String::from).collect())
    }

    /// `ids` came here under a classical seal: kept with the group, the
    /// newest [`MAX_CLASSICAL_KEYS`]. The mark is off on this device for
    /// whichever of them is current (`pq_state`); a key brought later is
    /// another id, so a genuinely hybrid one shows the mark again. Over
    /// the bound the oldest go, never the id of the current key: the mark
    /// reads this very list for it, and sixty-four old keys sent after it
    /// would otherwise light the mark again.
    async fn remember_classical(&self, group_id: &str, ids: &[KeyId]) -> Result<()> {
        self.remember_marked(group_id, &classical_key(group_id), ids).await
    }

    /// `ids` added to the list of the setting `name` of the group, by the
    /// rule of [`Self::remember_classical`].
    async fn remember_marked(&self, group_id: &str, name: &str, ids: &[KeyId]) -> Result<()> {
        let mut known = self.marked_keys(name).await?;
        let before = known.clone();
        for id in ids.iter().filter(|id| is_key_id(&id.0)) {
            known.retain(|k| k != &id.0);
            known.push(id.0.clone());
        }
        if known.len() > MAX_CLASSICAL_KEYS {
            let current = match self.log(group_id).await? {
                Some(log) => log.state().current_key.as_ref().map(|k| k.0.clone()),
                None => None,
            };
            while known.len() > MAX_CLASSICAL_KEYS {
                let Some(oldest) = known.iter().position(|k| Some(k) != current.as_ref()) else { break };
                known.remove(oldest);
            }
        }
        if known == before {
            return Ok(());
        }
        settings::set(&self.store, name, &known.join(",")).await
    }

    /// The pass over the groups when the sync vault the archive of this
    /// account goes into was open to whoever computes the nsec (under the
    /// passphrase of the nsec alone, only wrapped again, or with another
    /// way to its key) and is not any more, from `before` on (unix
    /// seconds; `crate::vault::vault_step`): made anew under the
    /// passphrase v2, or left (internal/messenger-wire.md §4, «Ключ,
    /// лежавший в хранилище под одним nsec»). The archive put the keys of
    /// the groups into it (`group.<id>.key.<kid>`, the entity
    /// `messenger_secret`), and the vault before is kept on the server for
    /// a while and may have been copied: whoever computes the nsec opens
    /// it and reads with those keys whatever is sealed with them later.
    ///
    /// The time itself is kept for good ([`Self::note_vault_closed_at`])
    /// and covers every key announced before its second, whenever it comes
    /// ([`Self::vault_exposed`]). The pass adds what the date cannot tell:
    /// the current key of a private group I am in, here before the moment
    /// though dated up to `wire::OP_SKEW_SECS` after it, is remembered as
    /// exposed (`group.<gid>.pq.exposed`). Operations are dated after the
    /// newest one of the journal (`GroupService::operate`), so a group made,
    /// joined and upgraded in one second carries a key dated a second or two
    /// ahead of the clock; and an author's clock may run ahead as far as an
    /// operation is taken. Only the pass can be this lenient: it sees the
    /// key that is current at the moment, and it runs once for each group
    /// and each `before` (`group.<gid>.pq.vault_pass`) — a pass made again
    /// after it was cut short does not mark the key a manager's device
    /// brought since. The reading of the moment at every look stays strict
    /// (before its second): lenient, it would call exposed each new key
    /// brought in the minutes after the moment, and bring another, for
    /// ever. The mark is then off for the key on this device (`pq_state`);
    /// a manager's device brings a new key at the next look (`upgrade_due`,
    /// with no floor), a member's device asks the managers for one
    /// (`group.key.exposed`). Whether the key was marked now. The caller
    /// holds the group's lock.
    pub async fn pq_vault_closed(&self, group_id: &str, before: i64) -> Result<bool> {
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(false) };
        if row.membership != MEMBERSHIP_JOINED || row.kind != "private" {
            return Ok(false);
        }
        let Some(log) = self.log(group_id).await? else { return Ok(false) };
        let s = log.state();
        if s.kind != GroupKind::Private || s.disbanded {
            return Ok(false);
        }
        let Some(current) = s.current_key.clone() else { return Ok(false) };
        let passed = settings::get(&self.store, &vault_pass_key(group_id)).await?;
        if passed.as_deref() == Some(before.to_string().as_str()) {
            return Ok(false);
        }
        // Not dated: taken as before, on the side of caution.
        let marked = if log.announced_at(&current).is_some_and(|at| at > before.saturating_add(wire::OP_SKEW_SECS)) || self.exposed_keys(group_id).await?.contains(&current.0) {
            false
        } else {
            self.remember_marked(group_id, &exposed_key(group_id), std::slice::from_ref(&current)).await?;
            true
        };
        settings::set(&self.store, &vault_pass_key(group_id), &before.to_string()).await?;
        Ok(marked)
    }

    /// The moment the archive of this account stopped going into a vault
    /// the nsec alone opens ([`crate::vault::VAULT_CLOSED_AT`]): kept as the
    /// latest one told, never taken back.
    /// Whether it moved.
    pub async fn note_vault_closed_at(&self, at: i64) -> Result<bool> {
        if self.vault_closed_at().await?.is_some_and(|known| known >= at) {
            return Ok(false);
        }
        settings::set(&self.store, crate::vault::VAULT_CLOSED_AT, &at.to_string()).await?;
        Ok(true)
    }

    async fn vault_closed_at(&self) -> Result<Option<i64>> {
        Ok(settings::get(&self.store, crate::vault::VAULT_CLOSED_AT).await?.and_then(|t| t.parse::<i64>().ok()))
    }

    /// Whether the current key of the group is known here to have sat in a
    /// sync vault the nsec alone opens: marked so (the pass, a member's
    /// word: `group.<gid>.pq.exposed`), or announced in a second before the
    /// moment the archive of this account stopped going into such a vault
    /// ([`crate::vault::VAULT_CLOSED_AT`]) — whenever the journal brings
    /// it: an operation that comes late, an older key current again, a
    /// group I was in before it. Not a group I came into after the moment
    /// (my last admission, by the journal, dated after it): the key never
    /// lay in my vault — a group with open history hands a newcomer the
    /// keys of before. Read at every look, never kept per key: what the
    /// journal says now decides. Strict, before the second of the moment: a
    /// key dated after it — ahead of the clock, by the order of the journal
    /// or a clock that runs ahead — counts only when the pass marked it
    /// ([`Self::pq_vault_closed`]); a device that knows the moment alone
    /// (it never saw the vault open, or the key came after the pass) does
    /// not count it. Lenient here, each new key brought in the minutes
    /// after the moment would count too, and bring another. A key dated
    /// behind by the clock of its author (a clock behind is not bounded)
    /// may count as before: one change of key more.
    pub(crate) async fn vault_exposed(&self, group_id: &str, log: &OpLog, me: &PubKey) -> Result<bool> {
        let Some(current) = &log.state().current_key else { return Ok(false) };
        if self.exposed_keys(group_id).await?.contains(&current.0) {
            return Ok(true);
        }
        let Some(closed_at) = self.vault_closed_at().await? else { return Ok(false) };
        if !log.announced_at(current).is_some_and(|at| at < closed_at) {
            return Ok(false);
        }
        Ok(!log.member_since(me).is_some_and(|at| at > closed_at))
    }

    /// A member's device whose copy of the current key sat in a sync vault
    /// the nsec alone opens ([`Self::vault_exposed`]) asks the managers for
    /// a new one: `group.key.exposed { group_id, key }`, a gift wrap to the
    /// owner and the managers (at most [`KEY_ASK_PEERS`]), by the general
    /// rule of the wraps (hybrid to whoever has a key here). Once for a
    /// key, again after [`KEY_EXPOSED_AGAIN_SECS`] while it is still
    /// current (`group.<gid>.pq.exposed_told`) — a manager takes no word
    /// for a key younger than that ([`Self::on_key_exposed`]). Nothing on a
    /// manager's device (it brings the key itself), and nothing while no
    /// new key could be hybrid: the mark does not apply (a group of one) or
    /// a holder has no post-quantum key here (`missing`).
    pub(crate) async fn tell_exposed(&self, keys: &Keys, group_id: &str, log: &OpLog, me: &PubKey, out: &mut Outcome) -> Result<()> {
        let s = log.state();
        if s.kind != GroupKind::Private || s.disbanded || !s.is_member(me) || s.role_of(me).is_some_and(Role::is_manager) {
            return Ok(());
        }
        let Some(current) = s.current_key.clone() else { return Ok(()) };
        if !self.vault_exposed(group_id, log, me).await? {
            return Ok(());
        }
        let view = self.pq_state(group_id, me).await?;
        if !view.applies || !view.missing.is_empty() {
            return Ok(());
        }
        let now = self.now();
        let told: Option<Told> = settings::get(&self.store, &exposed_told_key(group_id)).await?.and_then(|t| serde_json::from_str(&t).ok());
        if told.is_some_and(|t| t.key == current.0 && now < t.at.saturating_add(KEY_EXPOSED_AGAIN_SECS)) {
            return Ok(());
        }
        let mut to: Vec<PubKey> = vec![s.owner.clone()];
        to.extend(s.managers().into_iter().filter(|p| p != &s.owner));
        to.retain(|p| p != me);
        to.truncate(KEY_ASK_PEERS);
        if to.is_empty() {
            return Ok(());
        }
        let content = wire::dm_envelope(wire::T_KEY_EXPOSED, &wire::KeyExposed { group_id: group_id.to_string(), key: current.0.clone() })?;
        for peer in &to {
            out.publish.extend(self.dm(keys, group_id, peer, content.clone(), false, Wake::Nobody).await?);
        }
        let told = Told { key: current.0, at: now };
        settings::set(&self.store, &exposed_told_key(group_id), &serde_json::to_string(&told)?).await
    }

    /// `group.key.exposed` came: a member's copy of the key sat in a sync
    /// vault the nsec alone opened. Taken only on a manager's device, only
    /// from a holder of the current key (not myself), only for the current
    /// key, at most once for a key (one already marked is passed by), never
    /// for a key younger than [`KEY_EXPOSED_AGAIN_SECS`] by the journal (a
    /// floor every manager reads alike, whoever is asked: one change of key
    /// a day at most, which covers every member who closed a vault before
    /// it; a member asks again after that long), at most one sender's word
    /// in [`KEY_EXPOSED_EVERY_SECS`] a group
    /// (`group.<gid>.pq.exposed_from`: a member who asked for every new key
    /// would make the managers change it for ever), and not older than
    /// [`KEY_REQUEST_TTL_SECS`]. The key is marked
    /// (`group.<gid>.pq.exposed`) and the group is looked after
    /// (`Outcome::maintain` → `upgrade_due`, with no floor): a new key in
    /// hybrid envelopes when every holder has a post-quantum key.
    pub(crate) async fn on_key_exposed(&self, body: wire::KeyExposed, sender: &PubKey, created_at: i64, ctx: &Context) -> Result<Outcome> {
        let mut out = Outcome::default();
        let me = &ctx.my_pubkey;
        let group_id = body.group_id.as_str();
        let now = self.now();
        if sender == me || !is_key_id(&body.key) || now - created_at > KEY_REQUEST_TTL_SECS {
            return Ok(out);
        }
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(out) };
        if row.membership != MEMBERSHIP_JOINED {
            return Ok(out);
        }
        let Some(log) = self.log(group_id).await? else { return Ok(out) };
        let s = log.state();
        if s.kind != GroupKind::Private || s.disbanded || !s.role_of(me).is_some_and(Role::is_manager) {
            return Ok(out);
        }
        if s.current_key.as_ref().map(|k| k.0.as_str()) != Some(body.key.as_str()) || !s.key_holders().contains(sender) {
            return Ok(out);
        }
        if self.exposed_keys(group_id).await?.contains(&body.key) {
            return Ok(out);
        }
        // Not dated: no floor to read, taken as old.
        let key = KeyId(body.key.clone());
        if log.announced_at(&key).is_some_and(|at| now < at.saturating_add(KEY_EXPOSED_AGAIN_SECS)) {
            return Ok(out);
        }
        let mut from: HashMap<String, i64> =
            settings::get(&self.store, &exposed_from_key(group_id)).await?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        if from.get(sender.as_hex()).is_some_and(|at| now < at.saturating_add(KEY_EXPOSED_EVERY_SECS)) {
            return Ok(out);
        }
        from.retain(|_, at| now < at.saturating_add(KEY_EXPOSED_EVERY_SECS));
        from.insert(sender.as_hex().to_string(), now);
        settings::set(&self.store, &exposed_from_key(group_id), &serde_json::to_string(&from)?).await?;
        self.remember_marked(group_id, &exposed_key(group_id), &[KeyId(body.key)]).await?;
        out.maintain.push(group_id.to_string());
        Ok(out)
    }

    /// A note that carries keys of the group (`group.welcome`,
    /// `group.keys`, `group.key.answer`) came in a gift wrap that was not
    /// the hybrid one (`DmInbound::hybrid`), and was handled: of the keys
    /// it carried, those now kept here that the journal does not call
    /// classical — it calls them hybrid, or does not know them yet (a
    /// welcome without the journal, a key ahead of its operation) — are
    /// remembered as having come classically (`remember_classical`). The
    /// key is taken all the same, as before: what matters is that this
    /// device does not show the mark for it, and that a manager's device
    /// brings a new key then (`upgrade_due`), as for a classical envelope
    /// under the word `hybrid` (`note_classical`). A key the note did not
    /// get kept (not asked for, from somebody not entitled) is passed by:
    /// the caller gives the keys the handler of the note takes from its
    /// sender ([`Self::keys_taken_from`]), never all it carried — a key
    /// held already is «kept» whoever repeats it.
    pub(crate) async fn note_classical_wrap(&self, group_id: &str, carried: &[KeyId]) -> Result<()> {
        if carried.is_empty() {
            return Ok(());
        }
        let announced = match self.log(group_id).await? {
            Some(log) => log.announced_keys(),
            None => HashMap::new(),
        };
        let mut came = Vec::new();
        for id in carried {
            if announced.get(id) == Some(&false) || self.key(group_id, id).await?.is_none() {
                continue;
            }
            came.push(id.clone());
        }
        if came.is_empty() {
            return Ok(());
        }
        self.remember_classical(group_id, &came).await
    }

    /// Of the keys `ids` that a note `t` of `sender` carries for the
    /// group, those its handler takes from that sender — asked before the
    /// handler runs, by its own rules:
    ///
    /// - `group.keys`, and a welcome to a group I am in (which is read as
    ///   one): from another device of mine or a manager (`on_keys`);
    /// - `group.key.answer`: from another device of mine or a member,
    ///   while an asking of mine is open, the keys asked for that the
    ///   journal announces (`on_key_answer`);
    /// - a welcome to a group that is not here yet: all of them — what it
    ///   leaves kept came by it, since nothing of the group was held.
    ///
    /// Without this the way a wrap came would count for a note nobody
    /// listens to: any member who holds the current key could send a
    /// manager a small NIP-44 `group.keys` with it, the mark would go off
    /// and the manager's device would bring a new key, at the cost of a
    /// hybrid envelope for every holder, again and again.
    pub(crate) async fn keys_taken_from(&self, t: &str, group_id: &str, ids: &[KeyId], sender: &PubKey, me: &PubKey) -> Result<Vec<KeyId>> {
        let joined = repo::get(&self.store, group_id).await?.is_some_and(|r| r.membership == MEMBERSHIP_JOINED);
        if !joined {
            return Ok(if t == wire::T_WELCOME { ids.to_vec() } else { Vec::new() });
        }
        let Some(log) = self.log(group_id).await? else { return Ok(Vec::new()) };
        if t == wire::T_KEY_ANSWER {
            if !(sender == me || log.state().is_member(sender)) {
                return Ok(Vec::new());
            }
            let asked: Option<Asked> = settings::get(&self.store, &asked_key(group_id)).await?.and_then(|text| serde_json::from_str(&text).ok());
            let Some(asked) = asked.filter(|a| !a.keys.is_empty()) else { return Ok(Vec::new()) };
            let announced = log.announced_keys();
            return Ok(ids.iter().filter(|id| asked.keys.contains(&id.0) && announced.contains_key(id)).cloned().collect());
        }
        Ok(if sender == me || log.state().role_of(sender).is_some_and(Role::is_manager) { ids.to_vec() } else { Vec::new() })
    }

    // ─── The mark ───────────────────────────────────────────────────────────

    /// What this device knows of the protection of `group_id`
    /// ([`GroupPqView`]). `group_unknown` for a group that is not here.
    pub async fn pq_state(&self, group_id: &str, me: &PubKey) -> Result<GroupPqView> {
        let row = repo::get(&self.store, group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        let mut view = GroupPqView::none(group_id);
        let Some(log) = self.log(group_id).await? else { return Ok(view) };
        let s = log.state();
        if row.membership != MEMBERSHIP_JOINED || s.kind != GroupKind::Private || s.disbanded {
            return Ok(view);
        }
        // A group of one: its key has gone to nobody, so there is nothing
        // the mark could say of it, and no operation of it says `hybrid`
        // (`GroupService::operate`): the mark starts with the second
        // holder.
        let holders = s.key_holders();
        if holders.len() < 2 {
            return Ok(view);
        }
        view.applies = true;
        for holder in holders {
            if self.pq_key_of(&holder, me).await?.is_none() {
                view.missing.push(holder.as_hex().to_string());
            }
        }
        view.missing.sort();
        let classical = self.classical_keys(group_id).await?;
        view.protected = s.key_hybrid
            && s.current_key.as_ref().is_some_and(|k| !classical.contains(&k.0))
            && !self.vault_exposed(group_id, &log, me).await?;
        // An envelope a secret of this device failed to open is no
        // waiting for a secret: its key is asked of the members; one kept
        // because the secret did not read says nothing yet.
        view.waits_for_secret = self
            .kept(group_id)
            .await?
            .iter()
            .any(|k| !k.other && !k.unread);
        Ok(view)
    }

    /// The view of the group looked at again when its journal changed
    /// since the last look (or `force`: a key record or the secret did):
    /// told to the page when it differs from the one before, and a
    /// manager's device is sent to the care of the key when the group
    /// could be protected and is not (`upgrade_due`). Nothing without a
    /// source of keys (`set_pq`).
    pub(crate) async fn pq_follow(&self, group_id: &str, me: &PubKey, force: bool, out: &mut Outcome) -> Result<()> {
        if self.pq().is_none() {
            return Ok(());
        }
        let Some(log) = self.log(group_id).await? else { return Ok(()) };
        let version = log.state().version;
        if !force && self.pq_mem.lock().unwrap().told.get(group_id).is_some_and(|(seen, _)| *seen == version) {
            return Ok(());
        }
        let Ok(view) = self.pq_state(group_id, me).await else { return Ok(()) };
        let before = {
            let mut mem = self.pq_mem.lock().unwrap();
            if view.protected {
                // The count of tries starts over; the time of the last stays.
                if let Some(tried) = mem.upgraded.get_mut(group_id) {
                    tried.1 = 0;
                }
            }
            mem.told.insert(group_id.to_string(), (version, view.clone()))
        };
        if before.is_some_and(|(_, was)| was != view) {
            out.events.push(view.event());
        }
        let manager = log.state().role_of(me).is_some_and(Role::is_manager);
        if manager && view.applies && !view.protected && view.missing.is_empty() && !out.maintain.iter().any(|g| g == group_id) {
            out.maintain.push(group_id.to_string());
        }
        Ok(())
    }

    /// A key record of a member came, the word of the relays about one
    /// did, or the secret of this device changed: the envelopes kept for
    /// the secret are tried again, the view is looked at anew and told
    /// when it changed, a key still missing is noted for the asking, and
    /// the care of the key is called when a key waits here for a word
    /// (`serve_owed`) or the welcome to myself does (`welcome_waits`).
    /// The caller holds the group's lock.
    pub async fn pq_refresh(&self, keys: &Keys, group_id: &str) -> Result<Outcome> {
        let mut out = Outcome::default();
        if self.is_group_banned(group_id).await? || repo::get(&self.store, group_id).await?.is_none() {
            return Ok(out);
        }
        let me = me_of(keys);
        let ctx = Context { my_pubkey: me.clone(), session_started_at: self.clock.now(), clock: self.clock.clone() };
        self.retry_kept(keys, group_id, &ctx, &mut out).await?;
        self.pq_follow(group_id, &me, true, &mut out).await?;
        if let Some(log) = self.log(group_id).await? {
            self.tell_exposed(keys, group_id, &log, &me, &mut out).await?;
        }
        self.note_pages(group_id, &me, &mut out).await?;
        self.note_keys(group_id, &me, &mut out).await?;
        // A key that waited for the word about somebody — owed to them,
        // or theirs by the journal and not handed over (`maintain`,
        // `KeyStatus::Deliver`) — may go now, and so may the welcome to
        // myself that waited for the word about my own account, in a
        // group that owes nothing else (round 9 of row 138): the care of
        // the key looks.
        let waits = !self.owed(group_id).await?.is_empty()
            || self.welcome_waits(group_id).await?
            || self.log(group_id).await?.is_some_and(|l| matches!(l.key_status(), crate::log::KeyStatus::Deliver(_)) && l.state().role_of(&me).is_some_and(Role::is_manager));
        if waits && !out.maintain.iter().any(|g| g == group_id) {
            out.maintain.push(group_id.to_string());
        }
        Ok(out)
    }

    /// The private groups I am in that any of `who` is a member of: those
    /// a key record of theirs changes something for.
    pub async fn groups_with(&self, who: &[PubKey]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for row in repo::list(&self.store).await? {
            if row.membership != MEMBERSHIP_JOINED || row.kind != "private" {
                continue;
            }
            let Some(log) = self.log(&row.id).await? else { continue };
            if who.iter().any(|p| log.state().is_member(p)) {
                out.push(row.id);
            }
        }
        Ok(out)
    }

    /// In a group that is not protected, the members no post-quantum key
    /// of whom this device holds are looked for on the relays of the
    /// group (`GroupPq::ensure`: once in a while for each): a record
    /// published while nobody here followed its author is found by the
    /// care of the key, which the runtime gives each group at the start
    /// of a session.
    pub(crate) async fn look_for_missing(&self, group_id: &str, me: &PubKey) -> Result<()> {
        let Some(pq) = self.pq() else { return Ok(()) };
        let view = self.pq_state(group_id, me).await?;
        if !view.applies || view.protected || view.missing.is_empty() {
            return Ok(());
        }
        let missing: Vec<PubKey> = view.missing.iter().filter_map(|hex| PubKey::parse(hex)).collect();
        let server = self.server_of(group_id).await?;
        self.pq_ensure(&pq, &missing, server.as_deref(), me).await;
        Ok(())
    }

    /// Whether a manager's device brings a new key now for the sake of
    /// the mark alone: the group is private, its current key is here and
    /// is not protected, and this device holds a post-quantum key of
    /// every holder — so the new key goes out in hybrid envelopes alone
    /// and its operation says so. Never in a group of one holder, where
    /// the mark does not apply and no operation says `hybrid`
    /// (`pq_state`). At once when never tried, and when the journal itself
    /// says the current key is not hybrid after a try that ended in a
    /// protected one; after a try that did not end in a protected key no
    /// sooner than [`UPGRADE_EVERY_SECS`] later, twice as rarely after each
    /// more (a day at most); and for a key the journal calls hybrid that
    /// came here under a classical seal no sooner than
    /// [`UPGRADE_FLOOR_SECS`] after any try, one that ended in a protected
    /// key too — so nothing here can loop, and nobody who sends the key
    /// again under a classical seal can make it. Counts as a try when it
    /// says yes.
    pub(crate) async fn upgrade_due(&self, group_id: &str, log: &OpLog, me: &PubKey) -> Result<bool> {
        if self.pq().is_none() {
            return Ok(false);
        }
        let s = log.state();
        if s.kind != GroupKind::Private || s.disbanded {
            return Ok(false);
        }
        let Some(current) = &s.current_key else { return Ok(false) };
        if self.key(group_id, current).await?.is_none() {
            return Ok(false);
        }
        let view = self.pq_state(group_id, me).await?;
        if !view.applies || view.protected || !view.missing.is_empty() {
            return Ok(false);
        }
        let now = self.now();
        // The time of the last try outlives the process: the floor is not
        // forgotten by an app that is started often. A time ahead of the
        // clock (it was set back) counts as now.
        let known = self.pq_mem.lock().unwrap().upgraded.contains_key(group_id);
        let kept_at = if known { None } else { settings::get(&self.store, &upgraded_key(group_id)).await?.and_then(|text| text.parse::<i64>().ok()) };
        // The journal calls the key hybrid and the mark is off: it came
        // here under a classical seal. That costs its sender one small
        // event, so the floor holds whatever the last try came to. A key
        // that sat in a sync vault the nsec alone opens is not held back:
        // only the vault closing puts it on its list (`pq_vault_closed`),
        // once, and the new key is not on it.
        let exposed = self.vault_exposed(group_id, log, me).await?;
        let floor = if s.key_hybrid && !exposed { UPGRADE_FLOOR_SECS } else { 0 };
        {
            let mut mem = self.pq_mem.lock().unwrap();
            let (at, tries) = mem.upgraded.get(group_id).copied().unwrap_or((kept_at.unwrap_or(i64::MIN / 2), 0));
            // The first try ever is made at once: a member who turns the
            // protection on is not to wait for the next thing that stirs
            // the group. The tries that did not end in a protected key are
            // spaced out more and more (`at` stays when the count starts
            // over, `pq_follow`).
            let wait = match tries {
                0 => floor,
                n => (UPGRADE_EVERY_SECS << (n - 1).min(8)).min(24 * 3600).max(floor),
            };
            if now < at.min(now).saturating_add(wait) {
                return Ok(false);
            }
            mem.upgraded.insert(group_id.to_string(), (now, tries + 1));
        }
        if let Err(e) = settings::set(&self.store, &upgraded_key(group_id), &now.to_string()).await {
            eprintln!("messenger groups: the time of the upgrade was not kept: {e}");
        }
        Ok(true)
    }

    // ─── A key that never came ──────────────────────────────────────────────

    /// The keys of the group this device is to hold and has not got, the
    /// current one first, at most [`wire::MAX_REQUESTED_KEYS`], each with
    /// whether the journal calls it hybrid. Read from the journal, kept
    /// nowhere: a key an applied operation announced after which I was a
    /// member (any key the journal names, in a group that shows its
    /// history to newcomers), that is needed — the current one, or one
    /// events of the group wait for. Only of a private group I am in.
    pub(crate) async fn key_wants(&self, group_id: &str, me: &PubKey) -> Result<Vec<(KeyId, bool)>> {
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(Vec::new()) };
        if row.membership != MEMBERSHIP_JOINED || row.kind != "private" {
            return Ok(Vec::new());
        }
        let held: HashSet<String> = repo::key_ids(&self.store, group_id).await?.into_iter().collect();
        let mut needed: Vec<String> = Vec::new();
        let Some(log) = self.log(group_id).await? else { return Ok(Vec::new()) };
        let s = log.state();
        if s.kind != GroupKind::Private || !s.is_member(me) || s.disbanded {
            return Ok(Vec::new());
        }
        if let Some(current) = &s.current_key {
            needed.push(current.0.clone());
        }
        for bucket in repo::pending_buckets(&self.store, group_id).await? {
            if is_key_id(&bucket) && !needed.contains(&bucket) {
                needed.push(bucket);
            }
        }
        needed.retain(|k| !held.contains(k));
        if needed.is_empty() {
            return Ok(Vec::new());
        }
        // The journal is replayed only for a group that lacks something.
        let announced = log.announced_keys();
        let mine: Option<HashSet<KeyId>> =
            (!s.history_for_new).then(|| log.keyed_for(me).into_iter().filter_map(|op| op.key.clone()).collect());
        let mut out = Vec::new();
        for id in needed {
            let id = KeyId(id);
            let Some(hybrid) = announced.get(&id) else { continue };
            if mine.as_ref().is_some_and(|m| !m.contains(&id)) || self.key(group_id, &id).await?.is_some() {
                continue;
            }
            out.push((id, *hybrid));
            if out.len() >= wire::MAX_REQUESTED_KEYS {
                break;
            }
        }
        Ok(out)
    }

    /// The group is told to the runtime when a key of it is missing here:
    /// the runtime comes back with `request_keys` once the pages have had
    /// their time.
    pub(crate) async fn note_keys(&self, group_id: &str, me: &PubKey, out: &mut Outcome) -> Result<()> {
        if !out.keys.iter().any(|g| g == group_id) && !self.key_wants(group_id, me).await?.is_empty() {
            out.keys.push(group_id.to_string());
        }
        Ok(())
    }

    /// Whether a key of the group is missing on this device
    /// (`key_wants`). Nothing without a session.
    pub async fn keys_wanted(&self, group_id: &str) -> Result<bool> {
        let Some(keys) = self.signer() else { return Ok(false) };
        Ok(!self.key_wants(group_id, &me_of(&keys)).await?.is_empty())
    }

    /// Ask the members who hold them for the keys this device lacks
    /// (`key_wants`): `group.key.request`, a gift wrap to each manager of
    /// the group (at most [`KEY_ASK_PEERS`]) with a copy to myself for my
    /// other devices, and from the third asking to as many other members
    /// too. The runtime calls it a while after `Outcome::keys` said a key
    /// is missing — when the pages of envelopes have been asked for their
    /// last time — and whenever the group stirs after that; how often
    /// anything goes out is decided here and kept with the group: at
    /// once, then after an hour, six hours, and once a day, and never
    /// within [`KEY_ASK_FLOOR_SECS`] of the asking before.
    ///
    /// Not asked for: a key whose envelope lies here waiting for the
    /// secret, and a key the journal calls hybrid, while the secret of
    /// this device is not the account's current one (`GroupPq::ready`:
    /// none here, an older generation, another key under the same one) —
    /// the answer would come sealed to the account's post-quantum key,
    /// which this device cannot open, and the asking would go on by its
    /// schedule for nothing. The keys the journal calls classical are
    /// asked for as ever. The asking that is left empty so is closed
    /// (below), so that the device that becomes ready starts it anew:
    /// the secret changing (`pq_refresh`) or the account's record coming
    /// back (`Signal::PqKey`) tells the runtime a key is missing. The
    /// caller holds the group's lock.
    pub async fn request_keys(&self, keys: &Keys, group_id: &str) -> Result<Outcome> {
        let mut out = Outcome::default();
        if self.is_group_banned(group_id).await? {
            return Ok(out);
        }
        let me = me_of(keys);
        let mut wants = self.key_wants(group_id, &me).await?;
        if !wants.is_empty() && !self.pq_ready(&me).await {
            let kept: HashSet<String> = self
                .kept(group_id)
                .await?
                .into_iter()
                .map(|k| k.key)
                .collect();
            wants.retain(|(id, hybrid)| !hybrid && !kept.contains(&id.0));
        }
        let asked: Option<Asked> = settings::get(&self.store, &asked_key(group_id)).await?.and_then(|t| serde_json::from_str(&t).ok());
        if wants.is_empty() {
            // Nothing is missing that can be asked for: a later want
            // starts its askings anew, the floor aside.
            if let Some(a) = asked.filter(|a| a.times > 0 || !a.keys.is_empty()) {
                let closed = Asked { keys: Vec::new(), times: 0, at: a.at };
                settings::set(&self.store, &asked_key(group_id), &serde_json::to_string(&closed)?).await?;
            }
            return Ok(out);
        }
        let ids: Vec<String> = wants.iter().map(|(id, _)| id.0.clone()).collect();
        let now = self.now();
        let (times, last) = match &asked {
            Some(a) if ids.iter().all(|id| a.keys.contains(id)) => (a.times, Some(a.at)),
            Some(a) => (0, Some(a.at)),
            None => (0, None),
        };
        let wait = match times {
            0 => KEY_ASK_FLOOR_SECS,
            n => KEY_ASK_GAPS_SECS[(n as usize - 1).min(KEY_ASK_GAPS_SECS.len() - 1)],
        };
        if last.is_some_and(|at| now < at.saturating_add(wait)) {
            return Ok(out);
        }
        let Some(log) = self.log(group_id).await? else { return Ok(out) };
        let s = log.state();
        let mut to: Vec<PubKey> = vec![s.owner.clone()];
        to.extend(s.managers().into_iter().filter(|p| p != &s.owner));
        to.retain(|p| p != &me);
        to.truncate(KEY_ASK_PEERS);
        if times >= 2 {
            let others: Vec<PubKey> = s.key_holders().into_iter().filter(|p| p != &me && !to.contains(p)).collect();
            let start = if others.is_empty() { 0 } else { (times as usize * KEY_ASK_PEERS) % others.len() };
            to.extend(others.iter().cycle().skip(start).take(KEY_ASK_PEERS.min(others.len())).cloned());
        }
        let content = wire::dm_envelope(wire::T_KEY_REQUEST, &wire::KeyRequest { group_id: group_id.to_string(), keys: ids.clone() })?;
        match to.split_first() {
            // Nobody but me manages the group: my other devices alone.
            None => out.publish.extend(self.dm(keys, group_id, &me, content, false, Wake::Nobody).await?),
            Some((first, rest)) => {
                out.publish.extend(self.dm(keys, group_id, first, content.clone(), true, Wake::Nobody).await?);
                for peer in rest {
                    out.publish.extend(self.dm(keys, group_id, peer, content.clone(), false, Wake::Nobody).await?);
                }
            }
        }
        let open = Asked { keys: ids, times: times + 1, at: now };
        settings::set(&self.store, &asked_key(group_id), &serde_json::to_string(&open)?).await?;
        Ok(out)
    }

    /// `group.key.request` came: a member's device lacks keys of the
    /// group. Any member that holds them answers; the checks are all
    /// against the journal here:
    ///
    /// - the asker is a member of the group now (or it is another device
    ///   of mine); anybody else is passed by without a trace;
    /// - the request is not older than [`KEY_REQUEST_TTL_SECS`], names at
    ///   most [`wire::MAX_REQUESTED_KEYS`] keys, and one asker is
    ///   answered once in [`KEY_ANSWER_EVERY_SECS`] a group, whatever
    ///   they ask;
    /// - each key is one the journal announces, that the asker was to
    ///   hold (they were a member right after its operation, or the group
    ///   shows its history to newcomers), and that is here;
    /// - a key the journal calls hybrid goes only to an asker whose
    ///   post-quantum key this device holds (looked for once): a member
    ///   who was among its holders has one, so nobody is refused who
    ///   could not be answered under a hybrid seal, and the mark of the
    ///   group stays true. Refused otherwise, without a word;
    /// - any key goes under a classical seal only on the word of the
    ///   relays that the asker has no key record ([`Self::pq_word`]).
    ///   While nothing is known of them — a relay that says nothing, a
    ///   look that went behind under the gate of the ingress — nothing
    ///   is answered: the keys are owed to them ([`Self::owe_keys`]) and
    ///   handed over when the word came ([`Self::serve_owed`]).
    ///
    /// The answer is `group.key.answer`, a gift wrap to the asker alone:
    /// the hybrid one when this device holds their key (`dm_keys`).
    pub(crate) async fn on_key_request(&self, keys: &Keys, body: wire::KeyRequest, sender: &PubKey, created_at: i64, ctx: &Context) -> Result<Outcome> {
        let out = Outcome::default();
        let me = &ctx.my_pubkey;
        let group_id = body.group_id.as_str();
        if body.keys.len() > wire::MAX_REQUESTED_KEYS || !body.keys.iter().all(|k| is_key_id(k)) {
            return Ok(out);
        }
        let now = self.now();
        if now - created_at > KEY_REQUEST_TTL_SECS {
            return Ok(out);
        }
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(out) };
        if row.membership != MEMBERSHIP_JOINED {
            return Ok(out);
        }
        let Some(log) = self.log(group_id).await? else { return Ok(out) };
        let s = log.state();
        if s.kind != GroupKind::Private || s.disbanded || !s.is_member(me) || !s.is_member(sender) {
            return Ok(out);
        }
        {
            let mut mem = self.pq_mem.lock().unwrap();
            let slot = (group_id.to_string(), sender.as_hex().to_string());
            if mem.answered.get(&slot).is_some_and(|at| now < at.saturating_add(KEY_ANSWER_EVERY_SECS)) {
                return Ok(out);
            }
            if mem.answered.len() >= 4096 {
                mem.answered.retain(|_, at| now < at.saturating_add(KEY_ANSWER_EVERY_SECS));
            }
            mem.answered.insert(slot, now);
        }
        let ids: Vec<KeyId> = match body.keys.is_empty() {
            true => s.current_key.clone().into_iter().collect(),
            false => body.keys.iter().cloned().map(KeyId).collect(),
        };
        let announced = log.announced_keys();
        let theirs: Option<HashSet<KeyId>> =
            (!s.history_for_new).then(|| log.keyed_for(sender).into_iter().filter_map(|op| op.key.clone()).collect());
        let mut theirs_here: Vec<(GroupKey, bool)> = Vec::new();
        for id in ids {
            let Some(hybrid) = announced.get(&id) else { continue };
            if theirs.as_ref().is_some_and(|t| !t.contains(&id)) {
                continue;
            }
            let Some(key) = self.key(group_id, &id).await? else { continue };
            theirs_here.push((key, *hybrid));
        }
        if theirs_here.is_empty() {
            return Ok(out);
        }
        // The answer is a gift wrap with keys of the group: the hybrid
        // one to a key held, a classical one only on the word of the
        // relays that the asker has no record, and then without the keys
        // the journal calls hybrid.
        let found: Vec<GroupKey> = match self.pq_word(group_id, sender, me).await? {
            Word::Key => theirs_here.into_iter().map(|(key, _)| key).collect(),
            Word::NoRecord => {
                // Under the gate the look for the asker's key went
                // behind: when a key the journal calls hybrid is kept
                // back, the turn is given back, and a request after it is
                // answered by what the look found.
                if messenger_core::inbound::gated() && theirs_here.iter().any(|(_, hybrid)| *hybrid) {
                    let slot = (group_id.to_string(), sender.as_hex().to_string());
                    self.pq_mem.lock().unwrap().answered.remove(&slot);
                }
                theirs_here.into_iter().filter(|(_, hybrid)| !hybrid).map(|(key, _)| key).collect()
            }
            Word::Unknown => {
                // Silence is not «no record»: the keys are owed until
                // the word came (`serve_owed`), the turn is given back,
                // and the host comes back to the group.
                let ids: Vec<KeyId> = theirs_here.iter().map(|(key, _)| key.id()).collect();
                self.owe_keys(group_id, &ids, std::slice::from_ref(sender)).await?;
                let slot = (group_id.to_string(), sender.as_hex().to_string());
                self.pq_mem.lock().unwrap().answered.remove(&slot);
                return Ok(Outcome { waits: vec![group_id.to_string()], ..out });
            }
        };
        if found.is_empty() {
            return Ok(out);
        }
        // What is answered now is owed no more. (An answer the process
        // lost before it was queued is asked for again by its asker, on
        // the schedule of the request.)
        self.change_owed(group_id, |owed| owed.retain(|o| !(o.who == sender.as_hex() && found.iter().any(|k| k.id().0 == o.key)))).await?;
        let content = wire::dm_envelope(wire::T_KEY_ANSWER, &wire::KeyAnswer { group_id: group_id.to_string(), keys: wire::encode_keys(&found) })?;
        Ok(Outcome { publish: self.dm_keys(keys, group_id, &log, sender, &found, content, Wake::Nobody).await?, ..out })
    }

    /// `group.key.answer` came. Taken only while an asking of mine is
    /// open for the group (an answer nobody asked for is passed by), from
    /// a member of the group by the journal here or another device of
    /// mine, and of what it brings only the keys this device asked for
    /// that the journal announces: a key is told by its id, which is
    /// computed from the key itself, so another key under the name of
    /// the one asked for cannot be slipped in. What waited for a key that
    /// came is opened.
    pub(crate) async fn on_key_answer(&self, keys: &Keys, body: wire::KeyAnswer, sender: &PubKey, ctx: &Context) -> Result<Outcome> {
        let mut out = Outcome::default();
        let me = &ctx.my_pubkey;
        let group_id = body.group_id.as_str();
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(out) };
        if row.membership != MEMBERSHIP_JOINED {
            return Ok(out);
        }
        let Some(log) = self.log(group_id).await? else { return Ok(out) };
        if !(sender == me || log.state().is_member(sender)) {
            return Ok(out);
        }
        let asked: Option<Asked> = settings::get(&self.store, &asked_key(group_id)).await?.and_then(|t| serde_json::from_str(&t).ok());
        let Some(asked) = asked.filter(|a| !a.keys.is_empty()) else { return Ok(out) };
        let announced = log.announced_keys();
        let mut new = false;
        for key in wire::decode_keys(&body.keys).into_iter().take(wire::MAX_REQUESTED_KEYS) {
            let id = key.id();
            if !asked.keys.contains(&id.0) || !announced.contains_key(&id) {
                continue;
            }
            new |= self.keep_key(group_id, &key).await?;
        }
        if new {
            self.drain(keys, group_id, ctx, &mut out).await?;
            self.settle(keys, group_id, true, ctx, &mut out).await?;
        }
        Ok(out)
    }

    /// What a restart of the process does to the care: its memory is gone.
    #[cfg(test)]
    pub(crate) fn pq_restart(&self) {
        *self.pq_mem.lock().unwrap() = PqMem::default();
    }

    /// What the care kept of a group that is gone from this device.
    pub(crate) async fn forget_pq(&self, group_id: &str) {
        for key in [
            kept_key(group_id),
            asked_key(group_id),
            classical_key(group_id),
            exposed_key(group_id),
            vault_pass_key(group_id),
            exposed_told_key(group_id),
            exposed_from_key(group_id),
            upgraded_key(group_id),
            owed_key(group_id),
            welcome_waits_key(group_id),
        ] {
            let _ = settings::delete(&self.store, &key).await;
        }
        let mut mem = self.pq_mem.lock().unwrap();
        mem.told.remove(group_id);
        mem.upgraded.remove(group_id);
        mem.answered.retain(|(g, _), _| g != group_id);
    }
}
