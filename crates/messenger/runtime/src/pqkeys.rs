// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The key record of an account (kind 10390, internal/messenger-wire.md §3,
//! «Запись ключа (kind 10390)»; task 2б of internal/pq-plan.md): mine
//! published, everybody's taken into `msg_pq_keys`, and the state of this
//! device that the screen and the seal (task 2г) read.
//!
//! - **Taken**: the records of whom the profiles are followed for come with
//!   them (`crate::meta`, `SUB_PQ_KEYS`), and one key is asked on demand
//!   ([`PqKeys::ensure`]). Each goes through [`PqKeys::apply_record`]: a
//!   content that is no key record (`veydan_pq::KeyRecord::parse`) is
//!   dropped without a word, the rest goes through the ratchet of the store
//!   (`messenger_store::pq_keys`, decision D4): a key once seen is never
//!   forgotten, and a greater generation replaces it — or, under the same
//!   generation, the one key of two that everybody agrees on
//!   (`pq_keys::outranks`: two devices that made a secret at the same
//!   moment), without a word while the generation is new to this device
//!   and as a change of the key after.
//! - **Mine**: published when this device holds the secret of the account
//!   (`IdentityService::pq`; there is no other switch) and the relays of
//!   the home set do not hold its record, to them and to every private
//!   server, as the inbox relay list is; again after a change of the secret
//!   (`pq_create`, `pq_install`, `pq_reset`), which the loop of the session
//!   notices by `IdentityService::pq_changes` at each tick. A device whose
//!   account has a newer record than its secret, or a record of its
//!   generation with a key that outranks its own (`PqState::NeedsConfirm`),
//!   publishes nothing; one whose key outranks the record's writes its own
//!   over it ([`against`]). Where the host said so the secret is made by
//!   the loop itself ([`enable`], decision D27).
//! - **State** ([`PqState`]): what this device holds against the record of
//!   its account as a relay last brought it (kept in `msg_pq_keys` under my
//!   key, so it outlives a restart without the relays), told to the page as
//!   `pq.state` when it changes.
//! - **The seal** (task 2г; internal/messenger-wire.md §0, «Внешний слой
//!   обёртки»): [`Directory`] is what the builders of wraps ask
//!   (`messenger_dm::PqDirectory`). A key held is the answer at once and
//!   for good; for a key not held a message a person sends waits for one
//!   question to the relays ([`PqKeys::ensure`], [`FETCH_PATIENCE`] at
//!   most, once in [`ASK_GAP_SECS`] for a key), and everything the app
//!   sends by itself goes on with what is held while the question runs
//!   behind it. My own copies are sealed to the key of my account: the
//!   greater generation of my secret's and of the record kept.
//! - **Opening**: the key this device opens hybrid wraps with lives in a
//!   [`PqSlot`] the ingress of the session reads, set here whenever the
//!   secret is read again. The loop sends the wraps that wait
//!   (`msg_pq_pending`) through the ingress again at the start of a
//!   session and when that key changes, and tells the page how many wait
//!   (`pq.pending`).

use crate::relays::RelayService;
use async_trait::async_trait;
use messenger_core::outbound::WireEvent;
use messenger_core::pqkey::KIND_PQ_KEY;
use messenger_core::traits::{SystemClock, UiEvent};
use messenger_core::{Clock, Context, Effect, EventId, Handler, MessengerError, MetaInbound, Outbound, PubKey, Result};
use messenger_dm::Ask;
use messenger_giftwrap::{Held, PqSlot};
use messenger_identity::IdentityService;
use messenger_ingress::{filters, Ingress, Outbox};
use messenger_store::pq_keys::{self, PqKeyRow, Ratchet};
use messenger_store::{outbox as outbox_repo, pq_pending, settings, Store};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent as _, Keys, Kind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, Notify};
use veydan_pq::{KemPublicKey, KeyRecord};

pub use messenger_store::pq_keys::PqKeyChange;

/// The state of this device changed: `{"state": "off" | "ready" |
/// "unpublished" | "needs_confirm", "record_gen"?}`, as [`PqState`]
/// serializes. Only a change is told: the page reads
/// [`crate::MessengerRuntime::pq_state`] when it opens. While the device is
/// `off` and the protection turns on by itself, also what that waits for
/// when it changes: `{"state": "off", "enabling": "waiting" |
/// "relays_unreachable" | "relay_silent" | null, "enabling_relays"?}`
/// ([`enable::Enabling`], `PqStatus::enabling`; `null`: it waited and
/// waits no more, the device still `off`). The same while the device is
/// `unpublished` — the secret is made, and the publication of its record
/// waits for the home relays: `{"state": "unpublished", "enabling": …,
/// "enabling_relays"?}` in the same words (`PqKeys::record_waits`; round
/// 6 of pq/enable, R6-4). And the state as it is, told
/// again unchanged, after this device wrote its record over another one
/// of its generation (two devices made a secret each): the host looks at
/// the copies of the secret then.
pub const UI_EVENT_PQ_STATE: &str = "pq.state";
/// The key of another account was replaced: by a greater generation, or
/// by the key that stands under the same one when that was not quiet
/// (`from_gen == to_gen`; `messenger_store::pq_keys::Ratchet::Outranked`):
/// `{"pubkey", "from_gen", "to_gen", "at"}`. For the line «ключ защиты
/// сменился» of its chats; the changes are kept
/// ([`crate::MessengerRuntime::pq_key_changes`]).
pub const UI_EVENT_PQ_KEY_CHANGED: &str = "pq.key_changed";
/// What this device knows of the key of another account moved from
/// nothing: `{"peer", "key": true}` — the first key of the account came
/// (`Ratchet::Stored`: a person updated and turned the protection on);
/// `{"peer", "key": false}` — the relays said for the first time that it
/// has none (a whole answer, [`KEY_NONE`] written where none was). The
/// page reads the mark of the chat and the block «Шифрование» again (№5
/// of the review of 2026-12-12: the card said «Обычное шифрование» until
/// a restart). Never a change of the key: the chat gets no line, that is
/// [`UI_EVENT_PQ_KEY_CHANGED`].
pub const UI_EVENT_PQ_PEER_KEY: &str = "pq.peer_key";

/// The number of gift wraps that wait for the post-quantum secret of the
/// account changed: `{"count"}`, as [`crate::MessengerRuntime::pq_pending`]
/// tells it. Only a change is told, looked for at each tick of the loop;
/// the page reads `pq_pending` when it opens.
pub const UI_EVENT_PQ_PENDING: &str = "pq.pending";

/// Messages whose wraps waited for the post-quantum secret of the account
/// opened and landed in their chats as not read: `{"count"}`, once after
/// a try of the waiting wraps, when there were any. None of them rang:
/// they are history to the notifications, and this is the one word of
/// them.
pub const UI_EVENT_PQ_OPENED: &str = "pq.opened";

/// How long after a try of the waiting wraps that left some unhandled (a
/// store that could not run, a handler that failed) the next one comes:
/// each failure in a row waits for the next step, the last one from then
/// on. The wraps stay untried meanwhile, so nothing is lost by the wait.
const RETRY_BACKOFF: [Duration; 5] = if cfg!(test) {
    [Duration::from_millis(50), Duration::from_millis(100), Duration::from_millis(200), Duration::from_millis(400), Duration::from_millis(800)]
} else {
    [Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(900)]
};

/// A key confirmed by a relay within this long is not asked again on
/// demand.
pub const FRESH_SECS: i64 = 24 * 3600;
/// A key asked on demand is not asked again within this long, whatever
/// the answer (none among them).
pub const ASK_GAP_SECS: i64 = 3600;
/// How long the relays are given to answer a lookup.
pub(crate) const FETCH_PATIENCE: Duration = if cfg!(test) { Duration::from_secs(2) } else { Duration::from_secs(5) };
/// How often the loop of the session looks at the secret and the record.
const TICK: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(5) };
/// How often the wraps that waited past their term are dropped
/// (`pq_pending::prune`).
const PRUNE_GAP_SECS: i64 = 3600;
/// How long a publication of my record is tried: a relay that refuses it
/// three times gives it up sooner (`Outbox::enqueue_for`).
const PUBLISH_TTL_SECS: i64 = 24 * 3600;
/// The record this device last signed: `{"fp", "event"}`.
/// «The relays said that this account has no key record», kept across
/// sessions for each account asked about: `pq.none.<hex>` (or
/// `pq.none.<hex>@<server>`) = when, unix seconds ([`PqKeys::meet`]).
/// A word for an hour from then ([`ASK_GAP_SECS`],
/// [`PqKeys::none_known`]) and nothing after it; a key that comes later
/// is held and read before it. Kept across sessions for that hour alone:
/// a device started again within it, whose relays cannot be asked now,
/// still writes to an account they said has no record.
pub(crate) const KEY_NONE: &str = "pq.none.";

/// `{peer, key}` (`server` beside them in a chat of a private server):
/// the word of the relays about a wrap that was refused for want of it
/// (`pq_peer_key_unknown`, `pq_own_key_unknown`) came — `key: true`, a key
/// of the peer is held now and the message goes under both seals; `false`,
/// the relays said there is none (or my account has none) and it goes as
/// a client without the layer writes. The page tells the person that the
/// message can go now; nothing is sent by itself.
pub const UI_EVENT_PQ_PEER_WORD: &str = "pq.peer_word";

/// The loop asks again for the word about a peer a wrap was refused for
/// ([`PqKeys::want_word`]): first after this long, then twice as rarely,
/// up to [`WORD_GAP_SOON`] while a silent relay may still be counted out
/// ([`OUT_AFTER`]), up to [`WORD_GAP_MAX`] after that, for as long as the
/// session lasts.
const WORD_GAP: Duration = Duration::from_secs(5);
/// See [`WORD_GAP`].
const WORD_GAP_SOON: Duration = Duration::from_secs(30);
/// See [`WORD_GAP`].
const WORD_GAP_MAX: Duration = Duration::from_secs(5 * 60);
/// At most this many peers are asked about behind at once; a refusal
/// past it stands all the same, and the next try of the person asks.
const WORDS_WANTED_MAX: usize = 64;
/// A note ([`Ask::Note`]) does not put a question to relays that left
/// one without a whole answer within this long: a row of notes waits for
/// a silent relay once.
const NOTE_GAP: Duration = Duration::from_secs(60);
const KEY_RECORD: &str = "pq.record";
/// What was queued for a scope: `<fp>|<local id of the outbox>`; a
/// private server's under `pq.published@<id>`. The home set's under this
/// key was written by builds before the record went to the home relays
/// relay by relay (the seventh re-review of the branch, 4.2): what such a
/// build left queued is given up once the record is written here.
const KEY_PUBLISHED: &str = "pq.published";
/// When the home relays were last asked whether they hold my record (the
/// check of the day): `{"fp", "at"}`. Its own mark, not the date the
/// record was last confirmed: the live subscription to my record keeps
/// that one fresh, and the check would never come (the seventh re-review
/// of the branch, 4.1).
const KEY_CHECKED: &str = "pq.home_checked";
/// A record of mine signed this long ago or earlier is signed again, with
/// today's date, before it goes to a relay: a relay refuses an event too
/// old (vrelay: three years by default), and one new to the home set must
/// take it (the seventh re-review of the branch, 3.6).
const RESIGN_AFTER_SECS: i64 = 365 * 24 * 3600;
/// The home relays my record went past because they were counted out
/// when it was published ([`Standing`]): `{"fp", "relays"}`. Each is asked
/// on its own until it answers, in this session or a later one, and
/// written to when it lacks the record (the third re-review of the
/// branch, 4).
const KEY_OWED: &str = "pq.record_owed";
/// Refusals of a partial publication of one record after which it is not
/// tried again in the session (as the outbox gives up a refused event).
const PARTIAL_REFUSALS: u32 = 3;
/// How many times in a session my record is written over a record of
/// another key under my generation that mine outranks, outside the check
/// of the day ([`PqKeys::step`]).
const CONTEST_PASSES: u32 = 3;

/// This device against the key record of its account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PqState {
    /// No secret here, and no record of the account seen.
    Off,
    /// The secret is here and the record the relays brought is its key.
    Ready,
    /// The secret is here; no record of its key (or of its generation)
    /// came back yet — or the record kept is of another key under the same
    /// generation that the key of this device outranks
    /// (`pq_keys::outranks`: another device made a secret at the same
    /// moment, and this one's stands). The device publishes its record.
    Unpublished,
    /// The account has a record this device's secret does not match: no
    /// secret here, or the record's generation is greater, or a key that
    /// outranks the one of this device stands under the same generation
    /// (another device turned the protection on or made the secret anew).
    /// The device is to be confirmed, and publishes nothing over that
    /// record.
    NeedsConfirm { record_gen: u32 },
}

/// My key, as the secret gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mine {
    pub generation: u32,
    pub key: KemPublicKey,
}

impl Mine {
    /// What names the record of this key: the generation and the hash of
    /// the key.
    pub(crate) fn fingerprint(&self) -> String {
        // Here alone: `Digest::finalize` would hide `EventBuilder::finalize`.
        use sha2::{Digest, Sha256};
        format!("{}|{}", self.generation, hex::encode(Sha256::digest(self.key.as_bytes())))
    }
}

/// How the secret of this device stands against the record of its account
/// it last took ([`against`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Against {
    /// The record is of my key.
    Same,
    /// Mine stands and is to be published: the record is of an older
    /// generation, or of another key under my generation that mine
    /// outranks (`pq_keys::outranks`).
    Stands,
    /// The record stands and this device is to be confirmed: a greater
    /// generation, or another key under mine that outranks my key.
    Yields,
}

/// Two devices of one account that made a secret each under one generation
/// agree on which stands by the rule of the ratchet (`pq_keys::outranks`),
/// each from its own key and the other's alone: the order the records
/// came in, and whether its own ever came back, change nothing.
pub(crate) fn against(mine: &Mine, row: &PqKeyRow) -> Against {
    if row.generation > mine.generation {
        Against::Yields
    } else if row.generation < mine.generation {
        Against::Stands
    } else if row.kem_key == mine.key.as_bytes() {
        Against::Same
    } else if pq_keys::outranks(mine.key.as_bytes(), &row.kem_key) {
        Against::Stands
    } else {
        Against::Yields
    }
}

/// The state of a device holding `mine` (`None`: no secret) when the record
/// of its account it last took is `row`.
pub(crate) fn state_of(mine: Option<&Mine>, row: Option<&PqKeyRow>) -> PqState {
    match (mine, row) {
        (None, None) => PqState::Off,
        (None, Some(r)) => PqState::NeedsConfirm { record_gen: r.generation },
        (Some(_), None) => PqState::Unpublished,
        (Some(m), Some(r)) => match against(m, r) {
            Against::Same => PqState::Ready,
            Against::Stands => PqState::Unpublished,
            Against::Yields => PqState::NeedsConfirm { record_gen: r.generation },
        },
    }
}

/// [`UI_EVENT_PQ_PEER_KEY`] of `peer`: its first key came (`key`), or the
/// first word that it has none.
fn peer_key_told(peer: &PubKey, key: bool) -> UiEvent {
    UiEvent { name: UI_EVENT_PQ_PEER_KEY.into(), payload: serde_json::json!({ "peer": peer.as_hex(), "key": key }) }
}

/// The key a row keeps, when its bytes still read as a key.
fn key_of_row(row: &PqKeyRow) -> Option<(KemPublicKey, u32)> {
    KemPublicKey::from_bytes(&row.kem_key).ok().map(|k| (k, row.generation))
}

fn now() -> i64 {
    SystemClock.now().secs()
}

/// Whether `t`, a time this device noted by its clock, lies within `gap`
/// before `at`, the clock of now. A time ahead of the clock is no answer
/// at all (row 24 of the review of 2026-12-12): it was noted by a clock
/// that ran ahead and was set back since, and an answer «no record»
/// noted so would stand past its hour — a message would go under NIP-44
/// to a peer who got a key meanwhile. The same for when a question was
/// put and when a record was last confirmed: ahead of the clock, the
/// relays are asked again.
fn lately(t: i64, at: i64, gap: i64) -> bool {
    t <= at && t >= at - gap
}

/// What the loop of a session remembers between its ticks.
#[derive(Default)]
pub(crate) struct Round {
    /// The fingerprint whose record was published to the home set (or
    /// found there) in this session.
    home_done: Option<String>,
    /// Of the records of another key under my generation that mine
    /// outranks (`PqKeys::contested`): the count looked after, how many
    /// passes this session made for them, and for which record of mine.
    contest_seen: u64,
    contest_passes: u32,
    contest_fp: Option<String>,
    /// The wait of a publication the relays refused was let go for them
    /// once ([`PqKeys::step`]).
    contest_unheld: bool,
    /// The fingerprint the private servers below were looked at for.
    servers_fp: Option<String>,
    /// The private servers looked at in this session.
    servers: HashSet<String>,
    /// The publications whose refusal was told in the log.
    logged: HashSet<String>,
    /// The last error of a tick, told once.
    last_error: Option<String>,
    /// What names the key the waiting wraps were last tried with in this
    /// session (`None`: not yet, or with no key).
    retried: Option<String>,
    /// When the wraps kept too long were last dropped (unix seconds).
    pruned_at: i64,
    /// The tries of the waiting wraps in a row that left some unhandled.
    retry_failures: usize,
    /// When they are tried again for that, whatever the keys.
    retry_at: Option<std::time::Instant>,
    /// The pass over what earlier builds marked as seen was made, or
    /// found made (`Ingress::reclaim_seen`).
    seen_pass: bool,
    /// The tries of that pass in a row that failed.
    seen_pass_failures: usize,
    /// When it is made again for that.
    seen_pass_at: Option<std::time::Instant>,
}

impl Round {
    /// Whether the waiting wraps go through the ingress now: the keys
    /// `tag` names are not the ones they were last tried with in this
    /// session, or the last try left some unhandled and its wait is over.
    /// Never without a key.
    fn tries(&self, tag: &Option<String>, at: std::time::Instant) -> bool {
        tag.is_some() && (*tag != self.retried || self.retry_at.is_some_and(|due| at >= due))
    }

    /// A try with the keys `tag` names ended, `failed` wraps unhandled.
    fn tried(&mut self, tag: Option<String>, failed: u64, at: std::time::Instant) {
        if tag != self.retried {
            self.retry_failures = 0;
        }
        self.retried = tag;
        if failed == 0 {
            self.retry_failures = 0;
            self.retry_at = None;
        } else {
            self.retry_at = Some(at + RETRY_BACKOFF[self.retry_failures.min(RETRY_BACKOFF.len() - 1)]);
            self.retry_failures += 1;
        }
    }

    /// Whether the pass over what earlier builds marked as seen is made
    /// now: it was not made in this session, and a try of it that failed
    /// has waited its time.
    fn passes(&self, at: std::time::Instant) -> bool {
        !self.seen_pass && self.seen_pass_at.is_none_or(|due| at >= due)
    }

    /// That pass ended: made, or failed and made again after a wait that
    /// grows to the bound of [`RETRY_BACKOFF`].
    fn passed(&mut self, made: bool, at: std::time::Instant) {
        if made {
            self.seen_pass = true;
            self.seen_pass_failures = 0;
            self.seen_pass_at = None;
        } else {
            self.seen_pass_at = Some(at + RETRY_BACKOFF[self.seen_pass_failures.min(RETRY_BACKOFF.len() - 1)]);
            self.seen_pass_failures += 1;
        }
    }
}

/// How the refusal starts when a wrap to my own account is asked for under
/// the gate of the ingress before a relay told this device of the record
/// of its account (`Directory::key_of`).
pub const OWN_UNKNOWN: &str = "pq_own_unknown";

/// After a question for the record of my own account that no relay
/// answered within its patience, the next one is not made before this
/// long: a send does not wait for dead relays more than once in it.
const OWN_ASK_GAP: Duration = Duration::from_secs(60);
/// The gap after questions that went unanswered one after another grows
/// twofold each time from [`OWN_ASK_GAP`] to this (the second re-review of
/// the branch, 3).
const OWN_ASK_GAP_MAX: Duration = Duration::from_secs(15 * 60);
/// After a question whose answer was not whole only because home relays
/// were still at their first try to connect, the next one is put this
/// long after: once that try has ended (the transport gives a connection
/// `CONNECT_PATIENCE`), with a little to spare — and no longer than the
/// gap of a question without an answer. Such a question says nothing of
/// those relays, so it neither counts nor makes the gap grow (round 6 of
/// pq/enable, R6-1): put off for [`OWN_ASK_GAP`] as any other, the next
/// came after a session of a phone had ended, the relay was at its first
/// try again in the next session, and one that drops what it is sent
/// was never counted — the device never turned the protection on, or
/// never published its record.
const TRY_GAP: Duration =
    Duration::from_secs(messenger_transport::ws::CONNECT_PATIENCE.as_secs() + 5);
/// How many questions of one session are put [`TRY_GAP`] after the one
/// before: a first try ends within `CONNECT_PATIENCE`, so one is enough
/// for the relays of the session's start and the rest are for a relay
/// the person adds; past them the gap grows as after any question
/// without an answer.
const TRY_WAITS: u32 = 3;
/// A home relay that left this many questions about my record running
/// without an answer, over at least [`OUT_AFTER`], while another answered,
/// is counted out of the answer for the session.
const OUT_MISSES: u32 = 3;
/// See [`OUT_MISSES`].
const OUT_AFTER: Duration = Duration::from_secs(2 * 60);

/// How long an `Off` device that never heard of the record of its account
/// asks before it takes the classical form all the same, counted from its
/// first question put to a connected relay; or after [`OWN_MISSES`]
/// questions without an answer, whichever comes first (the second review
/// of task 5б, C: home relays that refuse or never end the question).
const OWN_FALLBACK: Duration = Duration::from_secs(30);
/// See [`OWN_FALLBACK`].
const OWN_MISSES: u32 = 2;

/// What this device knows of the key record of its account, kept across
/// sessions: `<hex of the account> <word>` ([`OwnFact`]). One fact, one
/// writer ([`PqKeys::set_fact`]); the form of the device and the wraps to
/// myself read it through one predicate ([`PqKeys::own_classical`]).
pub(crate) const KEY_OWN_FACT: &str = "pq.own";

/// What this device knows of the key record of its account
/// ([`KEY_OWN_FACT`]; the review of the branch: one fact in place of four
/// doors).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnFact {
    /// Nothing yet: no relay answered of the record on this device.
    Unknown,
    /// Every connected home relay answered to its end that it holds none.
    None,
    /// A record of the account came to this device.
    Seen,
    /// The questions went without an answer past the bound
    /// ([`OWN_FALLBACK`], [`OWN_MISSES`]): taken as «none» all the same,
    /// what an account without the protection always had.
    FellBack,
}

impl OwnFact {
    fn word(self) -> &'static str {
        match self {
            OwnFact::Unknown => "unknown",
            OwnFact::None => "none",
            OwnFact::Seen => "seen",
            OwnFact::FellBack => "fell_back",
        }
    }

    fn of_word(word: &str) -> Self {
        match word {
            "none" => OwnFact::None,
            "seen" => OwnFact::Seen,
            "fell_back" => OwnFact::FellBack,
            _ => OwnFact::Unknown,
        }
    }
}

/// Whom the live subscriptions of key records name now, and under which
/// subscription (`MetaFollow::subscribe_pq_keys`): what [`PqKeys::answered`]
/// asks the pool about. Shared with the one that sends the subscriptions.
#[derive(Clone, Default)]
pub(crate) struct Followed(Arc<std::sync::Mutex<HashMap<String, String>>>);

impl Followed {
    /// Nobody on `server` (`None`: the home set) is named: said before its
    /// subscriptions are sent anew, so that an answer to the list of
    /// before is never taken for an answer about somebody new.
    pub(crate) fn clear(&self, server: Option<&str>) {
        let suffix = server.map(|id| format!("@{id}"));
        self.0.lock().unwrap().retain(|slot, _| match &suffix {
            Some(suffix) => !slot.ends_with(suffix.as_str()),
            None => slot.contains('@'),
        });
    }

    /// The subscription `sub` names `authors` on `server`: said once it
    /// was sent.
    pub(crate) fn name(&self, authors: &[PubKey], server: Option<&str>, sub: &str) {
        let mut named = self.0.lock().unwrap();
        for author in authors {
            named.insert(PqKeys::lookup_slot(author, server), sub.to_string());
        }
    }

    fn sub_of(&self, pubkey: &PubKey, server: Option<&str>) -> Option<String> {
        self.0.lock().unwrap().get(&PqKeys::lookup_slot(pubkey, server)).cloned()
    }
}

/// The keys of the accounts, mine and the others'. One per runtime.
/// What one home relay did with the questions about my record in this
/// session (the second re-review of the branch, 3).
#[derive(Clone, Debug)]
struct Standing {
    /// Questions left without an answer one after another, and when the
    /// first of them was put.
    misses: u32,
    since: Option<std::time::Instant>,
    /// Counted out of the answer: asked on its own, at `next`, the gap
    /// growing ([`PqKeys::ask_counted_out`]).
    out: bool,
    next: std::time::Instant,
    gap: Duration,
    /// Out of reach at the last look: asked the moment it is connected
    /// again, whatever its turn (the fourth re-review of the branch, F3).
    down: bool,
}

/// What one question to the relays of a scope did to their standings
/// ([`Standing`]): one that answered counts again; one that did not —
/// connected and silent, or out of reach past its first try (`down`) — is
/// left one more answer short, and counted out of the answer once it left
/// [`OUT_MISSES`] questions in a row over `out_after` at least while
/// another relay answered. The same rule for the home relays and for the
/// relays of a group (the fourth re-review of the branch, F2). The relays
/// counted out with this question.
fn tally(
    standings: &mut HashMap<String, Standing>,
    a: &messenger_transport::Answered,
    first: Duration,
    out_after: Duration,
) -> Vec<String> {
    let now = std::time::Instant::now();
    for url in &a.answered {
        standings.remove(url);
    }
    let mut counted = Vec::new();
    for (url, down) in a.silent.iter().map(|u| (u, false)).chain(a.down.iter().map(|u| (u, true))) {
        let s = standings.entry(url.clone()).or_insert(Standing { misses: 0, since: None, out: false, next: now, gap: Duration::ZERO, down });
        s.down = down;
        if s.out {
            continue;
        }
        s.misses += 1;
        let since = *s.since.get_or_insert(now);
        if s.misses >= OUT_MISSES && now.duration_since(since) >= out_after && !a.answered.is_empty() {
            s.out = true;
            s.gap = first;
            s.next = now + first;
            counted.push(url.clone());
        }
    }
    counted
}

/// Whether the answer `a` is whole for a decision: some relay answered,
/// none is still at its first try, and every one that did not answer is
/// counted out ([`tally`]).
fn whole_by(standings: &HashMap<String, Standing>, a: &messenger_transport::Answered) -> bool {
    let out = |u: &String| standings.get(u).is_some_and(|s| s.out);
    !a.answered.is_empty() && a.pending.is_empty() && a.silent.iter().chain(&a.down).all(out)
}

/// What the home relays said of my record to one question
/// ([`PqKeys::ask_home`]).
#[derive(Debug, Default)]
pub(crate) struct Home {
    /// The events of my record they brought, applied, readable or not.
    pub(crate) events: Vec<Event>,
    /// Every relay that counts answered to its end, and none of them is
    /// still to connect: «none» is an answer, and a record may be signed.
    pub(crate) whole: bool,
    /// Those that answered.
    pub(crate) answered: Vec<String>,
    /// Those that did not, or have not connected yet, counted out or not:
    /// what a person's decision waits for ([`code::RELAY_SILENT`](crate::pqaccount::code::RELAY_SILENT)).
    pub(crate) silent: Vec<String>,
    /// Those counted out of the answer for the session.
    pub(crate) out: Vec<String>,
    /// Those of [`Self::silent`] still at their first try to connect:
    /// not asked, and their answer not known (`Answered::pending`).
    pub(crate) pending: Vec<String>,
    /// What each relay that answered sent (`Answered::by`).
    pub(crate) by: HashMap<String, Vec<String>>,
}

impl Home {
    /// Not whole only because home relays are still at their first try
    /// to connect: every relay that did not answer is counted out or is
    /// one of those. Nothing is known of them yet, and nothing was
    /// counted (round 6 of pq/enable, R6-1).
    pub(crate) fn waits_for_a_try(&self) -> bool {
        let waited = |u: &String| self.out.contains(u) || self.pending.contains(u);
        !self.whole && !self.pending.is_empty() && self.silent.iter().all(waited)
    }
}

/// When a question about the record of an account last went without an
/// answer: for whom, when, the gap of the row and how long this one
/// waits (`PqKeys::own_unanswered`).
type Unanswered = (PubKey, std::time::Instant, Option<Duration>, Duration);

/// Whether `e` is the record `mine` (its generation and key), whatever
/// its date.
fn is_mine(e: &Event, mine: &Mine) -> bool {
    KeyRecord::parse(&e.content).is_ok_and(|r| r.generation == mine.generation && r.kem == mine.key)
}

/// Whether the relay `url` holds my record for whoever reads it, by what
/// it sent (`by`) among `events`: the newest it sent (by date) is mine,
/// or it sent one of a newer generation (that one is the ratchet's
/// business, never a reason to write over it). A relay that sent none,
/// or whose newest is another record — an older generation a restored
/// device signed later — does not hold it. One rule for the daily check
/// and for the relays asked apart (the fifth re-review of the branch, 6;
/// the sixth, 3).
fn holds(events: &[Event], by: &HashMap<String, Vec<String>>, url: &str, mine: &Mine) -> bool {
    let Some(ids) = by.get(url) else { return false };
    let sent: Vec<&Event> = events.iter().filter(|e| ids.contains(&e.id.to_hex())).collect();
    sent.iter().any(|e| KeyRecord::parse(&e.content).is_ok_and(|r| r.generation > mine.generation))
        || sent.iter().max_by_key(|e| e.created_at).is_some_and(|e| is_mine(e, mine))
}

/// Whether what a relay said in its `OK false` refuses the event for
/// good (NIP-01 `blocked:`, `restricted:`: its policy), as opposed to a
/// failure of the way there or a relay busy now. Not `invalid:`: a relay
/// says it of an event whose date it does not take now (`created_at too
/// late` while the clocks differ), which a later try may pass (the
/// seventh re-review of the branch, 1.1).
fn refuses_outright(message: &str) -> bool {
    let m = message.trim_start();
    ["blocked:", "restricted:"].iter().any(|p| m.starts_with(p))
}

pub struct PqKeys {
    store: Store,
    identity: Arc<IdentityService>,
    relays: Arc<RelayService>,
    outbox: Outbox,
    ui: broadcast::Sender<UiEvent>,
    /// My key, as of `pq_changes`: read from the secret store only when
    /// that changes.
    mine: std::sync::Mutex<Option<(u64, Option<Mine>)>>,
    /// One record through the ratchet at a time.
    apply_one: tokio::sync::Mutex<()>,
    /// When each key was asked on demand (`<hex>` or `<hex>@<server>`).
    asked: std::sync::Mutex<HashMap<String, i64>>,
    /// When the relays said in this session that a key has no record, to
    /// the end of a question that was whole ([`Self::meet`]), by the slot
    /// of [`Self::asked`]: not asked again within [`ASK_GAP_SECS`].
    none: std::sync::Mutex<HashMap<String, i64>>,
    /// One lookup of a key at a time: a second caller waits and takes the
    /// first one's answer.
    lookups: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The peers a wrap was refused for want of the word of the relays,
    /// by the slot of [`Self::asked`]: the loop of the session asks about
    /// them behind and tells the page when the word came
    /// ([`Self::want_word`], [`Self::words_pass`]). What a queue of
    /// messages that go by themselves would stand on.
    wanted: std::sync::Mutex<HashMap<String, Wanted>>,
    /// When a question about key records put to the relays of a scope
    /// (`""`: the home set) last went without a whole answer
    /// ([`NOTE_GAP`]).
    scope_unanswered: std::sync::Mutex<HashMap<String, std::time::Instant>>,
    /// [`WORD_GAP`], [`WORD_GAP_SOON`], [`WORD_GAP_MAX`]; shorter in the
    /// tests that need it.
    word_gaps: std::sync::Mutex<(Duration, Duration, Duration)>,
    /// [`NOTE_GAP`]; set by the tests that must not go by the clock.
    note_gap: std::sync::Mutex<Duration>,
    /// [`FETCH_PATIENCE`] of the questions a send waits for
    /// ([`Self::ask_home`], [`Self::ask_word`]); set by the test that
    /// must see a question end by the answer of the relay alone.
    patience: std::sync::Mutex<Duration>,
    /// For the tests that are not about the protection
    /// ([`Self::tell_offline`]).
    #[cfg(test)]
    offline_word: std::sync::atomic::AtomicBool,
    /// For the tests: how many wraps came to wait for the word of the
    /// relays about my own account (`Directory::key_of`, right before
    /// its bounded question): what a test holds the answer of a relay
    /// for.
    #[cfg(test)]
    pub(crate) own_waits: std::sync::atomic::AtomicUsize,
    /// The state last seen by the loop (told to the page when it changes).
    told: std::sync::Mutex<Option<PqState>>,
    /// How many wraps waited when the loop last looked (told to the page
    /// when it changes).
    told_pending: std::sync::Mutex<Option<i64>>,
    /// The key this device opens hybrid wraps with: read by the ingress,
    /// set here when the secret is read ([`Self::mine`]).
    slot: PqSlot,
    /// Whom the live subscriptions of key records name ([`Followed`]).
    followed: Followed,
    /// The account a relay answered of in this session, to its end, its
    /// events applied, or whose record came: the loop asks no more in this
    /// session. Keyed by the account (the second review of task 5б, H);
    /// what the answer was is the fact ([`OwnFact`]).
    own_answered: std::sync::Mutex<Option<PubKey>>,
    /// Rung whenever the fact moves or a record of mine is applied: the
    /// loop of the form looks at once ([`ownform::form_loop`]).
    pub(crate) own_changed: Notify,
    /// One question for my own record at a time ([`Self::ask_own`]).
    own_lookup: tokio::sync::Mutex<()>,
    /// When such a question last went without an answer, for whom, the
    /// gap of the row (growing while they go unanswered; none before
    /// the first that counts in it), and how long this one waits: the
    /// gap of the row, or less after a question that only waited for a
    /// relay at its first try ([`TRY_GAP`]).
    own_unanswered: std::sync::Mutex<Option<Unanswered>>,
    /// How many questions of this session were put [`TRY_GAP`] after the
    /// one before ([`TRY_WAITS`] at most).
    try_waits: std::sync::atomic::AtomicU32,
    /// [`OWN_ASK_GAP`], [`OWN_ASK_GAP_MAX`], [`OUT_AFTER`]; shorter in the
    /// tests that need it.
    gaps: std::sync::Mutex<(Duration, Duration, Duration)>,
    /// What each home relay did with the questions about my record in this
    /// session ([`Standing`]), by its address without its key.
    standings: std::sync::Mutex<HashMap<String, Standing>>,
    /// The writer of the fact one at a time ([`Self::set_fact`]).
    fact_one: tokio::sync::Mutex<()>,
    /// Of the questions put to connected relays about my record in this
    /// session: for whom, how many went without an answer, and when the
    /// first was put ([`OWN_FALLBACK`]).
    own_misses: std::sync::Mutex<Option<(PubKey, u32, std::time::Instant)>>,
    /// When each relay owed my record ([`KEY_OWED`]) is asked next in this
    /// session, the gap after that, and whether it was out of reach at its
    /// turn; one not here is asked at once.
    owed_turns: std::sync::Mutex<HashMap<String, (std::time::Instant, Duration, bool)>>,
    /// The standings of the relays of each scope a group looked for key
    /// records in ([`PqKeys::tally_of`]).
    scope_standings: std::sync::Mutex<HashMap<String, HashMap<String, Standing>>>,
    /// The partial publication of my record refused by every relay it was
    /// written to: of which record, how many times, when it is tried
    /// again and the gap (the fourth re-review of the branch, F5).
    refused: std::sync::Mutex<Option<(String, u32, std::time::Instant, Duration)>>,
    /// Rung when a record of mine came: the loop looks at once.
    ring: Notify,
    /// How many times a relay brought a record of another key under the
    /// generation of my secret, which mine outranks: my record is written
    /// over it at the next look ([`Self::step`]).
    contested: std::sync::atomic::AtomicU64,
    /// The protection turns on by itself on this runtime
    /// (`MessengerConfig::pq_auto`; [`crate::pqaccount`], «Turned on»).
    pub(crate) auto: enable::Auto,
    /// How many questions about one key record this device put to the
    /// relays and waited for (for the tests: «nothing was waited for»
    /// without a clock).
    questions: std::sync::atomic::AtomicU64,
    /// How many times the loop of the session looked (for the tests).
    looks: std::sync::atomic::AtomicU64,
    /// The latest question about my record (by its number in
    /// [`Self::questions`]) that got a whole answer: an answer missed by an
    /// older question that ended after it is no reason to wait a gap (the
    /// sixth re-review of the branch, 6).
    answered_round: std::sync::atomic::AtomicU64,
    /// The home relays that refused my record outright (`OK false` with
    /// [`refuses_outright`]) in this session, and how many times, by the
    /// fingerprint of the record and the relay: a record made anew is
    /// another one to them (the seventh re-review, 2.3); at
    /// [`PARTIAL_REFUSALS`] they are owed it no more and are not judged
    /// by the daily check (the sixth re-review, 1 and 2).
    refusals: std::sync::Mutex<HashMap<(String, String), u32>>,
    /// Held while a record of my key is signed ([`Self::record_event`]:
    /// the secret read again, the record signed, its mark kept) and while
    /// a brought secret takes the place of the one held
    /// ([`crate::MessengerRuntime::pq_adopt`]: «no record of it was ever
    /// signed» checked, the secret installed). One or the other: a record
    /// is never signed for a secret between the look that found it never
    /// shown and its replacement, nor for one that was replaced while the
    /// relays were asked (round 3 of pq/enable, F1).
    signing: tokio::sync::Mutex<()>,
    /// For the tests: places where a task is held ([`Gates`]).
    #[cfg(test)]
    pub(crate) gates: Gates,
}

/// For the tests: a named place in the code where a task waits until the
/// test lets it go, so that a race is put in the order the test tells.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Gates(std::sync::Mutex<HashMap<&'static str, Arc<(std::sync::atomic::AtomicU64, tokio::sync::Semaphore)>>>);

#[cfg(test)]
impl Gates {
    /// Whoever comes to `at` from now on waits there.
    pub(crate) fn shut(&self, at: &'static str) {
        self.0.lock().unwrap().insert(at, Arc::new((std::sync::atomic::AtomicU64::new(0), tokio::sync::Semaphore::new(0))));
    }

    /// How many came to `at` since it was shut.
    pub(crate) fn came(&self, at: &'static str) -> u64 {
        self.0.lock().unwrap().get(at).map_or(0, |g| g.0.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Those waiting at `at` go on, and nobody waits there any more.
    pub(crate) fn open(&self, at: &'static str) {
        if let Some(gate) = self.0.lock().unwrap().remove(at) {
            gate.1.close();
        }
    }

    pub(crate) async fn pass(&self, at: &'static str) {
        let gate = self.0.lock().unwrap().get(at).cloned();
        if let Some(gate) = gate {
            gate.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = gate.1.acquire().await;
        }
    }
}

impl PqKeys {
    pub(crate) fn new(
        store: Store,
        identity: Arc<IdentityService>,
        relays: Arc<RelayService>,
        outbox: Outbox,
        ui: broadcast::Sender<UiEvent>,
    ) -> Self {
        Self {
            store,
            identity,
            relays,
            outbox,
            ui,
            mine: std::sync::Mutex::new(None),
            apply_one: tokio::sync::Mutex::new(()),
            asked: std::sync::Mutex::new(HashMap::new()),
            none: std::sync::Mutex::new(HashMap::new()),
            lookups: std::sync::Mutex::new(HashMap::new()),
            wanted: std::sync::Mutex::new(HashMap::new()),
            scope_unanswered: std::sync::Mutex::new(HashMap::new()),
            word_gaps: std::sync::Mutex::new((WORD_GAP, WORD_GAP_SOON, WORD_GAP_MAX)),
            note_gap: std::sync::Mutex::new(NOTE_GAP),
            patience: std::sync::Mutex::new(FETCH_PATIENCE),
            #[cfg(test)]
            offline_word: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            own_waits: std::sync::atomic::AtomicUsize::new(0),
            told: std::sync::Mutex::new(None),
            told_pending: std::sync::Mutex::new(None),
            slot: PqSlot::default(),
            followed: Followed::default(),
            own_answered: std::sync::Mutex::new(None),
            own_changed: Notify::new(),
            own_lookup: tokio::sync::Mutex::new(()),
            own_unanswered: std::sync::Mutex::new(None),
            try_waits: std::sync::atomic::AtomicU32::new(0),
            gaps: std::sync::Mutex::new((OWN_ASK_GAP, OWN_ASK_GAP_MAX, OUT_AFTER)),
            standings: std::sync::Mutex::new(HashMap::new()),
            fact_one: tokio::sync::Mutex::new(()),
            own_misses: std::sync::Mutex::new(None),
            owed_turns: std::sync::Mutex::new(HashMap::new()),
            scope_standings: std::sync::Mutex::new(HashMap::new()),
            refused: std::sync::Mutex::new(None),
            ring: Notify::new(),
            contested: std::sync::atomic::AtomicU64::new(0),
            auto: enable::Auto::default(),
            questions: std::sync::atomic::AtomicU64::new(0),
            looks: std::sync::atomic::AtomicU64::new(0),
            answered_round: std::sync::atomic::AtomicU64::new(0),
            refusals: std::sync::Mutex::new(HashMap::new()),
            signing: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            gates: Gates::default(),
        }
    }

    /// Nothing is signed for a key of this device while the answer lives
    /// ([`Self::signing`]).
    pub(crate) async fn signing(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.signing.lock().await
    }

    /// A session starts, maybe of another identity than the one before
    /// in this process: what the relays told of a record in the session of
    /// before, the questions it put and when, and what it read of the
    /// secret and the state are forgotten (the second review of task 5б,
    /// finding 3; «in this session» of decision D23).
    pub(crate) fn session_started(&self) {
        *self.own_answered.lock().unwrap() = None;
        *self.own_unanswered.lock().unwrap() = None;
        self.try_waits.store(0, std::sync::atomic::Ordering::SeqCst);
        self.standings.lock().unwrap().clear();
        self.owed_turns.lock().unwrap().clear();
        self.scope_standings.lock().unwrap().clear();
        *self.refused.lock().unwrap() = None;
        self.refusals.lock().unwrap().clear();
        *self.own_misses.lock().unwrap() = None;
        self.asked.lock().unwrap().clear();
        self.none.lock().unwrap().clear();
        self.wanted.lock().unwrap().clear();
        self.scope_unanswered.lock().unwrap().clear();
        *self.mine.lock().unwrap() = None;
        *self.told.lock().unwrap() = None;
        *self.told_pending.lock().unwrap() = None;
        self.auto.session_started();
    }

    /// The loop of the session looks now and not at its next tick: the
    /// secret of this device changed (`crate::pqaccount`).
    pub(crate) fn wake(&self) {
        self.ring.notify_one();
        // The form too: a secret made or taken here moves it at once.
        self.own_changed.notify_one();
    }

    /// For the tests: the gaps after an unanswered question (first, at
    /// most) and the bound past which a silent home relay is counted out.
    #[cfg(test)]
    pub(crate) fn set_gaps(&self, first: Duration, max: Duration, out_after: Duration) {
        *self.gaps.lock().unwrap() = (first, max, out_after);
    }

    /// For the tests: the gaps of the questions asked behind for the word
    /// about a peer (first, at most while a relay may be counted out, at
    /// most).
    #[cfg(test)]
    pub(crate) fn set_word_gaps(&self, first: Duration, soon: Duration, max: Duration) {
        *self.word_gaps.lock().unwrap() = (first, soon, max);
    }

    /// For the tests: the gap of the notes ([`NOTE_GAP`]), so that a test
    /// of it does not go by the clock (`Duration::MAX`: a question that
    /// went without a whole answer holds every note after it back;
    /// `Duration::ZERO`: none).
    #[cfg(test)]
    pub(crate) fn set_note_gap(&self, gap: Duration) {
        *self.note_gap.lock().unwrap() = gap;
    }

    /// For the tests: how long a question a send waits for is given
    /// ([`FETCH_PATIENCE`]), so that a test that holds the answer of a
    /// relay sees the question end by that answer and by nothing else
    /// (a patience longer than the test waits for anything).
    #[cfg(test)]
    pub(crate) fn set_patience(&self, patience: Duration) {
        *self.patience.lock().unwrap() = patience;
    }

    /// How long a question a send waits for is given.
    fn patience(&self) -> Duration {
        *self.patience.lock().unwrap()
    }

    #[cfg(test)]
    pub(crate) fn looks(&self) -> u64 {
        self.looks.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// My key, `None` while this device holds no secret. Read from the
    /// secret store only after `pq_changes` moved; the keys the ingress
    /// opens hybrid wraps with ([`Self::slot`]: this one, then those of
    /// the secrets it replaced) are set by the same read.
    pub(crate) async fn mine(&self) -> Result<Option<Mine>> {
        let changes = self.identity.pq_changes();
        if let Some((at, mine)) = self.mine.lock().unwrap().as_ref() {
            if *at == changes {
                return Ok(mine.clone());
            }
        }
        let pq = self.identity.pq().await?;
        let mine = pq.as_ref().map(|pq| Mine { generation: pq.generation, key: pq.secret.kem().public_key().clone() });
        // To open with, after the key of now: the keys of the secrets it
        // replaced here (decision D21). Never `Mine`: nothing is sealed to
        // them and no record of them is published.
        let earlier = match &pq {
            Some(_) => self.identity.pq_earlier_at().await?.iter().map(|(e, at)| (e.secret.kem(), e.generation, Some(*at))).collect(),
            None => Vec::new(),
        };
        self.slot.set(pq.map(|pq| Held::with_earlier_at(pq.secret.kem(), pq.generation, earlier)));
        *self.mine.lock().unwrap() = Some((changes, mine.clone()));
        Ok(mine)
    }

    /// The key this device opens hybrid wraps with, as the last read of
    /// the secret left it: shared with the ingress of the session.
    pub(crate) fn slot(&self) -> PqSlot {
        self.slot.clone()
    }

    /// The key my own copies and the notes to my devices are sealed to:
    /// the key of my account as this device knows it. The record's, when
    /// it stands over my secret ([`Against::Yields`], `NeedsConfirm`: the
    /// secret was made on another device, and what is sealed to the key of
    /// this one no other device of mine would open) and when this device
    /// holds no secret (decision D5 of internal/pq-plan.md: the secret is
    /// not needed to seal); my secret's when it stands over the record or
    /// none is here yet (`Unpublished`: this device made the secret and
    /// its record is on its way). `None`: neither is here.
    ///
    /// A secret that could not be read is not «no secret»: with a record
    /// kept the record is the answer (a closed secret store does not hide
    /// the published key, and neither does any other failure), without
    /// one a closed store is `None` as before and any other failure is
    /// the error — were it `None`, a store that fails would send my
    /// copies under NIP-44 on a device that holds a secret.
    pub(crate) async fn own_key(&self, me: &PubKey) -> Result<Option<(KemPublicKey, u32)>> {
        let mine = self.mine().await;
        let row = pq_keys::get(&self.store, me.as_hex()).await?;
        Ok(match (mine, row) {
            (Ok(Some(m)), Some(r)) if against(&m, &r) != Against::Stands => Some((messenger_dm::pq::key_of_row(&r)?, r.generation)),
            (Ok(Some(m)), _) => Some((m.key, m.generation)),
            (_, Some(r)) => Some((messenger_dm::pq::key_of_row(&r)?, r.generation)),
            (Ok(None) | Err(MessengerError::SecretsLocked), None) => None,
            (Err(e), None) => return Err(e),
        })
    }

    /// Whom the live subscriptions of key records name: for the one that
    /// sends them.
    pub(crate) fn followed(&self) -> Followed {
        self.followed.clone()
    }

    /// Whether what the relays hold of the key record of `pubkey` on
    /// `server` (`None`: the home set) is known in this session without a
    /// question: a live subscription of key records names the account and
    /// the relays answered it to its end as it stands (every connected
    /// one, or one of them and [`FETCH_PATIENCE`] since). A record there
    /// was comes through the ratchet, and one published later comes with
    /// the subscription: good for a lookup nothing is decided by
    /// ([`Self::ensure`], behind a wrap). It is not the word a wrap or an
    /// envelope of a group key goes by ([`Self::meet`],
    /// `GroupPqBridge::ensure`): the end of the answer is heard before
    /// what it brought is applied, and it is kept across a link that
    /// fell and came back. `false` in silent mode and without a
    /// connected relay.
    pub(crate) async fn answered(&self, pubkey: &PubKey, server: Option<&str>) -> bool {
        let Some(sub) = self.followed.sub_of(pubkey, server) else { return false };
        let pool = self.relays.pool().await;
        pool.live_answered(&messenger_core::SubId(sub), &crate::scopes::of_server(server), FETCH_PATIENCE).await
    }

    /// What this device knows of the record of `me` ([`OwnFact`]): the
    /// fact kept for another account is no fact of this one.
    pub(crate) async fn own_fact(&self, me: &PubKey) -> OwnFact {
        match settings::get(&self.store, KEY_OWN_FACT).await {
            Ok(Some(v)) => match v.split_once(' ') {
                Some((who, word)) if who == me.as_hex() => OwnFact::of_word(word),
                _ => OwnFact::Unknown,
            },
            Ok(None) => OwnFact::Unknown,
            Err(e) => {
                eprintln!("messenger pq: what this device knows of the record of its account not read: {e}");
                OwnFact::Unknown
            }
        }
    }

    /// The one writer of the fact: kept, and the form told at once when
    /// it moved. A fall back never takes the place of what a relay said.
    async fn set_fact(&self, me: &PubKey, fact: OwnFact) {
        let _one = self.fact_one.lock().await;
        // Never «none» while a record of the account is kept here, whatever
        // came between the answer and this write (the second re-review of
        // the branch, 8).
        let fact = match fact {
            OwnFact::None | OwnFact::FellBack if matches!(pq_keys::get(&self.store, me.as_hex()).await, Ok(Some(_))) => OwnFact::Seen,
            fact => fact,
        };
        let was = self.own_fact(me).await;
        if was == fact || (fact == OwnFact::FellBack && was != OwnFact::Unknown) {
            return;
        }
        if let Err(e) = settings::set(&self.store, KEY_OWN_FACT, &format!("{} {}", me.as_hex(), fact.word())).await {
            eprintln!("messenger pq: what this device knows of the record of its account not kept: {e}");
        }
        self.own_changed.notify_one();
    }

    /// This device made or took the secret of `me`, so its account has a
    /// record (made, or to be published): the fact says «seen» (the second
    /// re-review of the branch, 10).
    pub(crate) async fn own_seen(&self, me: &PubKey) {
        self.set_fact(me, OwnFact::Seen).await;
    }

    /// The one predicate: whether an `Off` device of `me` takes the
    /// classical form, and a wrap to myself is sealed classically without
    /// a question: the relays said «none», or the questions went past the
    /// bound ([`OwnFact`]). A record seen, or nothing known, is no ground.
    /// What a fresh device of a protected account behind relays that
    /// refuse or hide the record risks by the bound is the trade of
    /// decision D23 (internal/messenger-wire.md §8, M14).
    pub(crate) async fn own_classical(&self, me: &PubKey) -> bool {
        matches!(self.own_fact(me).await, OwnFact::None | OwnFact::FellBack)
    }

    /// Whether a relay answered of the record of `me` in this session
    /// (the loop then asks no more).
    pub(super) fn answered_now(&self, me: &PubKey) -> bool {
        self.own_answered.lock().unwrap().as_ref() == Some(me)
    }

    /// The home relays answered of the record of `me` (every one that
    /// counts, to its end), what they brought applied: the fact is «seen»
    /// when they brought an event of it, readable or not (the second
    /// re-review of the branch, 4), or this device holds a record of the
    /// account now; «none» otherwise.
    async fn told_of(&self, me: &PubKey, brought: bool) {
        *self.own_answered.lock().unwrap() = Some(me.clone());
        {
            let mut unanswered = self.own_unanswered.lock().unwrap();
            if unanswered.as_ref().is_some_and(|(who, ..)| who == me) {
                *unanswered = None;
            }
        }
        let held = matches!(pq_keys::get(&self.store, me.as_hex()).await, Ok(Some(_)));
        self.set_fact(me, if brought || held { OwnFact::Seen } else { OwnFact::None }).await;
    }

    /// A question about the record of `me` went without an answer now:
    /// the next waits the gap, twice the last one while they go
    /// unanswered one after another, up to [`OWN_ASK_GAP_MAX`]. `since`:
    /// the number of [`Self::questions`] before the question was put; a
    /// question put after it that got a whole answer makes this one late,
    /// and it is let go (the sixth re-review of the branch, 6).
    fn unanswered(&self, me: &PubKey, since: Option<u64>) {
        if since.is_some_and(|s| self.answered_round.load(std::sync::atomic::Ordering::SeqCst) > s) {
            return;
        }
        let (first, max, _) = *self.gaps.lock().unwrap();
        let mut u = self.own_unanswered.lock().unwrap();
        let gap = match u.as_ref() {
            Some((who, _, Some(gap), _)) if who == me => (*gap * 2).min(max),
            _ => first,
        };
        *u = Some((me.clone(), std::time::Instant::now(), Some(gap), gap));
    }

    /// The gap a question about the record of `me` left without an
    /// answer holds the next one no longer: the secret was made a moment
    /// ago ([`Self::enable_by_itself`]), and the question of its
    /// publication is another one, put at once (round 6 of pq/enable).
    pub(super) fn unanswered_over(&self, me: &PubKey) {
        let mut unanswered = self.own_unanswered.lock().unwrap();
        if unanswered.as_ref().is_some_and(|(who, ..)| who == me) {
            *unanswered = None;
        }
    }

    /// The gap of the row of questions about the record of `me` that
    /// went without an answer, as it stands now; none when the row has
    /// not begun.
    fn unanswered_row(&self, me: &PubKey) -> Option<Duration> {
        let u = self.own_unanswered.lock().unwrap();
        u.as_ref()
            .filter(|(who, ..)| who == me)
            .and_then(|(_, _, row, _)| *row)
    }

    /// How long the next question waits after one whose answer was not
    /// whole only because home relays are still at their first try to
    /// connect ([`TRY_GAP`], and no longer than the gap of a question
    /// without an answer); none once the session put [`TRY_WAITS`] such
    /// questions, and the gap grows as after any other.
    pub(super) fn try_wait(&self) -> Option<Duration> {
        let (first, _, _) = *self.gaps.lock().unwrap();
        let n = self
            .try_waits
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (n < TRY_WAITS).then(|| TRY_GAP.min(first))
    }

    /// The question about the record of `me` just put was not whole only
    /// because home relays are still at their first try
    /// ([`Home::waits_for_a_try`]): the next one waits [`Self::try_wait`]
    /// and not the gap of the row, which stands as it stood before that
    /// question (`row`) — it is not one of the row (round 6 of pq/enable,
    /// R6-1).
    fn unanswered_for_a_try(&self, me: &PubKey, row: Option<Duration>) {
        if let Some(wait) = self.try_wait() {
            *self.own_unanswered.lock().unwrap() =
                Some((me.clone(), std::time::Instant::now(), row, wait));
        }
    }

    /// Whether a question about the record of `me` went without an answer
    /// within its gap.
    pub(super) fn unanswered_lately(&self, me: &PubKey) -> bool {
        // While a person waits for the word (a wrap was refused,
        // [`Self::want_word`]) the gap is no longer than the one of the
        // questions about a peer.
        let most = if self.wanted.lock().unwrap().is_empty() { Duration::MAX } else { self.word_gaps.lock().unwrap().2 };
        self.own_unanswered.lock().unwrap().as_ref().is_some_and(|(who, at, _, wait)| who == me && at.elapsed() < (*wait).min(most))
    }

    /// A question about my record was put to a connected relay (`missed`:
    /// and went without an answer). Whether the questions without an
    /// answer reached [`OWN_MISSES`] with it: relays that refuse at once
    /// are not asked at every tick of the loop past the bound.
    fn question_put(&self, me: &PubKey, missed: bool) -> bool {
        let mut misses = self.own_misses.lock().unwrap();
        if misses.as_ref().is_none_or(|(who, _, _)| who != me) {
            *misses = Some((me.clone(), 0, std::time::Instant::now()));
        }
        match misses.as_mut().filter(|_| missed) {
            Some((_, n, _)) => {
                *n = n.saturating_add(1);
                *n >= OWN_MISSES
            }
            None => false,
        }
    }

    /// The bound of the questions of this session ([`OWN_FALLBACK`],
    /// [`OWN_MISSES`]): past it, with nothing answered, the fact becomes
    /// «fell back», kept for the sessions after this one, which start
    /// classical at once and ask behind.
    async fn mind_the_bound(&self, me: &PubKey) {
        let past = self
            .own_misses
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(who, n, first)| who == me && (*n >= OWN_MISSES || first.elapsed() >= OWN_FALLBACK));
        if past && !self.answered_now(me) {
            self.set_fact(me, OwnFact::FellBack).await;
        }
    }

    /// For the tests: a relay told this device that `me` has no record.
    #[cfg(test)]
    pub(crate) async fn mark_told(&self, me: &PubKey) {
        self.told_of(me, false).await;
    }

    /// For the tests that are not about the protection
    /// (`crate::testing::log_in`): a question about key records that
    /// could not be put at all — no relay of its scope connected, or
    /// silent mode, as most tests run — is taken as answered whole with
    /// nothing, as relays that hold no record of anybody answer. It
    /// stands in for the relays alone, at the two places a question
    /// leaves ([`Self::ask_own`], [`Self::ask_word`]): the rule above
    /// them runs as in the app, and a question that was put is judged
    /// by what the relays did with it.
    #[cfg(test)]
    pub(crate) fn tell_offline(&self) {
        self.offline_word.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a question that could not be put counts as answered whole
    /// with nothing: never outside the tests ([`Self::tell_offline`]).
    fn offline_answer(&self) -> bool {
        #[cfg(test)]
        return self.offline_word.load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        false
    }

    /// One question to the home relays for the record of my own account,
    /// bounded by [`FETCH_PATIENCE`], one at a time (a second caller waits
    /// for the first and takes its answer): what a send waits for when
    /// this device knows no key of its account and no relay told it of
    /// one yet. Whether the answer is known after it. Nothing is asked,
    /// and nothing waited for, without a connected relay or in silent
    /// mode; after a question no relay answered the next is made
    /// [`OWN_ASK_GAP`] later at the earliest. A question no relay could
    /// take starts no gap, however long the device took over it: the
    /// relay connected next is asked at once.
    pub(crate) async fn ask_own(&self, me: &PubKey) -> bool {
        let _one = self.own_lookup.lock().await;
        if self.answered_now(me) {
            return true;
        }
        if self.unanswered_lately(me) {
            return false;
        }
        let began = std::time::Instant::now();
        let since = self.questions.load(std::sync::atomic::Ordering::SeqCst);
        let pool = self.relays.pool().await;
        let put = !pool.is_silent() && pool.connected_in(&crate::scopes::of_server(None)).await > 0;
        // A record found is applied and counts, from any relay; «none»
        // only when every home relay that counts said it (the second
        // review of task 5б, B; [`Self::ask_home`]).
        let answer = self.ask_home(me).await;
        // Whether a relay took the question: `ask_home` fails before
        // anything is asked when none is connected and in silent mode (a
        // store that failed over the answer is no silent relay either).
        let asked = answer.is_ok();
        let told = match answer {
            Ok(home) => !home.events.is_empty() || home.whole,
            Err(_) if self.offline_answer() => {
                self.told_of(me, false).await;
                true
            }
            Err(_) => false,
        };
        // Waited for nothing, or one more refusal past the bound: not
        // again at once. One question makes the gap grow once (the third
        // re-review of the branch, 5). Only a question a relay took
        // waited for one: the time of one that none could take is the
        // device's own (a slow start, a stall), and a gap it began held
        // back the question when the relay came, and refused the
        // messages of that minute at once (the flake of 2026-12-09).
        let waited = asked && !told && began.elapsed() >= self.patience() / 2;
        let past = put && self.question_put(me, !told);
        if waited || past {
            self.unanswered(me, Some(since));
        }
        if put {
            self.mind_the_bound(me).await;
        }
        told
    }

    /// One question to the home relays for the record of `me`, those
    /// counted out excepted ([`Standing`]): what they brought applied, the
    /// fact written when it is an answer ([`Self::told_of`]), and what each
    /// relay did kept. A relay left without an answer [`OUT_MISSES`]
    /// questions running, over [`OUT_AFTER`] at least, while another
    /// answered, is counted out for the session, which the log says by its
    /// address; it is asked on its own from then on
    /// ([`Self::ask_counted_out`]). An error when no home relay is
    /// connected (nothing asked), or in silent mode.
    pub(crate) async fn ask_home(&self, me: &PubKey) -> Result<Home> {
        let pool = self.relays.pool().await;
        self.forget_gone(&pool).await;
        let out: Vec<String> = self.standings.lock().unwrap().iter().filter(|(_, s)| s.out).map(|(u, _)| u.clone()).collect();
        let round = self.questions.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let mut a = pool
            .fetch_answered_by(&filters::pq_key_of(me), &crate::scopes::of_server(None), self.patience(), messenger_transport::Pick::Except(&out))
            .await?;
        let events = self.apply_found(me, std::mem::take(&mut a.found), me).await?;
        let (first, _, out_after) = *self.gaps.lock().unwrap();
        let whole = {
            let mut standings = self.standings.lock().unwrap();
            for url in tally(&mut standings, &a, first, out_after) {
                eprintln!("messenger pq: the home relay {url} left {OUT_MISSES} questions about the key record of this account without an answer; counted out for this session");
            }
            whole_by(&standings, &a)
        };
        let counted_out: Vec<String> = self.standings.lock().unwrap().iter().filter(|(_, s)| s.out).map(|(u, _)| u.clone()).collect();
        if whole {
            self.answered_round.fetch_max(round, std::sync::atomic::Ordering::SeqCst);
        }
        if !events.is_empty() || whole {
            self.told_of(me, !events.is_empty()).await;
        }
        let mut silent = a.silent.clone();
        silent.extend(a.down.iter().cloned());
        silent.extend(a.pending.iter().cloned());
        for u in &counted_out {
            if !silent.contains(u) {
                silent.push(u.clone());
            }
        }
        Ok(Home {
            events,
            whole,
            answered: a.answered,
            silent,
            out: counted_out,
            pending: a.pending,
            by: a.by,
        })
    }

    /// The home relays `urls` are counted out for this session, as
    /// [`tally`] counts out one that met its rule within the session:
    /// the questions they left without an answer were counted across the
    /// sessions and met the same rule (`enable::KEY_HOME_MISSES`; the
    /// follow-up of round 4 of pq/enable). From here on the session
    /// treats them as any relay it counted out itself: the answer of the
    /// others is whole without them, they are asked on their own
    /// ([`Self::ask_counted_out`]), owed the record, and counted again
    /// the moment one answers.
    pub(crate) fn count_out_home(&self, urls: &[String]) {
        let (first, _, _) = *self.gaps.lock().unwrap();
        let now = std::time::Instant::now();
        let mut standings = self.standings.lock().unwrap();
        for url in urls {
            let s = standings.entry(url.clone()).or_insert(Standing {
                misses: 0,
                since: None,
                out: false,
                next: now,
                gap: Duration::ZERO,
                down: false,
            });
            if !s.out {
                s.out = true;
                s.gap = first;
                s.next = now + first;
                eprintln!("messenger pq: the home relay {url} left {OUT_MISSES} questions about the key record of this account without an answer, counted across the sessions; counted out for this session");
            }
        }
    }

    /// What this session keeps of relays that are no longer in the home
    /// set (the person turned one off or removed it) is forgotten: a relay
    /// gone neither stays counted out nor holds back a decision of the
    /// person (the third re-review of the branch, 2).
    async fn forget_gone(&self, pool: &messenger_transport::RelayPool) {
        let home = pool.names_in(&crate::scopes::of_server(None)).await;
        self.standings.lock().unwrap().retain(|u, _| home.contains(u));
        self.owed_turns.lock().unwrap().retain(|u, _| home.contains(u));
    }

    /// The home relays owed my record of `fp` ([`KEY_OWED`]); none for
    /// another record.
    async fn owed(&self, fp: &str) -> Vec<String> {
        let Ok(Some(v)) = settings::get(&self.store, KEY_OWED).await else { return Vec::new() };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&v) else { return Vec::new() };
        if v["fp"] != fp {
            return Vec::new();
        }
        v["relays"].as_array().map(|a| a.iter().filter_map(|u| u.as_str().map(str::to_string)).collect()).unwrap_or_default()
    }

    /// From now on `relays` are owed my record of `fp`; none: the mark goes.
    async fn set_owed(&self, fp: &str, relays: &[String]) {
        let done = if relays.is_empty() {
            settings::delete(&self.store, KEY_OWED).await
        } else {
            settings::set(&self.store, KEY_OWED, &serde_json::json!({ "fp": fp, "relays": relays }).to_string()).await
        };
        if let Err(e) = done {
            eprintln!("messenger pq: the home relays owed the key record not kept: {e}");
        }
    }

    /// The home relays counted out of the answer whose turn came, and
    /// those owed my record ([`KEY_OWED`]), asked together, one question
    /// to them all (the fifth re-review of the branch, 7): one that
    /// answers counts again, and when it lacks my record it is written to
    /// it. One that does not waits twice as long, up to
    /// [`OWN_ASK_GAP_MAX`]. Only connected ones are asked: one out of reach
    /// keeps its gap and is asked the moment it is connected again, at the
    /// next look of the loop (the fourth re-review of the branch, F3 and
    /// F8). `now_connected`: every connected one, whatever its turn — what
    /// a decision of the person asks first ([`crate::pqaccount`]). A relay
    /// that may not be written to, or that refused the record outright
    /// [`PARTIAL_REFUSALS`] times, is owed nothing: it leaves the debt here
    /// (the fifth re-review, 1; the sixth, 2). One the person turned off
    /// stays in it: turned on again, it is asked and gets the record (the
    /// seventh re-review, 2.2).
    pub(crate) async fn ask_counted_out(&self, keys: &Keys, me: &PubKey, now_connected: bool) {
        let pool = self.relays.pool().await;
        self.forget_gone(&pool).await;
        let now = std::time::Instant::now();
        let mine = self.mine().await.ok().flatten();
        let home = crate::scopes::of_server(None);
        let writable = pool.writable_names_in(&home).await;
        let (members, connected) = (pool.names_in(&home).await, pool.connected_names_in(&home).await);
        let owed = match &mine {
            Some(m) => {
                let fp = m.fingerprint();
                let all = self.owed(&fp).await;
                let owed: Vec<String> =
                    all.iter().filter(|u| (writable.contains(u) || !members.contains(u)) && !self.refuses(&fp, u)).cloned().collect();
                if owed.len() != all.len() {
                    self.set_owed(&fp, &owed).await;
                }
                owed
            }
            None => Vec::new(),
        };
        let mut due = Vec::new();
        {
            let mut standings = self.standings.lock().unwrap();
            for (url, s) in standings.iter_mut().filter(|(_, s)| s.out) {
                if !connected.contains(url) {
                    s.down = true;
                } else if now_connected || s.down || s.next <= now {
                    due.push(url.clone());
                }
            }
            let mut turns = self.owed_turns.lock().unwrap();
            for url in owed.iter().filter(|u| members.contains(u) && !standings.get(*u).is_some_and(|s| s.out)) {
                let turn = turns.entry(url.clone()).or_insert((now, Duration::ZERO, false));
                if !connected.contains(url) {
                    turn.2 = true;
                } else if now_connected || turn.2 || turn.0 <= now {
                    due.push(url.clone());
                }
            }
        }
        if !due.is_empty() {
            self.ask_these(keys, me, &pool, &due, mine.as_ref(), &owed, &writable).await;
        }
    }

    /// [`Self::ask_counted_out`] for the home relays `due`: one question.
    #[allow(clippy::too_many_arguments)]
    async fn ask_these(&self, keys: &Keys, me: &PubKey, pool: &messenger_transport::RelayPool, due: &[String], mine: Option<&Mine>, owed: &[String], writable: &[String]) {
        let home = crate::scopes::of_server(None);
        self.questions.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut a = match pool.fetch_answered_by(&filters::pq_key_of(me), &home, FETCH_PATIENCE, messenger_transport::Pick::Only(due)).await {
            Ok(a) => a,
            // Not connected after all: no question was put, the gaps stay.
            Err(_) => {
                for url in due {
                    self.out_of_reach(url);
                }
                return;
            }
        };
        let events = self.apply_found(me, std::mem::take(&mut a.found), me).await.unwrap_or_default();
        let mut lacking = Vec::new();
        for url in due {
            let is_owed = owed.contains(url);
            if a.silent.contains(url) {
                self.later(url);
                continue;
            }
            if !a.answered.contains(url) {
                self.out_of_reach(url);
                continue;
            }
            if self.standings.lock().unwrap().remove(url).is_some_and(|s| s.out) {
                eprintln!("messenger pq: the home relay {url} answered about the key record again");
            }
            let Some(mine) = mine else {
                if is_owed {
                    self.later(url);
                }
                continue;
            };
            // It holds my record (its newest is mine) or a newer
            // generation: nothing is owed it, whatever the state of this
            // device (the fourth re-review of the branch, F1; the rule of
            // the daily check, [`holds`]).
            if holds(&events, &a.by, url, mine) {
                if is_owed {
                    self.paid(&mine.fingerprint(), url).await;
                }
                continue;
            }
            lacking.push(url.clone());
        }
        let Some(mine) = mine.filter(|_| !lacking.is_empty()) else { return };
        // Written only where the account's record is mine and the relay
        // lacks it: a newer one there went through the ratchet above. With
        // my record still to be published (`Unpublished`), only to a relay
        // owed it: one that was counted out when the record went to those
        // that answered, whether they took it or refused it every time
        // (the fifth re-review, 2) — the answer it went on was whole but
        // for the relays counted out.
        let state = self.state(me).await;
        let to: Vec<String> = lacking
            .iter()
            .filter(|u| writable.contains(u))
            .filter(|u| matches!(state, Ok(PqState::Ready)) || (matches!(state, Ok(PqState::Unpublished)) && owed.contains(u)))
            .cloned()
            .collect();
        for url in lacking.iter().filter(|u| owed.contains(u) && !to.contains(u)) {
            self.later(url);
        }
        if to.is_empty() {
            return;
        }
        let row = pq_keys::get(&self.store, me.as_hex()).await.ok().flatten();
        let ack = match self.record_event(keys, mine, row.as_ref(), &events).await {
            Ok(Some(event)) => match pool.publish_only(&home, &event, &to).await {
                Ok(ack) => Some(ack),
                Err(e) => {
                    eprintln!("messenger pq: the key record not written to the home relays that answered again: {e}");
                    None
                }
            },
            // The secret was replaced meanwhile: nothing to write.
            Ok(None) => return,
            Err(e) => {
                eprintln!("messenger pq: the key record not made: {e}");
                None
            }
        };
        let took: Vec<String> = ack.iter().flat_map(|a| a.accepted_by.iter()).map(|u| messenger_transport::relay_name(u.as_str())).collect();
        let done = match &ack {
            Some(ack) => self.count_refusals(&mine.fingerprint(), ack).await,
            None => Vec::new(),
        };
        for url in &to {
            if !took.contains(url) {
                eprintln!("messenger pq: the key record refused by the home relay {url}");
            }
            if !owed.contains(url) || done.contains(url) {
                continue;
            }
            if took.contains(url) {
                self.paid(&mine.fingerprint(), url).await;
            } else {
                self.later(url);
            }
        }
    }

    /// Whether the home relay `url` refused my record of `fp` outright
    /// [`PARTIAL_REFUSALS`] times in this session.
    fn refuses(&self, fp: &str, url: &str) -> bool {
        self.refusals.lock().unwrap().get(&(fp.to_string(), url.to_string())).is_some_and(|n| *n >= PARTIAL_REFUSALS)
    }

    /// The outright refusals in `ack` of my record of `fp` counted, relay
    /// by relay; one that reaches [`PARTIAL_REFUSALS`] now leaves the
    /// debt, which the log says once (a relay that refuses the kind by
    /// policy would be asked and written every 15 minutes for good; one
    /// only silent stays owed). Those that left.
    async fn count_refusals(&self, fp: &str, ack: &messenger_core::traits::Ack) -> Vec<String> {
        let mut done = Vec::new();
        {
            let mut refusals = self.refusals.lock().unwrap();
            for (u, why) in &ack.rejected_by {
                if !refuses_outright(why) {
                    continue;
                }
                let url = messenger_transport::relay_name(u.as_str());
                let n = refusals.entry((fp.to_string(), url.clone())).or_insert(0);
                *n += 1;
                if *n == PARTIAL_REFUSALS {
                    eprintln!("messenger pq: the home relay {url} refused the key record {n} times ({why}); not owed it any more in this session");
                    done.push(url);
                }
            }
        }
        if !done.is_empty() {
            let rest: Vec<String> = self.owed(fp).await.into_iter().filter(|u| !done.contains(u)).collect();
            self.set_owed(fp, &rest).await;
            let mut turns = self.owed_turns.lock().unwrap();
            for u in &done {
                turns.remove(u);
            }
        }
        done
    }

    /// The home relay `url` holds my record of `fp` now: owed it no more.
    async fn paid(&self, fp: &str, url: &str) {
        let rest: Vec<String> = self.owed(fp).await.into_iter().filter(|u| u != url).collect();
        self.set_owed(fp, &rest).await;
        self.owed_turns.lock().unwrap().remove(url);
    }

    /// The home relay `url`, counted out or owed my record, is asked again
    /// twice as long after the last time, up to [`OWN_ASK_GAP_MAX`].
    fn later(&self, url: &str) {
        let (first, max, _) = *self.gaps.lock().unwrap();
        let now = std::time::Instant::now();
        if let Some(s) = self.standings.lock().unwrap().get_mut(url).filter(|s| s.out) {
            s.gap = (s.gap * 2).min(max);
            s.next = now + s.gap;
            s.down = false;
            return;
        }
        let mut turns = self.owed_turns.lock().unwrap();
        let gap = turns.get(url).map_or(first, |(_, gap, _)| if gap.is_zero() { first } else { (*gap * 2).min(max) });
        turns.insert(url.to_string(), (now + gap, gap, false));
    }

    /// The home relay `url` was out of reach when its turn came: asked
    /// once it is connected, its gap as it was.
    fn out_of_reach(&self, url: &str) {
        if let Some(s) = self.standings.lock().unwrap().get_mut(url) {
            s.down = true;
            return;
        }
        if let Some(turn) = self.owed_turns.lock().unwrap().get_mut(url) {
            turn.2 = true;
        }
    }

    /// The tally of one question about key records to the relays of a
    /// group's scope `scope` ([`tally`], the rule of the home relays):
    /// whether the answer is whole once those counted out are left aside
    /// (the fourth re-review of the branch, F2).
    pub(crate) fn tally_of(&self, scope: &str, a: &messenger_transport::Answered) -> bool {
        let (first, _, out_after) = *self.gaps.lock().unwrap();
        let mut all = self.scope_standings.lock().unwrap();
        let standings = all.entry(scope.to_string()).or_default();
        for url in tally(standings, a, first, out_after) {
            eprintln!("messenger groups: the relay {url} left {OUT_MISSES} questions for key records without an answer; counted out of the answers of its group for this session");
        }
        whole_by(standings, a)
    }

    /// Whether `pubkey` has a key record, after a real answer of the home
    /// relays (the share of a Recovery Key, internal/cloud-recovery.md
    /// 8.7): a key held is the answer for good, and a record one question
    /// to the home relays brings (bounded by [`FETCH_PATIENCE`]) goes
    /// through the ratchet first. «No record» stands on the rule of the
    /// home relays for my own record ([`Self::ask_home`], `RELAY_SILENT` of
    /// a decision of the person): every enabled home relay answered the
    /// question to its end — none silent, still to connect or out of
    /// reach, counted out or not; a live subscription's «none» is not
    /// enough either. Short of it, and with no relay connected or in
    /// silent mode: a transport error, never «no record» — the share is
    /// then `trustee_key_unknown`, and nothing leaves.
    pub(crate) async fn record_of(&self, pubkey: &PubKey, me: &PubKey) -> Result<bool> {
        let held = |row: Option<PqKeyRow>| row.as_ref().map(messenger_dm::pq::key_of_row).transpose().map(|k| k.is_some());
        if held(pq_keys::get(&self.store, pubkey.as_hex()).await?)? {
            return Ok(true);
        }
        let pool = self.relays.pool().await;
        let home = crate::scopes::of_server(None);
        self.questions.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut a = pool
            .fetch_answered_by(&filters::pq_key_of(pubkey), &home, FETCH_PATIENCE, messenger_transport::Pick::All)
            .await?;
        self.apply_found(pubkey, std::mem::take(&mut a.found), me).await?;
        if held(pq_keys::get(&self.store, pubkey.as_hex()).await?)? {
            return Ok(true);
        }
        let enabled = self.relays.enabled_of(None).await?;
        let answered: Vec<String> = a.answered.iter().map(|u| messenger_transport::relay_name(u)).collect();
        let missing: Vec<String> = enabled
            .iter()
            .map(|row| messenger_transport::relay_name(&row.url))
            .filter(|u| !answered.contains(u))
            .collect();
        if enabled.is_empty() || !missing.is_empty() {
            return Err(MessengerError::Transport(format!(
                "the home relays {} did not answer about the key record of {}",
                missing.join(", "),
                pubkey.as_hex()
            )));
        }
        Ok(false)
    }

    /// The state of this device for the account `me`.
    pub(crate) async fn state(&self, me: &PubKey) -> Result<PqState> {
        let mine = self.mine().await?;
        let row = pq_keys::get(&self.store, me.as_hex()).await?;
        Ok(state_of(mine.as_ref(), row.as_ref()))
    }

    /// Whether this device is `Ready` with the secret whose key is named
    /// by `mark` (`crate::pqaccount::key_mark`): the state and the key
    /// from one read of the secret.
    pub(crate) async fn settled_as(&self, me: &PubKey, mark: &str) -> Result<bool> {
        let mine = self.mine().await?;
        let row = pq_keys::get(&self.store, me.as_hex()).await?;
        let this = mine
            .as_ref()
            .is_some_and(|m| crate::pqaccount::key_mark_of(&m.key) == mark);
        Ok(this && state_of(mine.as_ref(), row.as_ref()) == PqState::Ready)
    }

    /// The key to seal to `pubkey` with, from what this device holds: for
    /// me, the key of my account ([`Self::own_key`]); for anybody else,
    /// the key kept.
    pub(crate) async fn key_of(&self, pubkey: &PubKey, me: &PubKey) -> Result<Option<(KemPublicKey, u32)>> {
        if pubkey == me {
            return self.own_key(me).await;
        }
        Ok(pq_keys::get(&self.store, pubkey.as_hex()).await?.as_ref().and_then(key_of_row))
    }

    /// The key held of `whom`, as the builders of wraps read it
    /// ([`Directory`]) and with nothing asked: of my account
    /// ([`Self::own_key`]) or the one kept. A row that does not read is an
    /// error, not «no key» (`messenger_dm::pq::key_of_row`). For the
    /// envelopes of group keys, which must answer as the wraps do
    /// (`crate::groups::GroupPqBridge`).
    pub(crate) async fn held(&self, whom: &PubKey, me: &PubKey) -> Result<Option<KemPublicKey>> {
        if whom == me {
            return Ok(self.own_key(me).await?.map(|(key, _)| key));
        }
        pq_keys::get(&self.store, whom.as_hex()).await?.as_ref().map(messenger_dm::pq::key_of_row).transpose()
    }

    /// Of `who`, those whose key was not asked on demand within
    /// [`ASK_GAP_SECS`], marked as asked now: a lookup of many keys in one
    /// filter (the holders of a group key) shares the throttle of the
    /// lookups of one key, so neither asks again what the other just did.
    pub(crate) fn asked_now(&self, who: &[PubKey], server: Option<&str>) -> Vec<PubKey> {
        let at = now();
        let mut asked = self.asked.lock().unwrap();
        let due: Vec<PubKey> = who.iter().filter(|p| asked.get(&Self::lookup_slot(p, server)).is_none_or(|t| !lately(*t, at, ASK_GAP_SECS))).cloned().collect();
        for p in &due {
            asked.insert(Self::lookup_slot(p, server), at);
        }
        due
    }

    /// `who` marked as asked now, whenever they were asked before (a look
    /// made whatever the throttle says, `GroupPq::ensure_now`).
    pub(crate) fn mark_asked(&self, who: &[PubKey], server: Option<&str>) {
        let at = now();
        let mut asked = self.asked.lock().unwrap();
        for p in who {
            asked.insert(Self::lookup_slot(p, server), at);
        }
    }

    /// The mark of [`Self::asked_now`] taken back: nothing was asked (no
    /// relay, silent mode), the next call asks.
    pub(crate) fn not_asked(&self, who: &[PubKey], server: Option<&str>) {
        let mut asked = self.asked.lock().unwrap();
        for p in who {
            asked.remove(&Self::lookup_slot(p, server));
        }
    }

    /// What names the lookups of one key: its hex, with the server asked.
    fn lookup_slot(pubkey: &PubKey, server: Option<&str>) -> String {
        match server {
            Some(id) => format!("{}@{id}", pubkey.as_hex()),
            None => pubkey.as_hex().to_string(),
        }
    }

    /// [`Self::ensure`] behind the caller, who goes on with what is held:
    /// nothing is started while a lookup of the key runs or when it was
    /// asked within [`ASK_GAP_SECS`].
    pub(crate) fn ensure_behind(self: &Arc<Self>, pubkey: &PubKey, server: Option<&str>, me: &PubKey) {
        let slot = Self::lookup_slot(pubkey, server);
        if self.asked.lock().unwrap().get(&slot).is_some_and(|t| lately(*t, now(), ASK_GAP_SECS)) {
            return;
        }
        if self.lookups.lock().unwrap().get(&slot).is_some_and(|l| l.try_lock().is_err()) {
            return;
        }
        let (pq, pubkey, server, me) = (self.clone(), pubkey.clone(), server.map(str::to_string), me.clone());
        tokio::spawn(async move {
            let _ = pq.ensure(&pubkey, server.as_deref(), &me).await;
        });
    }

    /// One record of `author` through the ratchet: what the page is to be
    /// told, if anything. A content that is no key record is dropped
    /// without a word, as is one of a key that does not read.
    pub(crate) async fn apply_record(&self, author: &PubKey, id: &str, created_at: i64, content: &str, me: &PubKey) -> Result<Option<UiEvent>> {
        let Ok(record) = KeyRecord::parse(content) else {
            if author == me {
                // A record of my account that does not read is still one:
                // «seen», never «none» (the second re-review of the
                // branch, 4).
                *self.own_answered.lock().unwrap() = Some(me.clone());
                self.set_fact(me, OwnFact::Seen).await;
            }
            return Ok(None);
        };
        let at = now();
        if author == me {
            self.told_from_here(me).await;
        }
        let outcome = {
            let _one = self.apply_one.lock().await;
            pq_keys::apply(&self.store, author.as_hex(), record.generation, record.kem.as_bytes(), id, created_at, at).await?
        };
        match outcome {
            Ratchet::Conflict => eprintln!(
                "messenger pq: a key record of {} under generation {} with another key than the one kept, which outranks it: refused",
                author.short(),
                record.generation
            ),
            Ratchet::Outranked { quiet } => eprintln!(
                "messenger pq: a key record of {} under generation {} with a key that outranks the one kept: it stands now{}",
                author.short(),
                record.generation,
                if quiet { "" } else { ", told as a change of the key" }
            ),
            _ => {}
        }
        if author == me {
            // A relay brought a record of my own account. The loop and the
            // form are woken only when it changed what this device keeps: a
            // record the loop fetched itself, as it was, wakes nothing (the
            // second re-review of the branch, 3).
            *self.own_answered.lock().unwrap() = Some(me.clone());
            self.set_fact(me, OwnFact::Seen).await;
            let mut wake = matches!(outcome, Ratchet::Stored | Ratchet::Changed { .. } | Ratchet::Outranked { .. });
            // A record of another key under the generation of my secret,
            // which mine outranks: another device made a secret at the
            // same moment and its record is on a relay. Mine is written
            // over it now, not at the check of the day ([`Self::step`],
            // which bounds how often a session does so).
            if let Ok(Some(mine)) = self.mine().await {
                let other = record.generation == mine.generation && record.kem != mine.key;
                if other && pq_keys::outranks(mine.key.as_bytes(), record.kem.as_bytes()) {
                    self.contested.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    wake = true;
                }
            }
            if wake {
                self.own_changed.notify_one();
                self.ring.notify_one();
            }
            return Ok(None);
        }
        Ok(match outcome {
            // The first key of the person: no line in the chat, but the
            // mark of the chat, the way and the safety code read otherwise
            // now (№5 of the review of 2026-12-12).
            Ratchet::Stored => Some(peer_key_told(author, true)),
            Ratchet::Changed { from } => Some(UiEvent {
                name: UI_EVENT_PQ_KEY_CHANGED.into(),
                payload: serde_json::json!({ "pubkey": author.as_hex(), "from_gen": from, "to_gen": record.generation, "at": at }),
            }),
            // Another key under the same generation took the place of the
            // one kept long after it was first seen: a change of the key
            // like any other, `from_gen` and `to_gen` the same.
            Ratchet::Outranked { quiet: false } => Some(UiEvent {
                name: UI_EVENT_PQ_KEY_CHANGED.into(),
                payload: serde_json::json!({ "pubkey": author.as_hex(), "from_gen": record.generation, "to_gen": record.generation, "at": at }),
            }),
            // Quiet: no line in the chat, but the safety code of the pair is
            // of the key that stands now, and a check made in those minutes
            // is no longer the code of now; the page reads the person again
            // (internal/pq-plan.md 7а, the review in two lenses, 3).
            Ratchet::Outranked { quiet: true } => Some(crate::pqsafety::verified_told(author)),
            _ => None,
        })
    }

    /// [`Self::ask_home`] for whoever is about to publish my record: an
    /// answer that is not whole is no answer, and the next question waits
    /// its growing gap like any unanswered one (the second re-review of
    /// the branch, 3), as does one nobody answered.
    async fn fetch_own_told(&self, me: &PubKey) -> Result<Home> {
        if self.unanswered_lately(me) {
            return Err(MessengerError::Transport("no relay answered about the key record of this account a moment ago".into()));
        }
        let since = self.questions.load(std::sync::atomic::Ordering::SeqCst);
        let home = self.ask_home(me).await?;
        if !home.whole {
            self.unanswered(me, Some(since));
        }
        Ok(home)
    }

    /// The records of `pubkey` among `found` (what a relay answered),
    /// applied oldest first; the events.
    pub(crate) async fn apply_found(&self, pubkey: &PubKey, found: Vec<serde_json::Value>, me: &PubKey) -> Result<Vec<Event>> {
        let mut events: Vec<Event> = found
            .into_iter()
            .filter_map(|json| serde_json::from_value::<Event>(json).ok())
            .filter(|e| e.kind.as_u16() == KIND_PQ_KEY && e.pubkey.to_hex() == pubkey.as_hex())
            .collect();
        events.sort_by_key(|e| e.created_at);
        for e in &events {
            if let Some(ev) = self.apply_record(pubkey, &e.id.to_hex(), e.created_at.as_secs() as i64, &e.content, me).await? {
                let _ = self.ui.send(ev);
            }
        }
        Ok(events)
    }

    /// [`Self::apply_found`] for every account of `who` at once: what a
    /// question about many brought is read once, whoever it is of.
    async fn apply_found_of(&self, who: &[PubKey], found: Vec<serde_json::Value>, me: &PubKey) -> Result<()> {
        if let [one] = who {
            return self.apply_found(one, found, me).await.map(|_| ());
        }
        let mut events: Vec<Event> = found.into_iter().filter_map(|json| serde_json::from_value::<Event>(json).ok()).filter(|e| e.kind.as_u16() == KIND_PQ_KEY).collect();
        events.sort_by_key(|e| e.created_at);
        for e in &events {
            let Some(author) = PubKey::parse(&e.pubkey.to_hex()).filter(|a| who.contains(a)) else { continue };
            if let Some(ev) = self.apply_record(&author, &e.id.to_hex(), e.created_at.as_secs() as i64, &e.content, me).await? {
                let _ = self.ui.send(ev);
            }
        }
        Ok(())
    }

    /// One look at the relays of `server` (`None`: the home set) for the
    /// key records of `who`, the holders of a key of a group whose key
    /// this device does not hold (`crate::groups::GroupPqBridge`): the
    /// very question the wraps ask ([`Self::ask_word`], one for each
    /// [`filters::PQ_KEYS_AUTHORS_MAX`] of them), so what it brings is
    /// applied, a whole answer leaves the word «no record» about each of
    /// them still without a key, and anything short of a whole answer
    /// leaves no word and no mark: those of the part are asked again by
    /// the next look ([`Self::not_asked`]). Whether every part was
    /// answered whole.
    ///
    /// Without `now`, no question is put while one to the same relays
    /// went without a whole answer within [`NOTE_GAP`], as for a note
    /// ([`Self::meet_note`]): a row of operations waits for a silent
    /// relay once.
    pub(crate) async fn look(&self, who: &[PubKey], server: Option<&str>, me: &PubKey, now: bool) -> bool {
        if who.is_empty() {
            return true;
        }
        let gap = *self.note_gap.lock().unwrap();
        let lately = self.scope_unanswered.lock().unwrap().get(server.unwrap_or("")).is_some_and(|at| at.elapsed() < gap);
        if lately && !now {
            self.not_asked(who, server);
            return false;
        }
        let mut all = true;
        for chunk in who.chunks(filters::PQ_KEYS_AUTHORS_MAX) {
            let whole = match self.ask_word(chunk, server, me).await {
                Ok(whole) => whole,
                Err(e) => {
                    eprintln!("messenger pq: the key records of the holders of a group key were not looked for: {e}");
                    false
                }
            };
            if !whole {
                self.not_asked(chunk, server);
                all = false;
            }
        }
        all
    }

    /// The key of `pubkey`, asked of the relays of `server` (`None`: the
    /// home set) first when this device has none confirmed within
    /// [`FRESH_SECS`] and has not asked within [`ASK_GAP_SECS`]; one lookup
    /// of a key at a time. My own comes from my secret when it is here.
    pub(crate) async fn ensure(&self, pubkey: &PubKey, server: Option<&str>, me: &PubKey) -> Result<Option<(KemPublicKey, u32)>> {
        if pubkey == me {
            if let Ok(Some(mine)) = self.mine().await {
                return Ok(Some((mine.key, mine.generation)));
            }
        }
        let slot = Self::lookup_slot(pubkey, server);
        let lookup = self.lookups.lock().unwrap().entry(slot.clone()).or_default().clone();
        let _one = lookup.lock().await;
        let at = now();
        let row = pq_keys::get(&self.store, pubkey.as_hex()).await?;
        let fresh = row.as_ref().is_some_and(|r| lately(r.confirmed_at, at, FRESH_SECS));
        let asked = self.asked.lock().unwrap().get(&slot).is_some_and(|t| lately(*t, at, ASK_GAP_SECS));
        if fresh || asked {
            return Ok(row.as_ref().and_then(key_of_row));
        }
        // No question where the live subscription names this account
        // and the relays answered it: a record there is comes with it.
        // What is returned here may be a moment behind it, so nothing is
        // sealed by this answer ([`Self::meet`] is what a wrap goes by).
        if self.answered(pubkey, server).await {
            return Ok(row.as_ref().and_then(key_of_row));
        }
        // Nor while a question to the same relays went without a whole
        // answer within [`NOTE_GAP`], as a look for the holders of a
        // group key ([`Self::look`]) and a note ([`Self::meet_note`]):
        // since only a whole answer takes the hour, a row of calls — a
        // list of chats opened one after another — would otherwise wait
        // for a silent relay each.
        let gap = *self.note_gap.lock().unwrap();
        if self.scope_unanswered.lock().unwrap().get(server.unwrap_or("")).is_some_and(|told| told.elapsed() < gap) {
            return Ok(row.as_ref().and_then(key_of_row));
        }
        self.asked.lock().unwrap().insert(slot.clone(), at);
        // The mark stands for its hour only on a whole answer: a relay
        // that let the question run out said nothing, and the next call
        // asks again (row 138, round 7). Nothing asked at all (no relay,
        // silent mode) is no answer either.
        if !matches!(self.ask_word(std::slice::from_ref(pubkey), server, me).await, Ok(true)) {
            self.asked.lock().unwrap().remove(&slot);
        }
        Ok(pq_keys::get(&self.store, pubkey.as_hex()).await?.as_ref().and_then(key_of_row))
    }

    /// What this device knows of the key of its own account, for a wrap
    /// that carries words ([`OwnWord`]): the protection is on for every
    /// account, so «no key known» is «none» only on the word of the home
    /// relays ([`OwnFact::None`]) said in this session
    /// ([`Self::answered_now`]). The fact kept from a session before is
    /// no word: the account may have got its key on another device while
    /// this one was closed, and a device that went by the old «none»
    /// would write classically, without a bound, for as long as its
    /// relays keep silent (the re-check of round 2 of row 138). Never by
    /// the bound of the questions either ([`OwnFact::FellBack`], which
    /// serves the notes between my devices and the form of the device
    /// alone).
    pub(crate) async fn own_word(&self, me: &PubKey) -> Result<OwnWord> {
        if self.own_key(me).await?.is_some() {
            return Ok(OwnWord::Key);
        }
        Ok(match self.own_fact(me).await {
            OwnFact::None if self.answered_now(me) => OwnWord::NoRecord,
            OwnFact::None | OwnFact::Unknown | OwnFact::Seen | OwnFact::FellBack => OwnWord::Unknown,
        })
    }

    /// The first meeting with `pubkey` on a device of an account that has
    /// the protection (decision D4 as rewritten 2026-12-07; row 138 of
    /// §11 of internal/pq-plan.md): what a message of a person goes by
    /// when no key of its receiver is held. Silence is not «no record».
    ///
    /// - A key held is the answer ([`Met::Key`]), asking nobody.
    /// - «No record» said to a question of this session within
    ///   [`ASK_GAP_SECS`] stands. Nothing but a whole answer to a
    ///   question renews it: the live subscription of key records is
    ///   never the word. What it brought is applied behind its end; the
    ///   pool keeps the end a relay once said across a link that fell
    ///   and came back, before the relay sent anything again; and a word
    ///   it renewed would stand all session with no question behind it
    ///   (a contact that got its key while this device slept was written
    ///   to under NIP-44; row 138, rounds 4 and 5).
    /// - Else one question to the relays of `server` (`None`: the home
    ///   set), bounded by [`FETCH_PATIENCE`], one at a time for a key
    ///   ([`Self::ask_word`]). A record any relay brings goes through the
    ///   ratchet and is the answer. «None» is an answer only when the
    ///   question was whole by the rule of the home relays ([`tally`]):
    ///   some relay answered to its end, none is still at its first try,
    ///   and every one that did not answer is counted out for the
    ///   session. The home relays are judged by the very standings the
    ///   questions about my own record keep: one counted out there is
    ///   counted out here, and is not waited for.
    /// - Short of that — relays silent or out of reach, none connected,
    ///   silent mode — there is no word: [`Met::Unknown`], and the message
    ///   does not leave (`messenger_dm::PEER_KEY_UNKNOWN`). A «none» older
    ///   than its hour is no word (row 138, round 6): the account may
    ///   have got its key since, and a silence now says nothing of it.
    ///   The one «none» that stands without a whole answer now is one
    ///   said within the hour that this session does not hold — kept by
    ///   the session before ([`KEY_NONE`], [`Self::none_known`]).
    pub(crate) async fn meet(&self, pubkey: &PubKey, server: Option<&str>, me: &PubKey) -> Result<Met> {
        let slot = Self::lookup_slot(pubkey, server);
        let lookup = self.lookups.lock().unwrap().entry(slot.clone()).or_default().clone();
        let _one = lookup.lock().await;
        if let Some(met) = self.met(pubkey, server, true).await? {
            return Ok(met);
        }
        self.ask_word(std::slice::from_ref(pubkey), server, me).await?;
        Ok(self.met(pubkey, server, false).await?.unwrap_or(Met::Unknown))
    }

    /// [`Self::meet`] for a note ([`Ask::Note`]): no question is put
    /// while one to the same relays went without a whole answer within
    /// [`NOTE_GAP`]; what is known answers then.
    pub(crate) async fn meet_note(&self, pubkey: &PubKey, server: Option<&str>, me: &PubKey) -> Result<Met> {
        let gap = *self.note_gap.lock().unwrap();
        let lately = self.scope_unanswered.lock().unwrap().get(server.unwrap_or("")).is_some_and(|at| at.elapsed() < gap);
        if lately {
            return Ok(self.met(pubkey, server, false).await?.unwrap_or(Met::Unknown));
        }
        self.meet(pubkey, server, me).await
    }

    /// The key of `pubkey` this device holds, as the wraps read it.
    async fn held_key(&self, pubkey: &PubKey) -> Result<Option<KemPublicKey>> {
        pq_keys::get(&self.store, pubkey.as_hex()).await?.as_ref().map(messenger_dm::pq::key_of_row).transpose()
    }

    /// What is known of `pubkey` without a question: its key, or the word
    /// that it has none, said within [`ASK_GAP_SECS`] — to a question of
    /// this session with `fresh` (before a question is put: a session
    /// asks for itself first), else to one of this session or of the
    /// one before ([`Self::none_known`]).
    async fn met(&self, pubkey: &PubKey, server: Option<&str>, fresh: bool) -> Result<Option<Met>> {
        if let Some(key) = self.held_key(pubkey).await? {
            return Ok(Some(Met::Key(Box::new(key))));
        }
        let none = if fresh {
            self.none.lock().unwrap().get(&Self::lookup_slot(pubkey, server)).is_some_and(|t| lately(*t, now(), ASK_GAP_SECS))
        } else {
            self.none_known(pubkey, server).await?
        };
        Ok(none.then_some(Met::NoRecord))
    }

    /// The relays of `server` said the account `pubkey` has no key
    /// record, to the end of a whole answer: kept for the session and
    /// across it ([`KEY_NONE`]). The first such word of the account ever
    /// is told to the page ([`UI_EVENT_PQ_PEER_KEY`], `key: false`): its
    /// block «Шифрование» said «not known yet» until now.
    async fn note_none(&self, pubkey: &PubKey, server: Option<&str>) -> Result<()> {
        let slot = Self::lookup_slot(pubkey, server);
        let first = !self.none_ever(pubkey).await?;
        let at = now();
        self.none.lock().unwrap().insert(slot.clone(), at);
        self.asked.lock().unwrap().insert(slot.clone(), at);
        settings::set(&self.store, &format!("{KEY_NONE}{slot}"), &at.to_string()).await?;
        if first {
            let _ = self.ui.send(peer_key_told(pubkey, false));
        }
        Ok(())
    }

    /// Whether the relays ever said that `pubkey` has no key record, of
    /// any server ([`KEY_NONE`] kept, however long ago): what the block
    /// «Шифрование» of the person goes by to say «no key» rather than «not
    /// known yet» (№5 of the review of 2026-12-12). Never what a wrap goes
    /// by: that is [`Self::none_known`], within its hour.
    pub(crate) async fn none_ever(&self, pubkey: &PubKey) -> Result<bool> {
        // `pq.none.<hex>` of the home set and `pq.none.<hex>@<server>`: a
        // hex key is of one length, so the prefix names this account alone.
        settings::any_under(&self.store, &format!("{KEY_NONE}{}", pubkey.as_hex())).await
    }

    /// One question to the relays of `server` (`None`: the home set) for
    /// the key records of `who`, bounded by [`FETCH_PATIENCE`]: what any
    /// relay brought goes through the ratchet, and when the answer was
    /// whole those of `who` without a key have the word «no record»
    /// ([`Self::note_none`]). Whether it was whole. The home relays are
    /// judged, and counted out, by the standings of the questions about my
    /// own record ([`Self::standings`]; one counted out there is not asked
    /// here), the relays of a server by their own ([`Self::tally_of`]).
    /// Nothing is asked without a relay of the scope or in silent mode:
    /// not whole.
    async fn ask_word(&self, who: &[PubKey], server: Option<&str>, me: &PubKey) -> Result<bool> {
        let pool = self.relays.pool().await;
        let scope = crate::scopes::of_server(server);
        // One account is asked as a lookup on demand always was (`limit 1`).
        let filter = match who {
            [one] => filters::pq_key_of(one),
            many => filters::pq_keys(many),
        };
        self.questions.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let asked = match server {
            None => {
                self.forget_gone(&pool).await;
                let out: Vec<String> = self.standings.lock().unwrap().iter().filter(|(_, s)| s.out).map(|(u, _)| u.clone()).collect();
                pool.fetch_answered_by(&filter, &scope, self.patience(), messenger_transport::Pick::Except(&out)).await
            }
            Some(_) => pool.fetch_answered_by(&filter, &scope, self.patience(), messenger_transport::Pick::All).await,
        };
        // Nothing was asked: no relay of the scope, or silent mode.
        let Ok(mut a) = asked else {
            let told = self.offline_answer();
            if told {
                for p in who {
                    if self.held_key(p).await?.is_none() {
                        self.note_none(p, server).await?;
                    }
                }
            }
            return Ok(told);
        };
        let found = std::mem::take(&mut a.found);
        let whole = match server {
            None => self.tally_home(&a),
            Some(id) => self.tally_of(id, &a),
        };
        self.apply_found_of(who, found, me).await?;
        {
            let mut unanswered = self.scope_unanswered.lock().unwrap();
            if whole {
                unanswered.remove(server.unwrap_or(""));
            } else {
                unanswered.insert(server.unwrap_or("").to_string(), std::time::Instant::now());
            }
        }
        if whole {
            for p in who {
                if self.held_key(p).await?.is_none() {
                    self.note_none(p, server).await?;
                }
            }
        }
        Ok(whole)
    }

    /// [`tally`] of the home relays for a question about somebody's
    /// record, in the standings the questions about my own keep
    /// ([`Self::ask_home`]): a relay is silent for both or for neither.
    /// Whether the answer was whole.
    fn tally_home(&self, a: &messenger_transport::Answered) -> bool {
        let (first, _, out_after) = *self.gaps.lock().unwrap();
        let mut standings = self.standings.lock().unwrap();
        for url in tally(&mut standings, a, first, out_after) {
            eprintln!("messenger pq: the home relay {url} left {OUT_MISSES} questions about key records without an answer; counted out for this session");
        }
        whole_by(&standings, a)
    }

    /// Whether the relays said that `pubkey` has no key record on `server`
    /// (`None`: the home set) lately enough to go by: to a whole answer
    /// within [`ASK_GAP_SECS`], in this session or as kept by the one
    /// before ([`KEY_NONE`]). What `messenger_dm::PqDirectory::no_record`
    /// answers of a peer, so what every wrap that goes by the word reads:
    /// a message, a note with words, a note of a channel
    /// (`pq_seal_key_by_word`), the word a refused wrap waits for
    /// ([`Self::word_known`]).
    ///
    /// Past its hour a «none» is no word (row 138 of §11 of
    /// internal/pq-plan.md, round 6): it stood for a day when the relays
    /// could not be asked, and a message went under NIP-44 to a peer who
    /// had got a key since, because the relays were silent — the very
    /// thing the rule forbids. Then only a whole answer to a question
    /// put now says «none» ([`Self::ask_word`]).
    pub(crate) async fn none_known(&self, pubkey: &PubKey, server: Option<&str>) -> Result<bool> {
        let slot = Self::lookup_slot(pubkey, server);
        let at = now();
        // A date ahead of the clock is no word of anything, in memory as
        // on disk ([`lately`]).
        if self.none.lock().unwrap().get(&slot).is_some_and(|t| lately(*t, at, ASK_GAP_SECS)) {
            return Ok(true);
        }
        let kept = settings::get(&self.store, &format!("{KEY_NONE}{slot}")).await?.and_then(|v| v.parse::<i64>().ok());
        Ok(kept.is_some_and(|t| lately(t, at, ASK_GAP_SECS)))
    }

    /// A wrap to `peer` was refused for want of the word of the relays —
    /// about the peer, or about my own account: the loop of the session
    /// asks behind from now on ([`Self::words_pass`]) and tells the page
    /// when the word came ([`UI_EVENT_PQ_PEER_WORD`]). At most
    /// [`WORDS_WANTED_MAX`] peers at once. Nothing is sent by itself: a
    /// queue of messages that go when the word comes would hang here.
    pub(crate) fn want_word(&self, peer: &PubKey, server: Option<&str>) {
        let slot = Self::lookup_slot(peer, server);
        let (first, _, _) = *self.word_gaps.lock().unwrap();
        let now = std::time::Instant::now();
        {
            let mut wanted = self.wanted.lock().unwrap();
            if wanted.contains_key(&slot) || wanted.len() >= WORDS_WANTED_MAX {
                return;
            }
            wanted.insert(slot, Wanted { peer: peer.clone(), server: server.map(str::to_string), since: now, next: now + first, gap: first });
        }
        self.ring.notify_one();
    }

    /// The word about `peer` as it is known now, for a wrap that carries
    /// words from a device of `me` whose own word is `own`: `Some(true)`
    /// — a key of the peer is held; `Some(false)` — it goes under NIP-44
    /// by the word of the relays that the peer has no record; `None` —
    /// not known yet, of the peer or of my own account. A wrap to myself
    /// goes by my own word alone.
    async fn word_known(&self, peer: &PubKey, server: Option<&str>, own: OwnWord, me: &PubKey) -> Result<Option<bool>> {
        if own == OwnWord::Unknown {
            return Ok(None);
        }
        if peer == me {
            return Ok(Some(own == OwnWord::Key));
        }
        if self.held_key(peer).await?.is_some() {
            return Ok(Some(true));
        }
        Ok(self.none_known(peer, server).await?.then_some(false))
    }

    /// The word about a wanted peer came: told to the page, and wanted no
    /// more.
    fn word_came(&self, slot: &str, w: &Wanted, key: bool) {
        if self.wanted.lock().unwrap().remove(slot).is_none() {
            return;
        }
        let mut payload = serde_json::json!({ "peer": w.peer.as_hex(), "key": key });
        if let Some(server) = &w.server {
            payload["server"] = serde_json::Value::String(server.clone());
        }
        let _ = self.ui.send(UiEvent { name: UI_EVENT_PQ_PEER_WORD.into(), payload });
    }

    /// One look of the loop at the peers the word is wanted about
    /// ([`Self::want_word`]). What became known by itself — a record a
    /// subscription brought, the answer about my own account — is told at
    /// once. For the rest, when their turn came, one question a scope for
    /// all of them together ([`Self::ask_word`]: a silent relay is waited
    /// for once a look, and counted out by the rule of the home relays as
    /// the questions go on), and those still unknown wait twice as long,
    /// up to [`WORD_GAP_SOON`] while the relay may yet be counted out and
    /// [`WORD_GAP_MAX`] after. While my own account is not known nothing
    /// is asked about a peer: the loop asks about the account itself.
    pub(crate) async fn words_pass(&self, me: &PubKey) -> Result<()> {
        let all: Vec<(String, Wanted)> = self.wanted.lock().unwrap().iter().map(|(s, w)| (s.clone(), w.clone())).collect();
        if all.is_empty() {
            return Ok(());
        }
        let own = self.own_word(me).await?;
        if own == OwnWord::Unknown {
            return Ok(());
        }
        let now = std::time::Instant::now();
        let mut due: HashMap<Option<String>, Vec<(String, Wanted)>> = HashMap::new();
        for (slot, w) in all {
            match self.word_known(&w.peer, w.server.as_deref(), own, me).await? {
                Some(key) => self.word_came(&slot, &w, key),
                None if w.next <= now => due.entry(w.server.clone()).or_default().push((slot, w)),
                None => {}
            }
        }
        let (_, soon, max) = *self.word_gaps.lock().unwrap();
        let (_, _, out_after) = *self.gaps.lock().unwrap();
        for (server, asked) in due {
            let who: Vec<PubKey> = asked.iter().map(|(_, w)| w.peer.clone()).collect();
            self.ask_word(&who, server.as_deref(), me).await?;
            for (slot, w) in asked {
                match self.word_known(&w.peer, server.as_deref(), own, me).await? {
                    Some(key) => self.word_came(&slot, &w, key),
                    None => {
                        if let Some(kept) = self.wanted.lock().unwrap().get_mut(&slot) {
                            let most = if kept.since.elapsed() < out_after + soon { soon } else { max };
                            kept.gap = (kept.gap * 2).min(most);
                            kept.next = std::time::Instant::now() + kept.gap;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// A record of my account is about to be applied before the loop of
    /// the session told any state: the state of before it is the one the
    /// page read, so what the record makes of it is told as a change (a
    /// device that turns the protection on by itself, opened beside one
    /// that has it, is told `needs_confirm` whichever came first, the
    /// record or the first look of its loop).
    async fn told_from_here(&self, me: &PubKey) {
        if self.told.lock().unwrap().is_some() {
            return;
        }
        if let Ok(before) = self.state(me).await {
            self.told.lock().unwrap().get_or_insert(before);
        }
    }

    /// The state, told to the page when it changed: the first one of the
    /// session is not told (the page reads `pq_state` when it opens),
    /// unless a record of the account came before it
    /// ([`Self::told_from_here`]).
    async fn tell_state(&self, state: PqState) -> bool {
        let changed = {
            let mut told = self.told.lock().unwrap();
            let changed = told.is_some_and(|was| was != state);
            *told = Some(state);
            changed
        };
        if changed {
            let _ = self.ui.send(UiEvent { name: UI_EVENT_PQ_STATE.into(), payload: serde_json::to_value(state).unwrap_or_default() });
        }
        changed
    }

    /// The secret of this device was replaced by another one under the
    /// same generation (a copy of the account brought the secret that
    /// stands): the page is told the state as it is now with `switched:
    /// true` beside it, whether or not the word of the state moved —
    /// `ready` before and after, or `unpublished` before and after, names
    /// two secrets, and a device that never passed through
    /// `needs_confirm` would otherwise show the one of before (its
    /// origin, its copies) until the page was opened again. The host that
    /// listens to `pq.state` looks at its copies as for any change.
    pub(crate) async fn tell_switched(&self, me: &PubKey) {
        let Ok(state) = self.state(me).await else { return };
        *self.told.lock().unwrap() = Some(state);
        let mut payload = serde_json::to_value(state).unwrap_or_default();
        payload["switched"] = true.into();
        let _ = self.ui.send(UiEvent { name: UI_EVENT_PQ_STATE.into(), payload });
    }

    /// Whether a record of `mine` was ever signed on this device
    /// ([`KEY_RECORD`]): a secret of which none was has been shown to
    /// nobody.
    pub(crate) async fn signed_mine(&self, mine: &Mine) -> Result<bool> {
        let kept: Option<serde_json::Value> = settings::get(&self.store, KEY_RECORD).await?.and_then(|v| serde_json::from_str(&v).ok());
        Ok(kept.is_some_and(|k| k["fp"].as_str() == Some(mine.fingerprint().as_str())))
    }

    /// The protection is not turned on by itself while the answer lives
    /// ([`enable::AutoHold`]).
    pub(crate) fn auto_hold(self: &Arc<Self>) -> enable::AutoHold {
        enable::AutoHold::of(self)
    }

    /// How many wraps of others wait for something that may yet open them
    /// ([`crate::MessengerRuntime::pq_pending`]). On a device that holds
    /// the secret of the account (`Ready`, `Unpublished`) the wraps tried
    /// with every key it holds wait for nothing and are left out: sealed to
    /// a key this account never had, or to one too old to be kept. On any
    /// other device (no secret, or one that is not the account's) every
    /// wrap kept counts, tried or not: the secret it waits for is the one
    /// a confirmation brings. `me`: `None` without an identity.
    pub(crate) async fn waiting(&self, me: Option<&PubKey>) -> Result<i64> {
        let settled = match me {
            Some(me) => matches!(self.state(me).await, Ok(PqState::Ready | PqState::Unpublished)),
            None => false,
        };
        let tag = if settled { self.slot.tag() } else { None };
        pq_pending::count(&self.store, tag.as_deref()).await
    }

    /// How many wraps wait, told to the page when the number changed: the
    /// first one of the runtime is not told (the page reads `pq_pending`).
    async fn tell_pending(&self, me: &PubKey) -> Result<()> {
        let count = self.waiting(Some(me)).await?;
        let changed = {
            let mut told = self.told_pending.lock().unwrap();
            let changed = told.is_some_and(|was| was != count);
            *told = Some(count);
            changed
        };
        if changed {
            let _ = self.ui.send(UiEvent { name: UI_EVENT_PQ_PENDING.into(), payload: serde_json::json!({ "count": count }) });
        }
        Ok(())
    }

    /// The wraps that wait go through the ingress again when the keys this
    /// device opens with are not the ones they were last tried with in
    /// this session: at its start, and after the secret came or changed
    /// (`pq_install`, `pq_create`, `pq_reset`), or an earlier one went.
    /// A try that left some unhandled is made again after a wait that
    /// grows to a bound ([`RETRY_BACKOFF`]). Then the number that still
    /// waits is told.
    pub(crate) async fn retry_pending(&self, ingress: &Ingress, me: &PubKey, round: &mut Round) -> Result<()> {
        // The term of a wrap that waits runs on a device without the
        // secret too: at the start of a session, then once an hour. The
        // term of an earlier secret runs with it (decision D21): one whose
        // thirty days are over leaves the store, and the keys this device
        // opens with are read again.
        //
        // Neither this nor the pass below stands in the way of the try: a
        // store that fails here is told and the wraps that wait are tried
        // all the same, or a device whose secret came would keep them
        // closed for as long as the failure lasts.
        // A sweep dated ahead of the clock (it jumped ahead, and back) is
        // no sweep: made again now ([`lately`]).
        if !lately(round.pruned_at, now(), PRUNE_GAP_SECS - 1) {
            match pq_pending::prune(&self.store, now()).await {
                // A wrap marked past its term by a clock since set right is
                // tried again (`pq_pending::untried` passed it while marked).
                Ok(swept) if swept.cleared > 0 => round.retried = None,
                Ok(_) => {}
                Err(e) => eprintln!("messenger pq: the wraps kept too long were not dropped, again in an hour: {e}"),
            }
            if self.identity.pq_prune_earlier().await.unwrap_or(false) {
                self.mine().await?;
            }
            round.pruned_at = now();
        }
        // What a build from before the hybrid wrap marked as seen without
        // reading it comes back to wait, once per account. A pass that
        // failed is told and made again later, after a wait that grows to
        // a bound (it goes on from where it was cut); what it moved before
        // it failed is not known, so the try below is made whatever was
        // tried before, as after a pass that moved some.
        if round.passes(std::time::Instant::now()) {
            match ingress.reclaim_seen().await {
                Ok(moved) => {
                    if moved > 0 {
                        eprintln!("messenger pq: {moved} hybrid gift wraps an earlier build kept as seen without reading them wait to be opened now");
                        round.retried = None;
                    }
                    round.passed(true, std::time::Instant::now());
                }
                Err(e) => {
                    eprintln!("messenger pq: the pass over the gift wraps an earlier build kept as seen failed and is made again later: {e}");
                    round.retried = None;
                    round.passed(false, std::time::Instant::now());
                }
            }
        }
        let tag = self.slot.tag();
        if round.tries(&tag, std::time::Instant::now()) {
            let done = ingress.retry_sealed().await?;
            if done.tried > 0 {
                eprintln!(
                    "messenger pq: {} gift wraps that waited were tried with the keys of this device, {} wait no more, {} were not handled and are tried again",
                    done.tried, done.done, done.failed
                );
            }
            if done.landed > 0 {
                let _ = self.ui.send(UiEvent { name: UI_EVENT_PQ_OPENED.into(), payload: serde_json::json!({ "count": done.landed }) });
            }
            round.tried(tag, done.failed, std::time::Instant::now());
        } else if tag.is_none() {
            // A device that lost its key tries again when one comes.
            round.tried(None, 0, std::time::Instant::now());
        }
        self.tell_pending(me).await
    }

    /// The record of `mine` to publish, never newer than it must be: the
    /// one this device signed for it, if no record the relays hold is newer;
    /// the same record as the one kept (its very id) when that is mine;
    /// else a new one, newer than every record of the account seen.
    ///
    /// `None`: `mine` is no longer the key of this device. The caller
    /// read it before it waited for the relays, and the secret was
    /// replaced meanwhile (a restore or a device link brought the one of
    /// the account, a reset): a record of a key that only opens what was
    /// sealed to it is never signed — every device and every peer would
    /// follow it. Read again here, under the lock a replacement holds
    /// ([`Self::signing`]); the next look of the loop goes by the key of
    /// now.
    async fn record_event(&self, keys: &Keys, mine: &Mine, row: Option<&PqKeyRow>, seen: &[Event]) -> Result<Option<WireEvent>> {
        #[cfg(test)]
        self.gates.pass("sign").await;
        let _signing = self.signing().await;
        if self.mine().await?.as_ref() != Some(mine) {
            eprintln!("messenger pq: the secret of this device changed while its key record was on its way; nothing was signed for the key of before");
            return Ok(None);
        }
        let fp = mine.fingerprint();
        let stored: Option<serde_json::Value> =
            settings::get(&self.store, KEY_RECORD).await?.and_then(|v| serde_json::from_str(&v).ok());
        let stored_at = stored.as_ref().and_then(|s| s["event"]["json"]["created_at"].as_i64());
        // The floor comes from the records that are not mine: one of mine
        // a relay holds is no reason to sign it again later (the sixth
        // re-review of the branch, 1).
        let mut floor = seen.iter().filter(|e| !is_mine(e, mine)).map(|e| e.created_at.as_secs() as i64 + 1).max().unwrap_or(0);
        if let Some(r) = row.filter(|r| r.generation < mine.generation || r.kem_key != mine.key.as_bytes()) {
            floor = floor.max(r.event_created_at + 1);
        }
        // Nor is one dated too long ago kept: signed again with today's
        // date (the seventh re-review of the branch, 3.6).
        let recent = now() - RESIGN_AFTER_SECS;
        if let Some(s) = stored.as_ref().filter(|s| s["fp"] == fp.as_str() && stored_at.is_some_and(|at| at >= floor && at > recent)) {
            if let Ok(event) = serde_json::from_value::<WireEvent>(s["event"].clone()) {
                return Ok(Some(event));
            }
        }
        let created_at = match row {
            Some(r) if r.generation == mine.generation && r.kem_key == mine.key.as_bytes() && r.event_created_at >= floor && r.event_created_at > recent => {
                r.event_created_at
            }
            _ => now().max(floor).max(stored_at.map_or(0, |at| at + 1)),
        };
        let content = KeyRecord { kem: mine.key.clone(), generation: mine.generation }.to_content();
        let event = EventBuilder::new(Kind::from(KIND_PQ_KEY), content)
            .custom_created_at(nostr::types::Timestamp::from_secs(u64::try_from(created_at).unwrap_or(0)))
            .finalize(keys)
            .map_err(|e| MessengerError::Crypto(e.to_string()))?;
        let event = WireEvent {
            id: EventId::parse(&event.id.to_hex()).ok_or_else(|| MessengerError::Crypto("bad event id".into()))?,
            json: serde_json::to_value(&event)?,
        };
        settings::set(&self.store, KEY_RECORD, &serde_json::json!({ "fp": fp, "event": event }).to_string()).await?;
        Ok(Some(event))
    }

    /// What a build before this one left queued for the home set
    /// ([`KEY_PUBLISHED`]), still on its way, is given up: the record went
    /// to the home relays relay by relay since. The mark goes.
    async fn give_up_queued(&self) -> Result<()> {
        let Some(value) = settings::get(&self.store, KEY_PUBLISHED).await? else { return Ok(()) };
        if let Some((_, local_id)) = value.rsplit_once('|') {
            if outbox_repo::get(&self.store, local_id).await?.is_some_and(|r| matches!(r.state.as_str(), "queued" | "failed" | "publishing")) {
                outbox_repo::mark_abandoned(&self.store, local_id, "replaced by the key record written relay by relay").await?;
            }
        }
        settings::delete(&self.store, KEY_PUBLISHED).await
    }

    /// Whether the check of the day of my record of `fp` is due
    /// ([`KEY_CHECKED`]): never made for it, or [`FRESH_SECS`] ago (or a
    /// date ahead of the clock by as much: the clock was set back).
    async fn check_due(&self, fp: &str) -> bool {
        let Ok(Some(v)) = settings::get(&self.store, KEY_CHECKED).await else { return true };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&v) else { return true };
        let at = now();
        v["fp"] != fp || v["at"].as_i64().is_none_or(|t| t <= at - FRESH_SECS || t > at + FRESH_SECS)
    }

    /// The home relays were asked of my record of `fp` now, and it was
    /// written where it lacked.
    async fn checked(&self, fp: &str) {
        if let Err(e) = settings::set(&self.store, KEY_CHECKED, &serde_json::json!({ "fp": fp, "at": now() }).to_string()).await {
            eprintln!("messenger pq: the check of the key record not marked: {e}");
        }
    }

    /// What the relays of the home set hold of my record, asked now; my
    /// record written to each of them that lacks it — none of my
    /// generation, or an older one, and no newer one is known. `false`
    /// when the relays could not be asked (none connected) or none of
    /// them answered: the loop asks again at a later tick.
    ///
    /// **No record is published without a real answer.** A record of
    /// kind 10390 is replaced by its date, not by its generation: a
    /// device that holds the secret of generation N and no record of the
    /// account (a secret taken offline from the twelve words or a backup)
    /// would, on relays that are connected and say nothing in time, sign
    /// its record now and put it over the account's record of N + 1 —
    /// the peers go on sealing to N + 1 and this device reads itself as
    /// ready. So silence is not «they hold none» here
    /// ([`Self::fetch_own_told`]); a newer record in the answer makes this
    /// device one to be confirmed, and nothing is published.
    ///
    /// Relay by relay: each that lacks it is written to and says whether
    /// it took it; one that did not — refused, or no answer in time — is
    /// owed it ([`KEY_OWED`]) and gets it later, as are those counted out
    /// (the seventh re-review of the branch, 4.2).
    ///
    /// `waits`: the device is `Unpublished` — its record has never been
    /// published, and waits for this. What it waits for of the home
    /// relays is told then as the turning on of an `Off` device tells
    /// it ([`Self::record_waits`]; round 6 of pq/enable, R6-4).
    async fn publish_home(
        &self,
        keys: &Keys,
        me: &PubKey,
        mine: &Mine,
        waits: bool,
    ) -> Result<bool> {
        let fp = mine.fingerprint();
        // A partial publication refused by every relay it went to waits a
        // gap of its own, and is given up after three refusals (the
        // fourth re-review of the branch, F5).
        if let Some((_, n, next, _)) = self.refused.lock().unwrap().as_ref().filter(|r| r.0 == fp) {
            if *n >= PARTIAL_REFUSALS {
                return Ok(true);
            }
            if *next > std::time::Instant::now() {
                return Ok(false);
            }
        }
        // Only on the whole answer of the home set: a fast relay without
        // the record and a slow one with a newer record is no ground to
        // sign one now (the review of the branch, F3). Tried again later.
        let row_before = self.unanswered_row(me);
        // Told only of a question that is put now: within the gap of one
        // that went without an answer the word of that one stands.
        let mut asks = false;
        if waits {
            let pool = self.relays.pool().await;
            if pool.is_silent() {
                self.record_rests(true);
            } else if !self.unanswered_lately(me) {
                asks = true;
                if pool.connected_in(&crate::scopes::of_server(None)).await == 0 {
                    self.record_waits(enable::Enabling::of(enable::WORD_UNREACHABLE));
                } else if self.auto.told_record().is_none() {
                    self.record_waits(enable::Enabling::of(enable::WORD_WAITING));
                }
            }
        }
        let Ok(mut home) = self.fetch_own_told(me).await else {
            if asks {
                self.record_waits(enable::Enabling::of(enable::WORD_UNREACHABLE));
            }
            return Ok(false);
        };
        let row = pq_keys::get(&self.store, me.as_hex()).await?;
        // A record that waits to be published waits for a home relay
        // that never answers no longer than the rule of the session
        // says, counted across the sessions too (`enable::KEY_HOME_MISSES`,
        // relay by relay; the second follow-up of round 4 of pq/enable,
        // and round 5, R5-1): a relay whose own count met the rule is
        // counted out for this session before the answer is judged. A
        // session of a phone ends before its own count gets there, and
        // the record of a secret this device made or was brought would
        // never be published. The check of a record already published
        // (`Ready`) counts nothing.
        if state_of(Some(mine), row.as_ref()) == PqState::Unpublished {
            self.home_missed(me, &mut home, &fp).await?;
            // Only relays at their first try are waited for: asked again
            // once that try has ended, and not a gap of the row later,
            // when a session of a phone is over (round 6, R6-1).
            if home.waits_for_a_try() {
                self.unanswered_for_a_try(me, row_before);
            }
        }
        if !home.whole {
            if state_of(Some(mine), row.as_ref()) == PqState::Unpublished {
                let relays: Vec<String> = home
                    .silent
                    .iter()
                    .filter(|u| !home.out.contains(u))
                    .cloned()
                    .collect();
                self.record_waits(match home.answered.is_empty() {
                    true => enable::Enabling::of(enable::WORD_UNREACHABLE),
                    false => enable::Enabling {
                        word: enable::WORD_SILENT,
                        relays,
                    },
                });
            }
            return Ok(false);
        }
        if state_of(Some(mine), row.as_ref()) == PqState::Unpublished {
            // The home relays answered: the record is written now, and
            // goes again by itself where it was not taken.
            self.record_waits(enable::Enabling::of(enable::WORD_WAITING));
        }
        match state_of(Some(mine), row.as_ref()) {
            PqState::NeedsConfirm { .. } | PqState::Off => return Ok(true),
            PqState::Ready | PqState::Unpublished => {}
        }
        // Judged: the relays that answered and can take it. Held where
        // each of them holds it ([`holds`]): a relay whose newest is an
        // older generation that a restored device signed later makes its
        // readers seal to that one, and gets mine again — signed after it
        // (the fifth re-review of the branch, 6). A relay that may not be
        // written to, or that refused it outright, is not judged, nor
        // written to: it would make a record signed and sent at every
        // check of the day (the sixth, 1; the seventh, 4.4).
        let pool = self.relays.pool().await;
        let scope = crate::scopes::of_server(None);
        let writable = pool.writable_names_in(&scope).await;
        let takes = |u: &&String| writable.contains(*u) && !self.refuses(&fp, u);
        let judged: Vec<String> = home.answered.iter().filter(takes).cloned().collect();
        let (held, lacking): (Vec<String>, Vec<String>) = judged.iter().cloned().partition(|u| holds(&home.events, &home.by, u, mine));
        // Those counted out are owed it: one that comes back gets it.
        let out: Vec<String> = home.out.iter().filter(takes).cloned().collect();
        if lacking.is_empty() && (!judged.is_empty() || out.is_empty()) {
            return Ok(true);
        }
        // The secret was replaced while the relays were asked: the next
        // look goes by the key of now.
        let Some(event) = self.record_event(keys, mine, row.as_ref(), &home.events).await? else { return Ok(false) };
        let owe = |owed: &mut Vec<String>, more: &[String]| {
            for url in more {
                if !owed.contains(url) {
                    owed.push(url.clone());
                }
            }
        };
        if lacking.is_empty() {
            // None of those that answered can take it, and some counted
            // out can: they are owed it, rather than «held by all» of
            // nobody (the seventh re-review, 2.1).
            let mut owed = self.owed(&fp).await;
            owe(&mut owed, &out);
            self.set_owed(&fp, &owed).await;
            return Ok(true);
        }
        let ack = match pool.publish_only(&scope, &event, &lacking).await {
            Ok(ack) => ack,
            Err(_) => {
                // Not sent (nobody connected now): asked again after the
                // gap, not at the next look (the third re-review, 3).
                self.unanswered(me, None);
                return Ok(false);
            }
        };
        let took: Vec<String> = ack.accepted_by.iter().map(|u| messenger_transport::relay_name(u.as_str())).collect();
        self.count_refusals(&fp, &ack).await;
        let mut owed: Vec<String> = self.owed(&fp).await;
        owe(&mut owed, &out);
        if took.is_empty() {
            let (first, max, _) = *self.gaps.lock().unwrap();
            let n = {
                let mut refused = self.refused.lock().unwrap();
                let (n, gap) = match refused.as_ref().filter(|r| r.0 == fp) {
                    Some((_, n, _, gap)) => (n + 1, (*gap * 2).min(max)),
                    None => (1, first),
                };
                *refused = Some((fp.clone(), n, std::time::Instant::now() + gap, gap));
                n
            };
            if n >= PARTIAL_REFUSALS {
                // Given up here; those that did not refuse it outright
                // stay owed it (the seventh re-review, 4.2).
                let rest: Vec<String> = lacking.iter().filter(|u| !self.refuses(&fp, u)).cloned().collect();
                owe(&mut owed, &rest);
                self.set_owed(&fp, &owed).await;
                eprintln!("messenger pq: the key record refused {n} times by the home relays that answered; not tried again in this session");
                return Ok(true);
            }
            self.set_owed(&fp, &owed).await;
            return Ok(false);
        }
        self.give_up_queued().await?;
        // Owed it from now on: those counted out, and those that answered
        // and did not take it; not those that hold it or took it (the
        // fourth re-review, F7), nor those that refuse it outright.
        owe(&mut owed, &lacking);
        owed.retain(|u| !took.contains(u) && !held.contains(u) && !self.refuses(&fp, u));
        self.set_owed(&fp, &owed).await;
        Ok(true)
    }

    /// The copy of my record on each private server not looked at in this
    /// session: queued again when the record changed, or when the last one
    /// was given up (refused, or out of time), which is told in the log.
    async fn copies(&self, keys: &Keys, mine: &Mine, round: &mut Round) -> Result<()> {
        let fp = mine.fingerprint();
        if round.servers_fp.as_deref() != Some(fp.as_str()) {
            round.servers_fp = Some(fp.clone());
            round.servers.clear();
        }
        for id in crate::scopes::private_servers(&self.store).await {
            if !round.servers.insert(id.clone()) {
                continue;
            }
            let key = crate::scopes::sub_id(KEY_PUBLISHED, Some(&id));
            if let Some((was, local_id)) = settings::get(&self.store, &key).await?.as_deref().and_then(|v| v.rsplit_once('|').map(|(a, b)| (a.to_string(), b.to_string()))) {
                if was == fp {
                    match outbox_repo::get(&self.store, &local_id).await? {
                        Some(r) if r.state == "abandoned" => {
                            eprintln!(
                                "messenger pq: the key record was given up on the private server {id}: {}; tried again once",
                                r.last_error.as_deref().unwrap_or("?")
                            );
                        }
                        _ => continue,
                    }
                }
            }
            let row = pq_keys::get(&self.store, keys.public_key().to_hex().as_str()).await?;
            let Some(event) = self.record_event(keys, mine, row.as_ref(), &[]).await? else { return Ok(()) };
            let local_id = self.outbox.enqueue_for(Outbound::PublishScoped { scope: crate::scopes::of_server(Some(&id)), event }, PUBLISH_TTL_SECS).await?;
            settings::set(&self.store, &key, &format!("{fp}|{local_id}")).await?;
            self.outbox.kick();
        }
        Ok(())
    }

    /// The home publication given up (refused, or out of time), told in the
    /// log once a session.
    async fn tell_given_up(&self, round: &mut Round) -> Result<()> {
        let Some(value) = settings::get(&self.store, KEY_PUBLISHED).await? else { return Ok(()) };
        let Some((_, local_id)) = value.rsplit_once('|') else { return Ok(()) };
        if round.logged.contains(local_id) {
            return Ok(());
        }
        if let Some(r) = outbox_repo::get(&self.store, local_id).await?.filter(|r| r.state == "abandoned") {
            round.logged.insert(local_id.to_string());
            eprintln!("messenger pq: the key record was given up by the relays: {}", r.last_error.as_deref().unwrap_or("?"));
        }
        Ok(())
    }

    /// One look: the state told, my record published where it is owed.
    pub(crate) async fn step(&self, keys: &Keys, me: &PubKey, round: &mut Round) -> Result<()> {
        let mine = self.mine().await?;
        let row = pq_keys::get(&self.store, me.as_hex()).await?;
        let state = state_of(mine.as_ref(), row.as_ref());
        self.tell_state(state).await;
        if matches!(state, PqState::Ready | PqState::NeedsConfirm { .. }) {
            // Published, or to be confirmed: nothing waits for the whole
            // answer of the home relays any more.
            self.home_count_over(me).await;
        }
        let Some(mine) = mine else { return Ok(()) };
        let fp = mine.fingerprint();
        // Published once a session on its fingerprint; then, a record the
        // relays may have lost: asked once a day, by a mark of its own
        // ([`KEY_CHECKED`]), and written again where they hold it no
        // more. Not answered: asked again as a question without an
        // answer is.
        // And at once when a relay brought a record of another key under
        // my generation that mine outranks ([`Self::apply_record`]): the
        // relays are to hold the one that stands. A sighting counts as
        // looked after when a publication that began after it is settled;
        // the question of that publication brings the other record once
        // more when a relay still holds it, so one pass more follows and
        // finds mine the newest. [`CONTEST_PASSES`] of them in a session
        // for one record: a relay that keeps the other one whatever is
        // written to it is left to the check of the day.
        let sighted = self.contested.load(std::sync::atomic::Ordering::SeqCst);
        if round.contest_fp.as_deref() != Some(fp.as_str()) {
            round.contest_fp = Some(fp.clone());
            round.contest_passes = 0;
            round.contest_unheld = false;
        }
        let contested = sighted != round.contest_seen && round.contest_passes < CONTEST_PASSES;
        if contested && !round.contest_unheld {
            // Two records signed within one second: the relay kept the
            // other and refused mine, which waits a gap for that
            // ([`Self::refused`]). The record written now is signed after
            // the other one, so that wait is let go — once a session for
            // a record, so that a relay that refuses whatever it is given
            // is still given up as before.
            round.contest_unheld = true;
            let mut refused = self.refused.lock().unwrap();
            if refused.as_ref().is_some_and(|r| r.0 == fp) {
                *refused = None;
            }
        }
        let due = match state {
            PqState::Unpublished => contested || round.home_done.as_deref() != Some(fp.as_str()),
            PqState::Ready => contested || self.check_due(&fp).await,
            _ => false,
        };
        let mut contest_done = false;
        let waits = state == PqState::Unpublished;
        if due && self.publish_home(keys, me, &mine, waits).await? {
            if contested {
                round.contest_passes += 1;
                contest_done = true;
            }
            round.contest_seen = sighted;
            if state == PqState::Unpublished {
                round.home_done = Some(fp.clone());
            }
            self.checked(&fp).await;
        }
        let state = self.state(me).await?;
        // What the publication waited for (round 6 of pq/enable, R6-4):
        // nothing once the state moved, and nothing once the record went
        // where it could in this session.
        if state != PqState::Unpublished {
            self.record_rests(false);
        } else if round.home_done.as_deref() == Some(fp.as_str()) {
            self.record_rests(true);
        }
        if !self.tell_state(state).await && contest_done {
            // The record of this device was written over another one of
            // its generation: the device that made that one may have put
            // its secret into a copy (the escrow of the twelve words)
            // meanwhile. The host is told the state as it is, and looks.
            let _ = self.ui.send(UiEvent { name: UI_EVENT_PQ_STATE.into(), payload: serde_json::to_value(state).unwrap_or_default() });
        }
        if state == PqState::Ready || (state == PqState::Unpublished && round.home_done.as_deref() == Some(fp.as_str())) {
            self.copies(keys, &mine, round).await?;
        }
        self.tell_given_up(round).await
    }
}

/// While a session runs: a look at every tick and whenever a record of
/// mine came. What fails is told once, and looked at again.
pub(crate) async fn pq_loop(pq: Arc<PqKeys>, keys: Keys, ingress: Arc<Ingress>) {
    let me = PubKey::parse(&keys.public_key().to_hex()).expect("valid pubkey");
    let mut round = Round::default();
    // What the automatic turning on told it waits for is of this loop.
    let _runs = enable::LoopRuns::of(&pq);
    loop {
        // The waiting wraps first: they need no relay.
        let looked = match pq.mine().await {
            Ok(_) => pq.retry_pending(&ingress, &me, &mut round).await,
            Err(e) => Err(e),
        };
        let stepped = pq.step(&keys, &me, &mut round).await;
        pq.ask_counted_out(&keys, &me, false).await;
        // The protection turns on by itself where the host said so, once
        // the relays said that the account has no record ([`enable`]).
        let before = pq.questions.load(std::sync::atomic::Ordering::SeqCst);
        let enabled = pq.enable_by_itself(&keys, &me).await;
        let put = pq.questions.load(std::sync::atomic::Ordering::SeqCst) != before;
        // A device that knows no key of its account learns what the relays
        // hold of it before a send has to wait for that (decision D23).
        // Asked in every session until a relay answers, also when the
        // fact of a session before lets the device be classical meanwhile.
        // Not in a look in which the turning on put the very question.
        let asks = matches!(pq.own_key(&me).await, Ok(None)) && !pq.answered_now(&me);
        if asks && !put {
            pq.ask_own(&me).await;
            pq.mind_the_bound(&me).await;
        }
        // The peers a wrap was refused for: asked about behind, and the
        // page told when the word of the relays came.
        let worded = pq.words_pass(&me).await;
        // Not put, no home relay connected yet: asked again the moment one
        // is, not at the next tick (the review of the branch, F5).
        let pool = pq.relays.pool().await;
        let home = crate::scopes::of_server(None);
        let for_a_relay = asks && !pq.answered_now(&me) && pool.connected_in(&home).await == 0;
        match looked.and(stepped).and(enabled).and(worded) {
            Ok(()) => round.last_error = None,
            Err(e) => {
                let text = e.to_string();
                if round.last_error.as_deref() != Some(text.as_str()) {
                    eprintln!("messenger pq: the key record not looked after: {text}");
                }
                round.last_error = Some(text);
            }
        }
        pq.looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // The turn of the automatic turning on, when it comes before the
        // next tick (one already past is left to the tick).
        let turn = pq.auto.due_at().filter(|at| *at > std::time::Instant::now()).map(tokio::time::Instant::from_std);
        tokio::select! {
            _ = pq.ring.notified() => {}
            _ = tokio::time::sleep(TICK) => {}
            _ = pool.until_connected_in(&home), if for_a_relay => {}
            _ = tokio::time::sleep_until(turn.unwrap_or_else(tokio::time::Instant::now)), if turn.is_some() => {}
        }
    }
}

/// A peer the word of the relays is wanted about ([`PqKeys::want_word`]).
#[derive(Clone, Debug)]
struct Wanted {
    peer: PubKey,
    server: Option<String>,
    /// When it was first wanted, when it is asked about next, and the gap
    /// after that.
    since: std::time::Instant,
    next: std::time::Instant,
    gap: Duration,
}

/// What this device knows of the key of its own account, for a wrap
/// that carries words ([`PqKeys::own_word`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnWord {
    /// It knows a key: the secret is here, or a record of the account.
    Key,
    /// The home relays said in this session that the account has no
    /// record, to the end of a whole answer ([`OwnFact::None`] and
    /// [`PqKeys::answered_now`]): an account without the layer.
    NoRecord,
    /// Neither: nothing answered in this session yet (whatever a session
    /// before was told), or the questions ran past their bound
    /// ([`OwnFact::FellBack`]). No word to seal under NIP-44 by.
    Unknown,
}

/// What a first meeting told of the key record of somebody
/// ([`PqKeys::meet`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Met {
    /// A key is held: the answer for good.
    Key(Box<KemPublicKey>),
    /// The relays said there is no record (every one that counts, to its
    /// end), now or within [`ASK_GAP_SECS`].
    NoRecord,
    /// No key held and no such word: the relays were silent, out of
    /// reach, or not all of those that count answered.
    Unknown,
}

/// What the builders of wraps ask (`messenger_dm::PqDirectory`): the keys
/// this device holds, and the relays for one it does not.
pub(crate) struct Directory(pub(crate) Arc<PqKeys>);

#[async_trait]
impl messenger_dm::PqDirectory for Directory {
    async fn key_of(&self, me: &PubKey, whom: &PubKey, server: Option<&str>, ask: Ask) -> Result<Option<KemPublicKey>> {
        let pq = &self.0;
        if whom == me {
            // The key of my account as this device knows it. «None» is the
            // answer at once only when the relays said «none» in this
            // session, or the questions went past the bound (decision
            // D23): before that a caller that may wait does, once and
            // bounded, and reads again. A «none» kept from a session
            // before is asked for again like nothing known: the account
            // may have got its key since (the handlers under the gate,
            // which wait for nothing and are refused nothing, go by it
            // as the form of the device does). What a wrap with words
            // does with «no key» is the sender's rule
            // (`DmService::seal_by_word`, `no_record` below).
            let key = pq.own_key(me).await?;
            if key.is_some() || ask == Ask::Held {
                return Ok(key.map(|(key, _)| key));
            }
            let at_once = match pq.own_fact(me).await {
                OwnFact::FellBack => true,
                OwnFact::None => pq.answered_now(me) || messenger_core::inbound::gated(),
                OwnFact::Unknown | OwnFact::Seen => false,
            };
            if at_once {
                return Ok(None);
            }
            // Under the gate of the ingress nothing waits for a relay,
            // and «none known» is still no answer: the wrap is not built
            // here. Whoever makes a note to my devices while it handles an
            // event hands it out of the handler (`CallService`, its
            // `OwnNotes`), where this very question may wait.
            if messenger_core::inbound::gated() {
                return Err(MessengerError::Invalid(format!("{OWN_UNKNOWN}: the key record of this account is not known yet, and nothing waits for a relay while an event is handled")));
            }
            #[cfg(test)]
            pq.own_waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            pq.ask_own(me).await;
            return Ok(pq.own_key(me).await?.map(|(key, _)| key));
        }
        if let Some(row) = pq_keys::get(&pq.store, whom.as_hex()).await? {
            // Held: the answer for good. A record not confirmed lately is
            // asked for again behind the wrap (a greater generation).
            if !lately(row.confirmed_at, now(), FRESH_SECS) {
                pq.ensure_behind(whom, server, me);
            }
            return messenger_dm::pq::key_of_row(&row).map(Some);
        }
        // Under the gate of the ingress the peer's key is what is held, as
        // for everything the app sends by itself: the question runs behind.
        let ask = if messenger_core::inbound::gated() { Ask::Held } else { ask };
        match ask {
            Ask::Held => {
                pq.ensure_behind(whom, server, me);
                Ok(None)
            }
            // The peer is met by the rule of a first meeting, whatever my
            // own account has: silence is not «no record» (`PqKeys::meet`).
            // `None` is then «no key held»; whether the relays said so is
            // `no_record` below, which the sender of a wrap with words
            // asks before it seals under NIP-44. An account the relays
            // said has no record asks like any other: its peer may have a
            // key, and the wrap to it then goes hybrid.
            Ask::Wait | Ask::Note => {
                let met = match (ask, pq.own_word(me).await?) {
                    // Nothing is known of my own account yet: a message
                    // is refused whatever the peer has, so no relay is
                    // waited for; the loop asks behind.
                    (Ask::Wait, OwnWord::Unknown) => return Ok(None),
                    (Ask::Wait, _) => pq.meet(whom, server, me).await?,
                    // A note asks all the same: what is not refused
                    // (the notes of the channels) goes hybrid to a key
                    // the relays bring, and the question is bounded by
                    // the gap of the notes.
                    _ => pq.meet_note(whom, server, me).await?,
                };
                Ok(match met {
                    Met::Key(key) => Some(*key),
                    Met::NoRecord | Met::Unknown => None,
                })
            }
        }
    }

    async fn no_record(&self, me: &PubKey, whom: &PubKey, server: Option<&str>) -> Result<bool> {
        if whom == me {
            return Ok(self.0.own_word(me).await? == OwnWord::NoRecord);
        }
        self.0.none_known(whom, server).await
    }

    fn word_wanted(&self, _me: &PubKey, peer: &PubKey, server: Option<&str>) {
        self.0.want_word(peer, server);
    }

    fn waits_for_own(&self, key: &KemPublicKey) -> bool {
        self.0.slot.get().is_none_or(|held| held.kem.public_key() != key)
    }
}

/// The keyring of [`crate::MessengerRuntime::pq_keyring`]: the runtime,
/// not kept alive by it. A runtime that is gone answers an error (nothing
/// is sealed) and opens with nothing.
struct Keyring(std::sync::Weak<crate::MessengerRuntime>);

impl messenger_giftwrap::PqKeyring for Keyring {
    fn seal_key<'a>(&'a self, whom: &'a nostr::key::PublicKey, wait: bool) -> messenger_giftwrap::KeyFuture<'a> {
        Box::pin(async move {
            let failed = |e: String| messenger_giftwrap::SealError::Failed(e);
            let rt = self.0.upgrade().ok_or_else(|| failed("the messenger stopped".into()))?;
            let whom = PubKey::parse(&whom.to_hex()).ok_or_else(|| failed("a key that does not read".into()))?;
            rt.pq_seal_key(&whom, wait).await.map_err(|e| failed(e.to_string()))
        })
    }

    fn seal_key_by_word<'a>(&'a self, whom: &'a nostr::key::PublicKey) -> messenger_giftwrap::KeyFuture<'a> {
        Box::pin(async move {
            let failed = |e: String| messenger_giftwrap::SealError::Failed(e);
            let rt = self.0.upgrade().ok_or_else(|| failed("the messenger stopped".into()))?;
            let whom = PubKey::parse(&whom.to_hex()).ok_or_else(|| failed("a key that does not read".into()))?;
            rt.pq_seal_key_by_word(&whom).await.map_err(|e| match e {
                // The refusal of a message, under its own code: the caller
                // tells it from a seal that failed and tries again.
                MessengerError::Invalid(code) if code == messenger_dm::PEER_KEY_UNKNOWN || code == messenger_dm::OWN_KEY_UNKNOWN => messenger_giftwrap::SealError::NoWord(code),
                e => failed(e.to_string()),
            })
        })
    }

    fn held(&self) -> Option<Arc<Held>> {
        self.0.upgrade().and_then(|rt| rt.pq_held())
    }
}

/// `MetaInbound::PqKey` → `msg_pq_keys` (through [`PqKeys::apply_record`]).
pub struct PqKeysHandler {
    pq: Arc<PqKeys>,
}

impl PqKeysHandler {
    pub(crate) fn new(pq: Arc<PqKeys>) -> Self {
        Self { pq }
    }
}

#[async_trait]
impl Handler<MetaInbound> for PqKeysHandler {
    async fn handle(&self, msg: MetaInbound, ctx: &Context) -> Result<Vec<Effect>> {
        let MetaInbound::PqKey { author, id, created_at, content } = msg else { return Ok(vec![]) };
        let told = self.pq.apply_record(&author, id.as_hex(), created_at.secs(), &content, &ctx.my_pubkey).await?;
        Ok(told.into_iter().map(Effect::Emit).collect())
    }
}

impl crate::MessengerRuntime {
    pub(crate) async fn pq_me(&self) -> Result<PubKey> {
        if let Some(me) = self.session_pubkey().await {
            return Ok(me);
        }
        Ok(self.identity().get().await?.ok_or(MessengerError::NotLoggedIn)?.pubkey)
    }

    /// The post-quantum state of this device ([`PqState`]). `NotLoggedIn`
    /// without an identity.
    pub async fn pq_state(&self) -> Result<PqState> {
        let me = self.pq_me().await?;
        self.pq.state(&me).await
    }

    /// Whether the secret of this device is the one whose key `mark`
    /// names (`crate::pqaccount::key_mark`) and the account settled on it
    /// ([`PqState::Ready`]): one read of the secret tells both, so the
    /// answer is never of a secret put in its place a moment before.
    /// Errors as [`Self::pq_state`].
    pub async fn pq_settled_as(&self, mark: &str) -> Result<bool> {
        let me = self.pq_me().await?;
        self.pq.settled_as(&me, mark).await
    }

    /// The post-quantum key to seal to `pubkey` with and its generation,
    /// from what this device holds, asking nobody: for me, the record of
    /// my account when it names the generation of my secret or a greater
    /// one or when this device holds no secret (it still seals the copies
    /// to myself to the published key), else my secret's; for anybody else, the key
    /// kept, which nothing but a greater generation replaces. `None`: no
    /// key known, the classic seal (decision D5). This is the key every
    /// wrap the app builds is sealed to.
    pub async fn pq_key_of(&self, pubkey: &PubKey) -> Result<Option<(KemPublicKey, u32)>> {
        let me = self.pq_me().await?;
        self.pq.key_of(pubkey, &me).await
    }

    /// [`Self::pq_key_of`], asking the relays of `server` (`None`: the home
    /// set) first when the key is not confirmed within a day and was not
    /// asked within an hour; the answer waits for them a few seconds at
    /// most. Without a relay the key kept is the answer.
    pub async fn pq_key_ensure(&self, pubkey: &PubKey, server: Option<&str>) -> Result<Option<(KemPublicKey, u32)>> {
        let me = self.pq_me().await?;
        self.pq.ensure(pubkey, server, &me).await
    }

    /// The key a gift wrap built outside the messenger (the notes of the
    /// channels of communities, task 6 of internal/pq-plan.md) is sealed
    /// to `whom` with: the very answer the messenger's own builders get
    /// (`messenger_dm::PqDirectory` of this runtime), for the home set of
    /// relays. `wait`: `Ask::Note` (the relays asked first when nothing is
    /// held, a few seconds at most, and not again while they left a
    /// question without a whole answer within a minute: a row of notes
    /// waits for a silent relay once), else `Ask::Held`. `None`: NIP-44
    /// (decision D5; the notes of the channels keep that way when the
    /// relays are silent — they are not under the refusal of a message);
    /// `Some`: the hybrid form and nothing else (D4).
    pub async fn pq_seal_key(&self, whom: &PubKey, wait: bool) -> Result<Option<KemPublicKey>> {
        let me = self.pq_me().await?;
        let ask = if wait { Ask::Note } else { Ask::Held };
        messenger_dm::PqDirectory::key_of(&Directory(self.pq.clone()), &me, whom, None, ask).await
    }

    /// [`Self::pq_seal_key`] for a wrap that carries a secret and must not
    /// leave under NIP-44 because a relay was silent
    /// (`messenger_giftwrap::PqKeyring::seal_key_by_word`: the handover of
    /// the keeper of a channel). The relays are asked as for a note
    /// ([`Ask::Note`]); with no key, `None` is the answer only on their
    /// word that `whom` has no record — of my own account, said in this
    /// session (`messenger_dm::PqDirectory::no_record`). Else the wrap is
    /// refused with the code of the messages (`pq_peer_key_unknown`,
    /// `pq_own_key_unknown`), and the loop asks behind.
    pub async fn pq_seal_key_by_word(&self, whom: &PubKey) -> Result<Option<KemPublicKey>> {
        let me = self.pq_me().await?;
        let directory = Directory(self.pq.clone());
        if let Some(key) = messenger_dm::PqDirectory::key_of(&directory, &me, whom, None, Ask::Note).await? {
            return Ok(Some(key));
        }
        if messenger_dm::PqDirectory::no_record(&directory, &me, whom, None).await? {
            return Ok(None);
        }
        self.pq.want_word(whom, None);
        let code = if whom == &me { messenger_dm::OWN_KEY_UNKNOWN } else { messenger_dm::PEER_KEY_UNKNOWN };
        Err(MessengerError::Invalid(code.into()))
    }

    /// The post-quantum keys this device opens hybrid wraps with now (the
    /// slot the ingress of the session reads); `None`: it holds none.
    pub fn pq_held(&self) -> Option<Arc<Held>> {
        self.pq.slot().get()
    }

    /// [`Self::pq_seal_key`] and [`Self::pq_held`] as the keyring of a
    /// builder of wraps outside the messenger (`messenger_giftwrap::PqKeyring`):
    /// what a host that runs the channels beside this runtime (the SDK)
    /// hands them. The app lends its own, which follows the runtime of
    /// the session.
    pub fn pq_keyring(self: &Arc<Self>) -> Arc<dyn messenger_giftwrap::PqKeyring> {
        Arc::new(Keyring(Arc::downgrade(self)))
    }

    /// How many gift wraps wait for the post-quantum secret of the account
    /// (`msg_pq_pending`): hybrid wraps to me that this device could not
    /// open, because it holds no secret or not the one they were sealed
    /// to. They are kept (up to the bounds of
    /// `messenger_store::pq_pending`) and open by themselves once the
    /// secret is here (`pq_install`), landing in their chats as history.
    ///
    /// A number of wraps, not of messages: a receipt, a reaction and a
    /// note of my other devices are wraps too, and nothing tells them
    /// apart before they open. The wraps this device made itself (its own
    /// copies) are not counted, and on a device that holds the secret of
    /// the account neither are those every key it holds was tried on: they
    /// wait for nothing (`PqKeys::waiting`). `pq.pending` tells a change.
    pub async fn pq_pending(&self) -> Result<u64> {
        let me = self.pq_me().await.ok();
        Ok(self.pq.waiting(me.as_ref()).await?.max(0) as u64)
    }

    /// Whether the personal chat with `peer` goes under the hybrid seal
    /// both ways, as far as this device can tell: it is `Ready` (it holds
    /// the secret of the account and its record is the one published), a
    /// post-quantum key of `peer` is held, and the newest message `peer`
    /// wrote since both keys were here did not come under NIP-44
    /// (`DmService::peer_classical`; row 137 of §11 of
    /// internal/pq-plan.md). For the mark of the chat.
    ///
    /// What `true` says: from now on a message, a file key, a reaction or
    /// a receipt this device sends to `peer`, and my own copy of it, are
    /// closed to whoever records the relays today and breaks the npubs
    /// with a quantum computer later; what `peer` sealed to my published
    /// key this device opens; and the last message `peer` wrote since both
    /// keys were here came that way (or none did yet). A message of theirs under
    /// NIP-44 takes the mark away until one comes under the hybrid seal
    /// again, and stays marked by itself (`MessageView.seal`); the page
    /// hears of the change (`pq.peer_seal`).
    ///
    /// What it does not say (decisions D5, D9, D11 of internal/pq-plan.md):
    /// - that the next message of `peer` comes the same way: that is the
    ///   choice of the peer's app, by the key of mine it holds; nor how
    ///   their receipts, reactions, notes and signals came (only messages
    ///   and their edits are kept with the word of their wrap);
    /// - anything of what was sent before both keys were here: recorded
    ///   under the classic seal, it stays as weak as it was;
    /// - that the key is the peer's own beyond what the relays brought
    ///   first (it is taken on first sight and only a greater generation
    ///   replaces it; `pq_key_changes`);
    /// - who writes to whom and when (the outside of a wrap is the same),
    ///   «typing» and the push of a private server (classic by decision),
    ///   groups, calls and channels (other stages of the plan).
    ///
    /// `false` in every other state: with `NeedsConfirm` this device still
    /// seals to both keys but cannot read what comes back.
    pub async fn pq_chat_protected(&self, peer: &PubKey) -> Result<bool> {
        let me = self.pq_me().await?;
        if peer == &me {
            return Ok(self.pq.state(&me).await? == PqState::Ready);
        }
        Ok(self.pq.state(&me).await? == PqState::Ready && self.pq.key_of(peer, &me).await?.is_some() && !self.dm.peer_classical(&me, peer).await?)
    }

    /// The changes of the key of `pubkey` seen, oldest first.
    pub async fn pq_key_changes(&self, pubkey: &PubKey) -> Result<Vec<PqKeyChange>> {
        pq_keys::changes(&self.store, pubkey.as_hex()).await
    }
}

pub mod enable;
pub mod ownform;

#[cfg(test)]
pub(crate) mod tests;
