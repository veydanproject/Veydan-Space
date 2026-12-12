// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The protection turned on by itself (decision D27 of
//! internal/pq-plan.md: on for everyone, no switch;
//! internal/messenger-wire.md §2a, «Включается само»).
//!
//! A runtime whose host said so (`MessengerConfig::pq_auto`: the app; a
//! bot, a tool and the share extension do not) makes the secret of its
//! account in the loop of its session, with no page open and no word of
//! the person, when the device is `Off` — it stores nothing as the secret
//! and knows of no record of the account — by these rules:
//!
//! - the home relays are asked now for the record of the account, and
//!   only their whole answer «none» makes a secret
//!   ([`PqKeys::ask_home`], `Home::whole`): every home relay that counts
//!   answered to its end. A home relay that does not answer or is out of
//!   reach while another answers holds the decision back until it is
//!   counted out — [`OUT_MISSES`] questions in a row over [`OUT_AFTER`]
//!   at least, the rule the loop has for its own questions, counted by
//!   the session and, relay by relay, across the sessions
//!   ([`count_question`]) — and no longer: a relay that is dead never
//!   keeps an account without the protection. With no home relay
//!   answering at all nothing is ever made;
//! - a record found leaves the device to be confirmed (`needs_confirm`),
//!   never with a second secret; a record of the account this build does
//!   not read is a record all the same («seen», never «none»): nothing
//!   is made;
//! - the relays the account itself named in its lists (kinds 10050 and
//!   10002, read from the home relays before this device writes its own
//!   list over them: [`PqKeys::hold_list`]) and that are not home relays
//!   of this device are asked too, on a pool of that one question
//!   ([`PqKeys::ask_far`]): the account may live on other relays than
//!   the ones this device was given. The lists count when every home
//!   relay that counts answered about them ([`PqKeys::read_lists`]); a
//!   relay named there is asked only over `wss://`, only when it is no
//!   host of a private network ([`may_ask`]), and is never signed in to;
//! - a stored secret that does not read is never written over: the way on
//!   is then a confirmation or a reset, on the word of the person (row 61
//!   of §11 of the plan);
//! - nothing is made while a restore or a device link brings the account
//!   ([`AutoHold`]).
//!
//! Bounded: the first question waits a short random delay ([`DELAY_MAX`]:
//! two devices opened within the same second rarely ask at the same
//! moment — the race is settled by the rule of the ratchet,
//! `pq_keys::outranks`, not by this); a question that got no whole answer
//! is put again after a gap that doubles (`OWN_ASK_GAP` to
//! `OWN_ASK_GAP_MAX`), and at once when one more home relay is connected
//! than at that try. What it waits for is told ([`Enabling`],
//! `PqStatus::enabling`, and `pq.state` when it changes) only while the
//! loop of a session is at it: with no session, in silent mode and
//! without a home relay chosen it waits for nothing and says nothing.

use super::*;
use crate::pqaccount::{note_origin, relay_name, PqOrigin};
use messenger_identity::{PqRefusal, StoredPq};

/// The first question of the session has not been put yet: a moment.
pub const WORD_WAITING: &str = "waiting";
/// No home relay is connected, or none answered: nothing is made until
/// one does, however long that takes.
pub const WORD_UNREACHABLE: &str = "relays_unreachable";
/// A relay of the account does not answer about its record while another
/// does ([`Enabling::relays`] names it): waited for until the session
/// counts it out, a few minutes at most.
pub const WORD_SILENT: &str = "relay_silent";

/// How long one look waits for the names of the relays a list named to
/// resolve ([`PqKeys::far_to_ask`]): a resolver that is slow does not
/// hold the loop of the session longer.
const RESOLVE_PATIENCE: Duration = if cfg!(test) {
    Duration::from_millis(400)
} else {
    Duration::from_secs(5)
};

/// The longest delay before the first question of the automatic turning
/// on in a session.
const DELAY_MAX: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(4) };

/// The relays the lists of the account named, as this device last read
/// them from its home relays: `{"me", "relays", "inbox", "at",
/// "whole"}`, by their names; `inbox`: how many of them, the first, an
/// inbox list (kind 10050) named — the others a NIP-65 list did; `whole`:
/// every home relay that counts answered the question. Local, never on
/// the wire.
pub(super) const KEY_ACCOUNT_RELAYS: &str = "pq.account_relays";
/// What the questions to the home relays are counted for while the
/// device is `Off` ([`PqKeys::home_missed`]).
pub(super) const HOME_OF_OFF: &str = "off";
/// The most relays of the lists of the account kept.
const NAMED_MAX: usize = 16;
/// The most of them asked beyond the home set.
const FAR_MAX: usize = 6;
/// How long the lists read stand before they are read again.
const LISTS_FRESH_SECS: i64 = 3600;
/// The questions about the lists of the account that each home relay
/// left without an answer one after another ([`Kept`]): `{"me", "of",
/// "relays": {name: {"count", "since", "last"}}}`, the times in
/// milliseconds. Local, never on the wire.
pub(super) const KEY_LISTS_MISSES: &str = "pq.lists_misses";
/// The same for the questions about the record of the account that each
/// relay of its lists left without an answer.
pub(super) const KEY_FAR_MISSES: &str = "pq.far_misses";
/// The same for the questions about the record of the account that each
/// home relay left without an answer while another answered: the
/// question the turning on is decided by ([`PqKeys::enable_by_itself`])
/// and the one a record is published on (`PqKeys::publish_home`).
pub(super) const KEY_HOME_MISSES: &str = "pq.home_misses";
/// A count whose last question is older says nothing any more: the relay
/// is counted from nothing (round 5 of pq/enable, R5-1: two questions of
/// a week ago and one of today are not «three questions in a row»).
const COUNT_STALE_MS: i64 = 24 * 3600 * 1000;

/// The questions one relay left without an answer one after another, by
/// the rule a session counts a relay out ([`count_question`]): how many,
/// when the first was put and when the last that counted. Kept in the
/// store (round 4 of pq/enable, B2): a session of a phone lasts less
/// than the bound of the rule, and a count that started anew with every
/// session never reached it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Misses {
    pub(super) count: u32,
    pub(super) since: i64,
    pub(super) last: i64,
}

/// The counts of one kind of question, relay by relay (round 5 of
/// pq/enable, R5-1: one number for the whole set let the questions one
/// relay missed count another out).
pub(super) type Counts = HashMap<String, Misses>;

/// What the store keeps of one kind of question: the counts, and what
/// they were counted for (`of`: for the home relays, `off` — the
/// turning on — or the fingerprint of the key whose record waits to be
/// published; a count of one says nothing of the other).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Kept {
    of: String,
    relays: Counts,
}

/// One question put to relays, in the counts kept of them, by the rule a
/// session counts a relay out (`tally` of `pqkeys.rs`), relay by relay:
///
/// - a relay that answered (`answered`) is counted from nothing again;
/// - a relay whose try ended without an answer (`missed`: connected and
///   silent, or out of reach past its first try) is one more question
///   short — only when `first` (the gap of the first retry) passed since
///   the last one counted, as the questions of one session are apart: an
///   app opened three times in a minute has not asked three times;
/// - a relay that is neither (still at its first try, not asked) is not
///   touched: nobody knows yet what it would say;
/// - a count dated ahead of the clock, and one whose last question is
///   older than [`COUNT_STALE_MS`], is no count.
///
/// The relays among `missed` whose rule is met with this question:
/// [`OUT_MISSES`] questions in a row over `out_after` at least. Times in
/// milliseconds.
pub(super) fn count_question(
    counts: &mut Counts,
    answered: &[String],
    missed: &[String],
    at: i64,
    first: i64,
    out_after: i64,
) -> Vec<String> {
    counts.retain(|_, m| m.since <= m.last && m.last <= at && at - m.last <= COUNT_STALE_MS);
    for url in answered {
        counts.remove(url);
    }
    let mut met = Vec::new();
    for url in missed {
        let m = counts.entry(url.clone()).or_insert(Misses {
            count: 0,
            since: at,
            last: at,
        });
        if m.count == 0 || at - m.last >= first {
            m.count = m.count.saturating_add(1);
            m.last = at;
        }
        if m.count >= OUT_MISSES && at - m.since >= out_after {
            met.push(url.clone());
        }
    }
    met
}

/// Which questions are counted ([`Kept`]).
#[derive(Clone, Copy)]
enum Asked {
    /// The home relays, about the lists of the account.
    Lists,
    /// The relays of those lists, about the record of the account.
    Far,
    /// The home relays, about the record of the account: the question
    /// the turning on is decided by, and the one a record is published
    /// on.
    Home,
}

impl Asked {
    fn key(self) -> &'static str {
        match self {
            Asked::Lists => KEY_LISTS_MISSES,
            Asked::Far => KEY_FAR_MISSES,
            Asked::Home => KEY_HOME_MISSES,
        }
    }
}

/// Now, in milliseconds of the clock of the machine.
fn now_ms() -> i64 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

/// What this device keeps of the lists of the account
/// ([`KEY_ACCOUNT_RELAYS`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Lists {
    /// Those an inbox list named first, then those a NIP-65 list did.
    relays: Vec<String>,
    /// How many of [`Self::relays`], the first, an inbox list named.
    inbox: usize,
    at: i64,
    whole: bool,
}

impl Lists {
    /// To be read again: never from a whole answer, naming nothing, or
    /// old (dated ahead of the clock is old).
    fn due(&self, now: i64) -> bool {
        !self.whole || self.relays.is_empty() || !(0..=LISTS_FRESH_SECS).contains(&(now - self.at))
    }
}

/// What one reading of the lists of the account came to
/// ([`PqKeys::read_lists`]).
#[derive(Debug, PartialEq, Eq)]
enum ListsRead {
    /// They are known: from a whole answer, now or before.
    Known,
    /// No whole answer in [`OUT_MISSES`] questions over `OUT_AFTER`: the
    /// device goes on with what it has, and waits for them no longer.
    GivenUp,
    /// No whole answer yet: the home relays that did not answer about
    /// them (all of them when `answered` is false). `for_a_try`: only
    /// because home relays are still at their first try to connect —
    /// every other one answered, or its count met the rule.
    Waiting {
        answered: bool,
        silent: Vec<String>,
        for_a_try: bool,
    },
}

/// What the automatic turning on waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Enabling {
    /// [`WORD_WAITING`], [`WORD_UNREACHABLE`] or [`WORD_SILENT`].
    pub word: &'static str,
    /// With [`WORD_SILENT`]: the relays that did not answer, by their
    /// address without its key.
    pub relays: Vec<String>,
}

impl Enabling {
    pub(super) fn of(word: &'static str) -> Self {
        Self { word, relays: Vec::new() }
    }
}

/// The next question: when, the gap after it if it gets no whole answer
/// either, and how many home relays were connected at the last try.
#[derive(Clone, Copy)]
struct Turn {
    at: std::time::Instant,
    gap: Option<Duration>,
    connected: usize,
}

/// The automatic turning on, as the loop of a session keeps it.
#[derive(Default)]
pub(crate) struct Auto {
    on: std::sync::atomic::AtomicBool,
    told: std::sync::Mutex<Option<Enabling>>,
    /// What the publication of the record of a secret that waits for it
    /// (`Unpublished`) waits for, as the loop of the session last found
    /// ([`PqKeys::record_waits`]; round 6 of pq/enable, R6-4): kept
    /// apart from what the turning on of an `Off` device waits for,
    /// which is cleared at every look of a device that is not `Off`.
    told_record: std::sync::Mutex<Option<Enabling>>,
    turn: std::sync::Mutex<Option<Turn>>,
    /// The sessions started so far: what a loop that ends clears is its
    /// own, never what the loop of the next session told already.
    session: std::sync::atomic::AtomicU64,
    /// How many callers hold it back now ([`AutoHold`]).
    held: std::sync::atomic::AtomicU32,
    /// The inbox list of this device waits for the lists of the account
    /// to be read ([`PqKeys::hold_list`]).
    list_held: std::sync::atomic::AtomicBool,
    /// The questions each relay of the lists of the account left without
    /// an answer one after another, as the store keeps them
    /// ([`KEY_FAR_MISSES`]); `None`: not read from it in this session.
    far: std::sync::Mutex<Option<Kept>>,
    /// The same for the questions about the lists of the account put to
    /// the home relays ([`KEY_LISTS_MISSES`], [`PqKeys::read_lists`]).
    lists: std::sync::Mutex<Option<Kept>>,
    /// The same for the questions about the record of the account that
    /// a home relay left without an answer ([`KEY_HOME_MISSES`]).
    home: std::sync::Mutex<Option<Kept>>,
    /// The lists of the account were given up by the count in this
    /// session: it waits for them no more ([`PqKeys::read_lists`]). The
    /// next session counts from nothing.
    lists_given_up: std::sync::atomic::AtomicBool,
    /// For the tests, whose relays are `ws://127.0.0.1`: the rule of the
    /// relays asked beyond the home set as the app has it ([`may_ask`]).
    #[cfg(test)]
    pub(crate) strict: std::sync::atomic::AtomicBool,
    /// For the tests, which reach no name server: what a name of a relay
    /// resolves to, in place of the resolver of the machine
    /// ([`PqKeys::resolves`]). A name not here goes to the resolver.
    #[cfg(test)]
    pub(crate) resolved: std::sync::Mutex<HashMap<String, Vec<std::net::IpAddr>>>,
    /// For the tests: the names of relays the resolver never answers
    /// about.
    #[cfg(test)]
    pub(crate) stalled: std::sync::Mutex<HashSet<String>>,
    /// For the tests: the rule of the bridges in place of the one of the
    /// process ([`PqKeys::of_the_project`]), which every test shares.
    #[cfg(test)]
    pub(crate) net: std::sync::Mutex<Option<messenger_vlink::Net>>,
}

impl Auto {
    /// The host's word (`MessengerConfig::pq_auto`).
    pub(crate) fn set(&self, on: bool) {
        self.on.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn on(&self) -> bool {
        self.on.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn session_started(&self) {
        self.session.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.forget();
        self.list_held.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// What a session knew goes with it. The questions counted stay in
    /// the store: only what this session read of them is forgotten.
    fn forget(&self) {
        *self.told.lock().unwrap() = None;
        *self.told_record.lock().unwrap() = None;
        *self.turn.lock().unwrap() = None;
        *self.far.lock().unwrap() = None;
        *self.lists.lock().unwrap() = None;
        *self.home.lock().unwrap() = None;
        self.lists_given_up
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    fn misses(&self, asked: Asked) -> &std::sync::Mutex<Option<Kept>> {
        match asked {
            Asked::Lists => &self.lists,
            Asked::Far => &self.far,
            Asked::Home => &self.home,
        }
    }

    /// Whether a relay named in a list is asked by the rule of the app
    /// ([`may_ask`]): always, but in a test that did not ask for it.
    fn strict(&self) -> bool {
        #[cfg(test)]
        return self.strict.load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        true
    }

    /// What it waits for, as the loop of the session last found; `None`
    /// when it waits for nothing, and when no loop runs.
    pub(crate) fn told(&self) -> Option<Enabling> {
        self.told.lock().unwrap().clone()
    }

    /// What the publication of a record that waits waits for
    /// ([`Self::told`], for a device that is `Unpublished`).
    pub(crate) fn told_record(&self) -> Option<Enabling> {
        self.told_record.lock().unwrap().clone()
    }

    /// When the loop is to look again for it, if before its next tick.
    pub(crate) fn due_at(&self) -> Option<std::time::Instant> {
        self.turn.lock().unwrap().map(|t| t.at)
    }

    fn is_held(&self) -> bool {
        self.held.load(std::sync::atomic::Ordering::SeqCst) > 0
    }

    pub(crate) fn list_held(&self) -> bool {
        self.list_held.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// While the loop of a session runs: when it ends — the session stopped,
/// the person signed out — nothing waits any more, and the status stops
/// saying that something does.
pub(crate) struct LoopRuns {
    pq: Arc<PqKeys>,
    session: u64,
}

impl LoopRuns {
    pub(crate) fn of(pq: &Arc<PqKeys>) -> Self {
        Self { pq: pq.clone(), session: pq.auto.session.load(std::sync::atomic::Ordering::SeqCst) }
    }
}

impl Drop for LoopRuns {
    fn drop(&mut self) {
        if self.pq.auto.session.load(std::sync::atomic::Ordering::SeqCst) == self.session {
            self.pq.auto.forget();
        }
    }
}

/// While it lives the protection is not turned on by itself: a restore or
/// a device link is bringing the account, and the secret the account has
/// comes with it or right after ([`crate::MessengerRuntime::pq_auto_hold`]).
/// Dropped, the loop looks at once.
pub struct AutoHold(Arc<PqKeys>);

impl AutoHold {
    pub(crate) fn of(pq: &Arc<PqKeys>) -> Self {
        pq.auto.held.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(pq.clone())
    }
}

impl Drop for AutoHold {
    fn drop(&mut self) {
        self.0.auto.held.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        self.0.ring.notify_one();
    }
}

/// What the home relays said to a question a decision of the person
/// stands on ([`PqKeys::ask_decided`]).
pub(crate) enum Decided {
    /// Those that answered to the end; what they brought is applied.
    /// `unread`: they brought a record of the account and none is kept —
    /// one this build does not read.
    Answered { relays: Vec<String>, unread: bool },
    /// A home relay that is connected did not answer to its end, has not
    /// connected yet, or is counted out: no answer to decide on.
    Silent(Vec<String>),
}

/// What the relays of the lists of the account said ([`PqKeys::ask_far`]).
enum Far {
    /// None of them holds a record (or there is none to ask).
    None,
    /// One brought a record of the account, applied.
    Found,
    /// These did not answer, and it is too early to go on without them.
    Silent(Vec<String>),
}

/// Where the name of a relay a list named points ([`PqKeys::resolves`]).
#[derive(Debug, PartialEq, Eq)]
enum Resolved {
    /// To an address of a private network: the relay is not asked, and
    /// counts as one that did not answer.
    Inside,
    /// Elsewhere, or nowhere (it is asked, and does not answer).
    Outside,
    /// The resolver did not say in time.
    Unanswered,
}

/// A delay of up to `max`, at random.
fn some_delay(max: Duration) -> Duration {
    let mut bytes = [0u8; 2];
    if getrandom::fill(&mut bytes).is_err() {
        return max / 2;
    }
    max.mul_f64(f64::from(u16::from_be_bytes(bytes)) / f64::from(u16::MAX))
}

/// The relays the lists `found` of `me` name, by their names, kind by
/// kind: those of its inbox list (`relay` of kind 10050 — where Veydan
/// keeps the record of an account), and those of its NIP-65 list it
/// writes to (`r` of kind 10002 without the marker `read`) that the
/// inbox list does not name. Of each kind the newest event alone,
/// whatever order the relays sent them in: a replaceable event an old
/// relay still holds says nothing against the one that replaced it.
///
/// `own`: the relays of the inbox list this device published itself
/// ([`PqKeys::own_list`]), by their names. An inbox list that names
/// exactly that set is the one of this device, or says no more than it:
/// it is not «the list of the account», and is not read (round 4 of
/// pq/enable, B: this device's own list replaced the one of the account
/// on the home relays, and read back it said the account lives at home).
pub(super) fn named_by_kind(
    found: &[serde_json::Value],
    me: &PubKey,
    own: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut own: Vec<&String> = own.iter().collect();
    own.sort();
    own.dedup();
    let is_own = |e: &serde_json::Value| {
        let mut set: Vec<String> = (e["tags"].as_array().into_iter().flatten())
            .filter(|t| t[0].as_str() == Some("relay"))
            .filter_map(|t| t[1].as_str().map(relay_name))
            .collect();
        set.sort();
        set.dedup();
        !own.is_empty() && set.iter().eq(own.iter().copied())
    };
    let newest = |kind: u64| {
        found
            .iter()
            .filter(|e| e["pubkey"].as_str() == Some(me.as_hex()) && e["kind"].as_u64() == Some(kind))
            .filter(|e| kind != 10050 || !is_own(e))
            .max_by_key(|e| (e["created_at"].as_i64().unwrap_or(0), e["id"].as_str().unwrap_or_default().to_string()))
    };
    let (mut inbox, mut other) = (Vec::new(), Vec::new());
    for (kind, tag) in [(10050, "relay"), (10002, "r")] {
        let Some(list) = newest(kind) else { continue };
        for t in list["tags"].as_array().into_iter().flatten().filter(|t| t[0].as_str() == Some(tag)) {
            if kind == 10002 && t[2].as_str() == Some("read") {
                continue;
            }
            let Some(url) = t[1].as_str().filter(|u| u.starts_with("wss://") || u.starts_with("ws://")) else { continue };
            let name = relay_name(url);
            if !inbox.contains(&name)
                && !other.contains(&name)
                && inbox.len() + other.len() < NAMED_MAX
            {
                match kind {
                    10050 => inbox.push(name),
                    _ => other.push(name),
                }
            }
        }
    }
    (inbox, other)
}

/// [`named_by_kind`] as one list, [`NAMED_MAX`] at most: the relays of
/// the inbox list first, then those of the NIP-65 list.
#[cfg(test)]
pub(super) fn relays_named(
    found: &[serde_json::Value],
    me: &PubKey,
    own: &[String],
) -> Vec<String> {
    let (mut named, other) = named_by_kind(found, me, own);
    named.extend(other);
    named
}

/// What this device keeps of the lists of the account once `read` (the
/// names read now, kind by kind: [`named_by_kind`]) joined what it
/// `kept`: no reading takes a name away, and the names of an inbox list
/// (kind 10050), kept or read now, always stand ahead of those of a
/// NIP-65 list — the record of an account lives where its inbox list
/// says, and only the first [`FAR_MAX`] names are asked ([`far_of`]).
/// Within a kind what was kept keeps its order and the names read now
/// follow; [`NAMED_MAX`] in all. A name kept from a NIP-65 list that an
/// inbox list names now stands with those of the inbox list. The names,
/// and how many of them, the first, are of an inbox list.
///
/// Round 5 of pq/enable, R5-2: the names read now stood first whatever
/// their kind. With the inbox list of the account replaced on the home
/// relays by the one of this device (not read: [`named_by_kind`]), a
/// reading brought the NIP-65 list alone, its six relays or more went
/// ahead of the kept relay of the inbox list, that relay was asked no
/// more, and «none» was decided without the relay that holds the record.
pub(super) fn lists_joined(
    kept: Option<(&[String], usize)>,
    read: (Vec<String>, Vec<String>),
) -> (Vec<String>, usize) {
    let (kept, kept_inbox) = kept.unwrap_or((&[], 0));
    let (kept_inbox, kept_other) = kept.split_at(kept_inbox.min(kept.len()));
    let (read_inbox, read_other) = read;
    let mut named: Vec<String> = Vec::new();
    for u in kept_inbox.iter().chain(&read_inbox) {
        if !named.contains(u) && named.len() < NAMED_MAX {
            named.push(u.clone());
        }
    }
    let inbox = named.len();
    for u in kept_other.iter().chain(&read_other) {
        if !named.contains(u) && named.len() < NAMED_MAX {
            named.push(u.clone());
        }
    }
    (named, inbox)
}

/// Whether the address `ip` is of this machine or of a private network:
/// loopback, private, link-local, shared (100.64/10), unspecified,
/// broadcast, multicast, the unique local and link-local addresses of
/// IPv6, and an IPv4 address written as an IPv6 one.
fn inside(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(a) => {
            let o = a.octets();
            a.is_loopback()
                || a.is_private()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_broadcast()
                || a.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        std::net::IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped().or_else(|| a.to_ipv4()) {
                return inside(std::net::IpAddr::V4(v4));
            }
            let first = a.segments()[0];
            a.is_loopback() || a.is_unspecified() || a.is_multicast() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Whether the relay `name`, which a list of the account named and the
/// person never chose on this device, may be asked: over `wss://` only,
/// and never a host of this machine or of a private network — by its
/// address, or by a name that only such a network resolves (`localhost`,
/// one label, `.local`, `.internal`, `.lan`, `.home.arpa`, `.onion`). A
/// list is signed with the key of the account and nothing more: whoever
/// holds that key would otherwise point a fresh device at any door of
/// the network it stands in. Without `strict` (the tests, whose relays
/// are `ws://127.0.0.1`) every address that parses may.
pub(super) fn may_ask(name: &str, strict: bool) -> bool {
    let Ok(url) = nostr::types::Url::parse(name) else { return false };
    let Some(host) = url.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase()) else { return false };
    if !strict {
        return matches!(url.scheme(), "ws" | "wss");
    }
    if url.scheme() != "wss" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if let Ok(ip) = host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>() {
        return !inside(ip);
    }
    let local = ["localhost", "local", "internal", "lan", "home.arpa", "onion"];
    host.contains('.') && !local.iter().any(|l| host == *l || host.ends_with(&format!(".{l}")))
}

/// The relays of `named` (what the lists of the account name, in their
/// order) asked beyond the home set `home`: those that are no home relay
/// and that [`may_ask`] lets through, the first [`FAR_MAX`] of them — a
/// home relay or a refused address among the first does not take the
/// place of one that may be asked.
pub(super) fn far_of(named: &[String], home: &[String], strict: bool) -> Vec<String> {
    let mut far: Vec<String> = Vec::new();
    for u in named {
        if far.len() == FAR_MAX {
            break;
        }
        if !home.contains(u) && !far.contains(u) && may_ask(u, strict) {
            far.push(u.clone());
        }
    }
    far
}

/// The futures `all` run at once, to the last: what each came to, in
/// their order. A handful at most (the relays of [`far_of`]): each is
/// polled whenever one of them wakes.
async fn all_of<F: std::future::Future>(all: Vec<F>) -> Vec<F::Output> {
    let mut all: Vec<_> = all.into_iter().map(Box::pin).collect();
    let mut done: Vec<Option<F::Output>> = all.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        for (one, done) in all
            .iter_mut()
            .zip(done.iter_mut())
            .filter(|(_, done)| done.is_none())
        {
            if let std::task::Poll::Ready(out) = one.as_mut().poll(cx) {
                *done = Some(out);
            }
        }
        match done.iter().all(Option::is_some) {
            true => std::task::Poll::Ready(()),
            false => std::task::Poll::Pending,
        }
    })
    .await;
    done.into_iter().flatten().collect()
}

/// Whether the name of the relay `name` resolves, now and on this
/// machine, to an address of a private network ([`inside`]): a public
/// name may point inside. A name that does not resolve does not: it is
/// asked, and counted as a relay that does not answer.
pub(super) async fn resolves_inside(name: &str) -> bool {
    let Ok(url) = nostr::types::Url::parse(name) else { return true };
    let Some(host) = url.host_str().map(str::to_string) else { return true };
    let port = url.port_or_known_default().unwrap_or(443);
    tokio::task::spawn_blocking(move || {
        use std::net::ToSocketAddrs as _;
        (host.as_str(), port).to_socket_addrs().map(|found| found.into_iter().any(|a| inside(a.ip()))).unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

impl PqKeys {
    /// The home relays of the session asked for the record of `me`, for a
    /// decision of the person (the turning on and a reset): as the loop
    /// asks them ([`Self::ask_home`]), those counted out and connected
    /// again first ([`Self::ask_counted_out`], with the keys of the
    /// session). A home relay that is silent makes the answer no answer
    /// when nothing was found, and whatever was found with `need_all` (a
    /// reset: the silent one may hold a newer generation). An error when
    /// no home relay is connected, in silent mode, or when none answered.
    pub(crate) async fn ask_decided(&self, keys: Option<&Keys>, me: &PubKey, need_all: bool) -> Result<Decided> {
        // A relay counted out and connected again is asked first: one
        // that answers is no reason to refuse any more (the fourth
        // re-review of the branch, F3).
        if let Some(keys) = keys {
            self.ask_counted_out(keys, me, true).await;
        }
        let home = self.ask_home(me).await?;
        if !home.silent.is_empty() && (need_all || home.events.is_empty()) {
            return Ok(Decided::Silent(home.silent));
        }
        if home.answered.is_empty() {
            return Err(MessengerError::Transport("no relay answered about the key record of this account".into()));
        }
        let unread = !home.events.is_empty() && pq_keys::get(&self.store, me.as_hex()).await?.is_none();
        Ok(Decided::Answered { relays: home.answered, unread })
    }

    /// What the automatic turning on waits for on this device, for the
    /// status: what the loop of the running session last told. `None`
    /// when it is not this runtime's business, the device is neither
    /// `Off` nor `Unpublished`, no session runs, or the loop waits for
    /// nothing (silent mode, no home relay chosen, a restore in
    /// progress, a record of the account this build does not read).
    ///
    /// While the device is `Unpublished` (round 6 of pq/enable, R6-4):
    /// what the publication of its record waits for of the home relays,
    /// in the same words ([`Self::record_waits`]). The secret is made
    /// and its record waits for the whole answer of the home set, a
    /// silent relay holds it as it holds the turning on, and the page
    /// said nothing of it.
    pub(crate) fn enabling(&self, state: PqState, unreadable: bool) -> Option<Enabling> {
        if !self.auto.on() || unreadable {
            return None;
        }
        match state {
            PqState::Off => self.auto.told(),
            PqState::Unpublished => self.auto.told_record(),
            _ => None,
        }
    }

    /// The publication of the record of this device, which is
    /// `Unpublished`, waits for the home relays: `now` says for what, in
    /// the words of the turning on — [`WORD_WAITING`] (they are being
    /// asked, or the record is being written and goes again by itself),
    /// [`WORD_UNREACHABLE`] (none connected, or none answered),
    /// [`WORD_SILENT`] (some did not answer, [`Enabling::relays`]). Kept
    /// for the status, and the page told when it changed: `pq.state`
    /// with `state: "unpublished"` and `enabling` (round 6 of pq/enable,
    /// R6-4). Only on a runtime where the protection turns on by itself,
    /// as the words of an `Off` device.
    pub(super) fn record_waits(&self, now: Enabling) {
        if !self.auto.on() {
            return;
        }
        let changed = {
            let mut told = self.auto.told_record.lock().unwrap();
            let changed = told.as_ref() != Some(&now);
            *told = Some(now.clone());
            changed
        };
        if changed {
            let mut payload = serde_json::to_value(PqState::Unpublished).unwrap_or_default();
            payload["enabling"] = now.word.into();
            if !now.relays.is_empty() {
                payload["enabling_relays"] = now.relays.into();
            }
            let _ = self.ui.send(UiEvent {
                name: UI_EVENT_PQ_STATE.into(),
                payload,
            });
        }
    }

    /// The publication waits for nothing any more. `unpublished`: the
    /// device is `Unpublished` all the same (the record went where it
    /// could, or was given up for the session; silent mode), and the
    /// page that was told a word is told that none stands (`pq.state`
    /// with `enabling: null`); otherwise the state moved, and the loop
    /// tells that.
    pub(super) fn record_rests(&self, unpublished: bool) {
        let was = self.auto.told_record.lock().unwrap().take();
        if unpublished && was.is_some() {
            let mut payload = serde_json::to_value(PqState::Unpublished).unwrap_or_default();
            payload["enabling"] = serde_json::Value::Null;
            let _ = self.ui.send(UiEvent {
                name: UI_EVENT_PQ_STATE.into(),
                payload,
            });
        }
    }

    /// The word changed: kept, and the page told (`pq.state` with
    /// `enabling`; the state itself is told by the loop when it moves).
    fn tell_enabling(&self, now: Enabling) {
        let changed = {
            let mut told = self.auto.told.lock().unwrap();
            let changed = told.as_ref() != Some(&now);
            *told = Some(now.clone());
            changed
        };
        if changed {
            let mut payload = serde_json::to_value(PqState::Off).unwrap_or_default();
            payload["enabling"] = now.word.into();
            if !now.relays.is_empty() {
                payload["enabling_relays"] = now.relays.into();
            }
            let _ = self.ui.send(UiEvent { name: UI_EVENT_PQ_STATE.into(), payload });
        }
    }

    /// It waits for nothing any more. `off`: the device is `Off` all the
    /// same (silent mode, a restore in progress, a record that does not
    /// read), and the page that was told a word is told that none stands
    /// (`pq.state` with `enabling: null`); otherwise the state moved, and
    /// the loop tells that.
    fn rest(&self, off: bool) {
        let was = self.auto.told.lock().unwrap().take();
        if off && was.is_some() {
            let mut payload = serde_json::to_value(PqState::Off).unwrap_or_default();
            payload["enabling"] = serde_json::Value::Null;
            let _ = self.ui.send(UiEvent { name: UI_EVENT_PQ_STATE.into(), payload });
        }
    }

    /// The question got no whole answer only because home relays are
    /// still at their first try to connect, and nothing was counted: the
    /// next one once that try has ended ([`PqKeys::try_wait`]), and the
    /// gap does not grow by it (round 6 of pq/enable, R6-1). Put off as
    /// any other, it came after a session of a phone had ended, and a
    /// relay that drops what it is sent was at its first try again at
    /// the one question of every session: never counted.
    fn put_off_for_a_try(&self, connected: usize) {
        let Some(wait) = self.try_wait() else {
            return self.put_off(connected);
        };
        let mut turn = self.auto.turn.lock().unwrap();
        let gap = turn.and_then(|t| t.gap);
        *turn = Some(Turn {
            at: std::time::Instant::now() + wait,
            gap,
            connected,
        });
    }

    /// The question got no whole answer: the next one after the gap,
    /// twice the last.
    fn put_off(&self, connected: usize) {
        let (first, max, _) = *self.gaps.lock().unwrap();
        let mut turn = self.auto.turn.lock().unwrap();
        let gap = turn.and_then(|t| t.gap).map_or(first, |g| (g * 2).min(max));
        *turn = Some(Turn { at: std::time::Instant::now() + gap, gap: Some(gap), connected });
    }

    /// What this device keeps of the lists of `me`; `None`: nothing yet.
    async fn kept_lists(&self, me: &PubKey) -> Option<Lists> {
        let kept = settings::get(&self.store, KEY_ACCOUNT_RELAYS).await.ok().flatten()?;
        let kept: serde_json::Value = serde_json::from_str(&kept).ok()?;
        if kept["me"].as_str() != Some(me.as_hex()) {
            return None;
        }
        let relays: Vec<String> = kept["relays"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|u| u.as_str().map(str::to_string))
            .collect();
        // Kept before the kinds were told apart (round 5 of pq/enable,
        // R5-2): none is known to be of an inbox list.
        let inbox = usize::try_from(kept["inbox"].as_u64().unwrap_or(0))
            .unwrap_or(0)
            .min(relays.len());
        Some(Lists {
            relays,
            inbox,
            at: kept["at"].as_i64().unwrap_or(0),
            whole: kept["whole"].as_bool().unwrap_or(false),
        })
    }

    async fn keep_lists(&self, me: &PubKey, lists: &Lists) -> Result<()> {
        let kept = serde_json::json!({ "me": me.as_hex(), "relays": lists.relays, "inbox": lists.inbox, "at": lists.at, "whole": lists.whole });
        settings::set(&self.store, KEY_ACCOUNT_RELAYS, &kept.to_string()).await
    }

    /// The questions of `asked` counted so far for `me`: from the store,
    /// once in a session.
    async fn misses(&self, me: &PubKey, asked: Asked) -> Kept {
        if let Some(known) = self.auto.misses(asked).lock().unwrap().clone() {
            return known;
        }
        let kept = settings::get(&self.store, asked.key()).await.ok().flatten();
        let kept = kept.and_then(|k| serde_json::from_str::<serde_json::Value>(&k).ok());
        let kept = kept
            .filter(|k| k["me"].as_str() == Some(me.as_hex()))
            .map(|k| Kept {
                of: k["of"].as_str().unwrap_or_default().to_string(),
                relays: k["relays"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(url, m)| {
                        let count = u32::try_from(m["count"].as_u64()?).ok()?;
                        Some((
                            url.clone(),
                            Misses {
                                count,
                                since: m["since"].as_i64()?,
                                last: m["last"].as_i64()?,
                            },
                        ))
                    })
                    .collect(),
            })
            .unwrap_or_default();
        *self.auto.misses(asked).lock().unwrap() = Some(kept.clone());
        kept
    }

    /// One question of `asked` was put: the relays `answered` answered,
    /// and the try of the relays `missed` ended without an answer. The
    /// relays among `missed` this device goes on without: those whose
    /// own count met the rule with this question ([`count_question`]).
    /// The counts are kept in the store, relay by relay, and go on in the
    /// next session (round 4 of pq/enable, B2; round 5, R5-1). `of`: what
    /// the questions are counted for; counts kept for something else are
    /// dropped first.
    async fn counted(
        &self,
        me: &PubKey,
        asked: Asked,
        of: &str,
        answered: &[String],
        missed: &[String],
    ) -> Result<Vec<String>> {
        let (first, _, out_after) = *self.gaps.lock().unwrap();
        let ms = |d: Duration| i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
        let before = self.misses(me, asked).await;
        let mut kept = match before.of == of {
            true => before.clone(),
            false => Kept {
                of: of.to_string(),
                relays: Counts::new(),
            },
        };
        let met = count_question(
            &mut kept.relays,
            answered,
            missed,
            now_ms(),
            ms(first),
            ms(out_after),
        );
        if kept != before {
            match kept.relays.is_empty() {
                true => settings::delete(&self.store, asked.key()).await?,
                false => {
                    let relays: serde_json::Map<String, serde_json::Value> = kept
                        .relays
                        .iter()
                        .map(|(url, m)| (url.clone(), serde_json::json!({ "count": m.count, "since": m.since, "last": m.last })))
                        .collect();
                    let keep =
                        serde_json::json!({ "me": me.as_hex(), "of": kept.of, "relays": relays });
                    settings::set(&self.store, asked.key(), &keep.to_string()).await?;
                }
            }
            *self.auto.misses(asked).lock().unwrap() = Some(kept);
        }
        Ok(met)
    }

    /// What the counts of `asked` were kept for was acted on (the
    /// decision was made, the record was published, the lists were given
    /// up), or nothing is asked any more: they are forgotten, and the
    /// next time starts from nothing (round 5 of pq/enable, R5-1: a
    /// count that stayed met counted out, in every session after,
    /// whichever relay had not answered at its first question).
    async fn forget_misses(&self, me: &PubKey, asked: Asked) {
        if self.misses(me, asked).await != Kept::default() {
            if let Err(e) = settings::delete(&self.store, asked.key()).await {
                eprintln!("messenger pq: the questions counted were not forgotten: {e}");
                return;
            }
            *self.auto.misses(asked).lock().unwrap() = Some(Kept::default());
        }
    }

    /// The home relays were asked about the record of `me`, and `said`
    /// is what they did. The session counts a relay that does not answer
    /// out by its own rule ([`PqKeys::ask_home`]), and a session of a
    /// phone ends before that rule is met: the questions each home relay
    /// left without an answer while another answered are counted in the
    /// store as well ([`KEY_HOME_MISSES`]), across the sessions, relay by
    /// relay ([`Self::counted`]). A relay whose own count met the rule is
    /// counted out for this session ([`PqKeys::count_out_home`]). Yes
    /// when `said` became whole by that: no relay is still at its first
    /// try, and every relay that did not answer is counted out — what
    /// `whole_by` of `pqkeys.rs` asks of an answer.
    ///
    /// A relay still at its first try (`Home::pending`) is never counted
    /// and never counted out: nobody knows yet what it would say, and the
    /// first question of a session finds every relay that is slow to
    /// connect there (round 5 of pq/enable, R5-1). A relay that answered
    /// is counted from nothing again.
    ///
    /// Counted for the two things a session waits for the whole answer
    /// with by itself — `of` says which: the turning on of a device that
    /// is `Off` ([`HOME_OF_OFF`], [`Self::enable_by_itself`]) and the
    /// record of a device that is `Unpublished` (the fingerprint of its
    /// key, `PqKeys::publish_home`) — never for a decision of the person,
    /// who waits at the screen. A count of the one says nothing of the
    /// other.
    pub(super) async fn home_missed(
        &self,
        me: &PubKey,
        said: &mut super::Home,
        of: &str,
    ) -> Result<bool> {
        if said.answered.is_empty() {
            return Ok(false);
        }
        let missed: Vec<String> = said
            .silent
            .iter()
            .filter(|u| !said.out.contains(u) && !said.pending.contains(u))
            .cloned()
            .collect();
        let met = self
            .counted(me, Asked::Home, of, &said.answered, &missed)
            .await?;
        if met.is_empty() {
            return Ok(false);
        }
        self.count_out_home(&met);
        said.out.extend(met);
        let whole = said.pending.is_empty() && said.silent.iter().all(|u| said.out.contains(u));
        let turned = whole && !said.whole;
        said.whole |= whole;
        Ok(turned)
    }

    /// What the questions to the home relays were counted for was acted
    /// on (the secret was made, the record of this device is published,
    /// or the device is to be confirmed): the counts are forgotten.
    pub(super) async fn home_count_over(&self, me: &PubKey) {
        self.forget_misses(me, Asked::Home).await;
    }

    /// The relays of the inbox list (kind 10050 of the home set) this
    /// device published itself for `me`, by their names
    /// (`crate::publish_inbox_list` keeps them); none when it published
    /// no list for this account.
    async fn own_list(&self, me: &PubKey) -> Vec<String> {
        let key = crate::scopes::sub_id(crate::KEY_INBOX_PUBLISHED, None);
        let kept = settings::get(&self.store, &key)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        match kept.split_once('|') {
            Some((who, urls)) if who.eq_ignore_ascii_case(me.as_hex()) => urls
                .split(',')
                .filter(|u| !u.is_empty())
                .map(relay_name)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// A session of `me` starts: whether the inbox list of this device
    /// (kind 10050 of the home set) is held back until the lists of the
    /// account were read from the home relays — a replaceable event of
    /// this device would take the place of the one that says where the
    /// account lives. Held only on a device that may turn the protection
    /// on by itself and never read them from a whole answer; the loop
    /// lets it go once they are read, or once it gave them up
    /// ([`Self::read_lists`]): [`OUT_MISSES`] questions over `OUT_AFTER`.
    pub(crate) async fn hold_list(&self, me: &PubKey) -> bool {
        let held = self.auto.on()
            && matches!(self.identity.pq_stored().await, Ok(StoredPq::Nothing))
            && matches!(pq_keys::get(&self.store, me.as_hex()).await, Ok(None))
            && !self.kept_lists(me).await.is_some_and(|l| l.whole);
        self.auto.list_held.store(held, std::sync::atomic::Ordering::SeqCst);
        held
    }

    /// Whether the inbox list of the home set waits ([`Self::hold_list`]).
    pub(crate) fn list_held(&self) -> bool {
        self.auto.list_held()
    }

    /// The inbox list of this device goes, if it was held back.
    async fn release_list(&self, keys: &Keys) {
        if self.auto.list_held.swap(false, std::sync::atomic::Ordering::SeqCst) {
            if let Err(e) = crate::publish_inbox_list(&self.store, &self.relays, &self.outbox, keys, None, false).await {
                eprintln!("messenger: inbox relay list not published: {e}");
            }
        }
    }

    /// The lists of `me` read from the home relays, and what they name
    /// kept ([`KEY_ACCOUNT_RELAYS`]). They count when the answer is
    /// whole: every home relay that counts answered the question to its
    /// end (those the session counted out of the question about the
    /// record are not asked). From a partial answer nothing is kept as
    /// «the lists»: what it named joins what was known, and an empty one
    /// is never kept — a relay that answers fast and holds nothing would
    /// otherwise say for good that the account named no relay. Read again
    /// when what is kept is not from a whole answer, names nothing, or is
    /// older than [`LISTS_FRESH_SECS`].
    ///
    /// Only a device that has not settled reads them, and while it has
    /// not, no reading takes a name away (round 4 of pq/enable, B): what
    /// is read now joins what was kept, kind by kind, the names of an
    /// inbox list ahead of those of a NIP-65 list ([`lists_joined`]),
    /// [`NAMED_MAX`] at most. The inbox list of this device itself, which
    /// replaced the one of the account on the home relays, names the home
    /// set alone, and read back it would say that the account lives
    /// nowhere else: it is not read as a list of the account
    /// ([`named_by_kind`]). Lists read whole once stay so: a partial
    /// answer after them adds its names and leaves their date, so they
    /// are read again as due as they were.
    ///
    /// Bounded (round 3 of pq/enable, 5): the device goes on with what
    /// it has, and its own inbox list is held back no longer, once no
    /// home relay is still at its first try and every one that did not
    /// answer about the lists left [`OUT_MISSES`] questions in a row over
    /// `OUT_AFTER` — the rule the session counts a silent relay out by,
    /// relay by relay, counted across the sessions ([`Self::counted`]).
    /// Given up, the count is forgotten: this session waits for the
    /// lists no more, and the next one counts from nothing.
    async fn read_lists(&self, me: &PubKey, pool: &messenger_transport::RelayPool) -> Result<ListsRead> {
        let at = now();
        let kept = self.kept_lists(me).await;
        if kept.as_ref().is_some_and(|l| !l.due(at)) {
            self.forget_misses(me, Asked::Lists).await;
            return Ok(ListsRead::Known);
        }
        let out: Vec<String> = self.standings.lock().unwrap().iter().filter(|(_, s)| s.out).map(|(u, _)| u.clone()).collect();
        let home = crate::scopes::of_server(None);
        let a = pool
            .fetch_answered_by(&filters::relay_lists_of(me), &home, self.patience(), messenger_transport::Pick::Except(&out))
            .await
            .unwrap_or_default();
        let whole = !a.answered.is_empty() && a.pending.is_empty() && a.silent.is_empty() && a.down.is_empty();
        let read = named_by_kind(&a.found, me, &self.own_list(me).await);
        let (named, inbox) =
            lists_joined(kept.as_ref().map(|l| (l.relays.as_slice(), l.inbox)), read);
        if whole {
            self.keep_lists(
                me,
                &Lists {
                    relays: named,
                    inbox,
                    at,
                    whole: true,
                },
            )
            .await?;
            self.forget_misses(me, Asked::Lists).await;
            return Ok(ListsRead::Known);
        }
        if !named.is_empty() && kept.as_ref().map(|l| (&l.relays, l.inbox)) != Some((&named, inbox))
        {
            // Whole once, whole still: its date is the one of that answer.
            let lists = match &kept {
                Some(l) if l.whole => Lists {
                    relays: named,
                    inbox,
                    at: l.at,
                    whole: true,
                },
                _ => Lists {
                    relays: named,
                    inbox,
                    at,
                    whole: false,
                },
            };
            self.keep_lists(me, &lists).await?;
        }
        if kept.is_some_and(|l| l.whole) {
            // Read whole once: what was known then stands until a whole
            // answer says otherwise.
            return Ok(ListsRead::Known);
        }
        if self
            .auto
            .lists_given_up
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            // Given up in this session already: not waited for again.
            return Ok(ListsRead::GivenUp);
        }
        // Relay by relay: one whose try ended without an answer is one
        // question short; one still at its first try is not counted, and
        // the lists are never given up while there is one (round 5 of
        // pq/enable, R5-1).
        let mut missed = a.silent;
        missed.extend(a.down);
        let met = self
            .counted(me, Asked::Lists, "", &a.answered, &missed)
            .await?;
        if a.pending.is_empty() && !missed.is_empty() && missed.iter().all(|u| met.contains(u)) {
            eprintln!("messenger pq: the home relays {} left {OUT_MISSES} questions about the relay lists of this account without an answer; decided without them", missed.join(", "));
            // Acted on: this session waits for the lists no more, and the
            // next one counts from nothing.
            self.auto
                .lists_given_up
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.forget_misses(me, Asked::Lists).await;
            return Ok(ListsRead::GivenUp);
        }
        let for_a_try = !a.pending.is_empty() && missed.iter().all(|u| met.contains(u));
        let mut silent = missed;
        silent.extend(a.pending);
        Ok(ListsRead::Waiting {
            answered: !a.answered.is_empty(),
            silent,
            for_a_try,
        })
    }

    /// The relays the account named in its lists that are no home relays
    /// of this device, asked for its record on a pool of this one
    /// question; what they brought is applied. One that does not answer
    /// holds the decision back as a silent home relay does, and is given
    /// up by the same count, its own: [`OUT_MISSES`] questions over
    /// [`OUT_AFTER`], counted across the sessions ([`Self::counted`]).
    ///
    /// These are relays the person never chose on this device: a list
    /// names them, and a list is as good as the key that signed it. So
    /// (round 3 of pq/enable, F3): [`FAR_MAX`] of them at most, only those
    /// [`may_ask`] lets through and whose name does not resolve inside a
    /// private network ([`Self::far_to_ask`]; one whose name resolves
    /// inside, or did not resolve in time, is not asked and counts as
    /// silent); the pool is the one every relay
    /// is reached by
    /// (`RelayPool`, its transport and the rule of the bridges), and it
    /// carries **no signer** — the key of the account signs no NIP-42
    /// answer for a relay a list named. One that wants a sign-in before
    /// it lets its records be read gives no answer here and is given up
    /// by the count, as any silent one.
    async fn ask_far(&self, me: &PubKey, pool: &messenger_transport::RelayPool) -> Result<Far> {
        let home: Vec<String> = pool.names_in(&crate::scopes::of_server(None)).await.iter().map(|u| relay_name(u)).collect();
        let (far, unresolved) = self.far_to_ask(me, &home).await;
        let configs: Vec<messenger_transport::RelayConfig> = far
            .iter()
            .filter_map(|u| messenger_core::RelayUrl::parse(u))
            .map(|url| messenger_transport::RelayConfig { url, read: true, write: false, api_key: None, server_id: None })
            .collect();
        if configs.is_empty() && unresolved.is_empty() {
            return Ok(Far::None);
        }
        let asked = match configs.is_empty() {
            // None to ask now: those whose name did not resolve wait.
            true => None,
            false => match crate::tempkey::open_pool_all(&configs, None).await {
                Ok(one) => {
                    let a = one
                        .fetch_answered_by(
                            &filters::pq_key_of(me),
                            &messenger_core::Scope::Own,
                            self.patience(),
                            messenger_transport::Pick::All,
                        )
                        .await;
                    one.shutdown().await;
                    a.ok()
                }
                Err(_) => None,
            },
        };
        let (found, answered) = asked.map(|a| (a.found, a.answered)).unwrap_or_default();
        if !found.is_empty() {
            self.apply_found(me, found, me).await?;
            return Ok(Far::Found);
        }
        let answered: Vec<String> = answered.iter().map(|u| relay_name(u)).collect();
        // Relay by relay (round 5 of pq/enable, R5-1). The pool of this
        // one question is opened anew every time and waits for each
        // relay to connect (`CONNECT_PATIENCE`): one that is not
        // connected by then has had its try, and is counted as one that
        // did not answer. «Still at its first try» would be true of it at
        // every question, and a relay a list names that drops what it is
        // sent would hold the decision for good.
        let missed: Vec<String> = far
            .into_iter()
            .filter(|u| !answered.contains(u))
            .chain(unresolved)
            .collect();
        let met = self.counted(me, Asked::Far, "", &answered, &missed).await?;
        let (given_up, silent): (Vec<String>, Vec<String>) =
            missed.into_iter().partition(|u| met.contains(u));
        if !silent.is_empty() {
            return Ok(Far::Silent(silent));
        }
        if !given_up.is_empty() {
            eprintln!(
                "messenger pq: the relays {} the account named left {OUT_MISSES} questions about its key record without an answer; decided without them",
                given_up.join(", ")
            );
        }
        Ok(Far::None)
    }

    /// The relays of the lists of `me` that [`Self::ask_far`] asks beside
    /// the home set `home`: [`far_of`], and of those only the ones whose
    /// name does not resolve inside a private network now
    /// ([`Self::resolves`]). Beside them, those that are not asked now
    /// and are not dropped either — each counts as a relay that did not
    /// answer, looked at again at the next look or given up by the count:
    /// - those whose name the resolver did not answer about within
    ///   [`RESOLVE_PATIENCE`] (one bound for the whole look, and the names
    ///   asked about at once, so each has the whole of it): nobody knows
    ///   where the name points (round 4 of pq/enable, C: a resolver that
    ///   never answers held the loop);
    /// - those whose name resolves inside a private network now (round 6,
    ///   R6-2). The answer is the resolver's, and whoever answers for it
    ///   — the Wi-Fi the phone stands in, a censor — gives one private
    ///   address for the relay that holds the record of the account:
    ///   dropped without a count, it was not asked, nothing waited for
    ///   it, and «none» was decided at once.
    pub(super) async fn far_to_ask(
        &self,
        me: &PubKey,
        home: &[String],
    ) -> (Vec<String>, Vec<String>) {
        let strict = self.auto.strict();
        let named = self.kept_lists(me).await.map(|l| l.relays).unwrap_or_default();
        let (mut far, mut unresolved) = (Vec::new(), Vec::new());
        let until = tokio::time::Instant::now() + RESOLVE_PATIENCE;
        // All of them at once, each with the whole of the one bound
        // (round 5 of pq/enable, R5-3): asked one after another, a name
        // the resolver never answers about took the bound, and every
        // name after it — the relay of the account among them — was «not
        // answered in time» without the resolver having been given any.
        let asked = far_of(&named, home, strict);
        let resolved = all_of(
            asked
                .iter()
                .map(|u| self.resolves(u, strict, until))
                .collect(),
        )
        .await;
        for (u, resolved) in asked.into_iter().zip(resolved) {
            match resolved {
                Resolved::Inside => {
                    eprintln!("messenger pq: a relay a list of the account names is not asked: its name resolves inside a private network; it counts as a relay that did not answer");
                    unresolved.push(u);
                }
                Resolved::Outside => far.push(u),
                Resolved::Unanswered => {
                    eprintln!("messenger pq: the name of a relay a list of the account names did not resolve in time: it counts as a relay that did not answer");
                    unresolved.push(u);
                }
            }
        }
        (far, unresolved)
    }

    /// Whether the rule of the bridges names the host of the relay `name`
    /// as one of the project's (`Net::names`): the pool reaches it by
    /// that rule, through a bridge when one is in use, and the bridge
    /// resolves the name.
    fn of_the_project(&self, name: &str) -> bool {
        let Ok(url) = nostr::types::Url::parse(name) else {
            return false;
        };
        let Some(host) = url.host_str() else {
            return false;
        };
        #[cfg(test)]
        if let Some(net) = self.auto.net.lock().unwrap().as_ref() {
            return net.names(host);
        }
        messenger_vlink::Net::global().names(host)
    }

    /// Where the name of the relay `name` points, asked of the resolver of
    /// this machine until `until` at the latest ([`resolves_inside`]; in a
    /// test, by what the test said of the name, when it said so). Not
    /// asked at all without `strict`, nor for a host of the project
    /// ([`Self::of_the_project`], round 4 of pq/enable, C): under the
    /// bridges the question would tell the resolver, in the clear, of a
    /// host the device hides, and whoever answers for the resolver would
    /// take the relay out of the question with one private address.
    async fn resolves(&self, name: &str, strict: bool, until: tokio::time::Instant) -> Resolved {
        if !strict || self.of_the_project(name) {
            return Resolved::Outside;
        }
        let asked = async {
            #[cfg(test)]
            {
                if self.auto.stalled.lock().unwrap().contains(name) {
                    std::future::pending::<()>().await;
                }
                let said = self.auto.resolved.lock().unwrap().get(name).cloned();
                if let Some(found) = said {
                    // As the resolver of the machine, which never has its
                    // answer at the first poll: past the bound there is
                    // none.
                    tokio::task::yield_now().await;
                    return found.into_iter().any(inside);
                }
            }
            resolves_inside(name).await
        };
        match tokio::time::timeout_at(until, asked).await {
            Ok(true) => Resolved::Inside,
            Ok(false) => Resolved::Outside,
            Err(_) => Resolved::Unanswered,
        }
    }

    /// One look of the automatic turning on, by the loop of the session
    /// after its own look ([`Self::step`]: the state was told, so what
    /// this makes of it is told as a change).
    pub(crate) async fn enable_by_itself(&self, keys: &Keys, me: &PubKey) -> Result<()> {
        if !self.auto.on() {
            return Ok(());
        }
        // `Off` alone: nothing stored as the secret (a value that does not
        // read is not «nothing»), and no record of the account known.
        //
        // A store that fails says nothing at all (row 14 of the review of
        // 2026-12-12): its lock closed (`SecretsLocked`, a phone that goes
        // to the background), or it does not answer. Then nothing changes
        // here — not the turn, not the questions counted across the
        // sessions, not the inbox list held back — and the next look,
        // with the store open again, goes on from where this one was.
        let nothing = matches!(self.identity.pq_stored().await?, StoredPq::Nothing);
        if !nothing || pq_keys::get(&self.store, me.as_hex()).await?.is_some() {
            // A secret is stored here (or a value that does not read), or a
            // record of the account is known: the device is settled.
            self.rest(false);
            *self.auto.turn.lock().unwrap() = None;
            self.release_list(keys).await;
            // Nothing is asked any more: a count of before says nothing
            // of a device that is `Off` again some day. The count of the
            // home relays goes on while the record of the secret waits
            // for their whole answer (`Unpublished`, `publish_home`); a
            // state that does not read keeps it too.
            self.forget_misses(me, Asked::Lists).await;
            self.forget_misses(me, Asked::Far).await;
            if matches!(self.state(me).await, Ok(state) if state != PqState::Unpublished) {
                self.home_count_over(me).await;
            }
            return Ok(());
        }
        let pool = self.relays.pool().await;
        let home = crate::scopes::of_server(None);
        // A restore or a link brings the account; silent mode; no home
        // relay chosen yet: nothing is asked, and nothing waits.
        if self.auto.is_held() || pool.is_silent() || pool.names_in(&home).await.is_empty() {
            self.rest(true);
            *self.auto.turn.lock().unwrap() = None;
            return Ok(());
        }
        let connected = pool.connected_in(&home).await;
        if connected == 0 {
            // Nothing to ask: the loop waits for a relay.
            self.tell_enabling(Enabling::of(WORD_UNREACHABLE));
            return Ok(());
        }
        let at = std::time::Instant::now();
        let turn = *self.auto.turn.lock().unwrap();
        match turn {
            None => {
                // The first question of the session waits a little, at
                // random.
                *self.auto.turn.lock().unwrap() = Some(Turn { at: at + some_delay(DELAY_MAX), gap: None, connected });
                self.tell_enabling(Enabling::of(WORD_WAITING));
                return Ok(());
            }
            // Its turn has not come, and no relay connected since.
            Some(t) if t.at > at && connected <= t.connected => return Ok(()),
            Some(_) => {}
        }
        // The question: the home relays counted out and connected again
        // first, then all that count.
        self.ask_counted_out(keys, me, true).await;
        let mut said = match self.ask_home(me).await {
            Ok(said) if !said.answered.is_empty() => said,
            _ => {
                self.put_off(connected);
                self.tell_enabling(Enabling::of(WORD_UNREACHABLE));
                return Ok(());
            }
        };
        let mut brought = !said.events.is_empty();
        // A home relay that left this question without an answer while
        // another answered is counted across the sessions, and counted
        // out once its own count met the rule ([`Self::home_missed`]).
        // The count is put beside the one of the lists, in the same
        // pass, as the session counts both by one question.
        if !brought {
            self.home_missed(me, &mut said, HOME_OF_OFF).await?;
            // Where the account lives, before this device says where it
            // does: «none» is decided only with its lists read, or given
            // up by the count.
            if let ListsRead::Waiting {
                answered,
                silent,
                for_a_try,
            } = self.read_lists(me, &pool).await?
            {
                match for_a_try && (said.whole || said.waits_for_a_try()) {
                    true => self.put_off_for_a_try(connected),
                    false => self.put_off(connected),
                }
                self.tell_enabling(match answered {
                    true => Enabling { word: WORD_SILENT, relays: silent },
                    false => Enabling::of(WORD_UNREACHABLE),
                });
                return Ok(());
            }
        }
        self.release_list(keys).await;
        if !brought {
            if !said.whole {
                // A home relay did not answer, and is not counted out yet.
                let relays: Vec<String> = said.silent.iter().filter(|u| !said.out.contains(u)).cloned().collect();
                match said.waits_for_a_try() {
                    true => self.put_off_for_a_try(connected),
                    false => self.put_off(connected),
                }
                self.tell_enabling(Enabling { word: WORD_SILENT, relays });
                return Ok(());
            }
            match self.ask_far(me, &pool).await? {
                Far::None => {}
                Far::Found => brought = true,
                Far::Silent(relays) => {
                    self.put_off(connected);
                    self.tell_enabling(Enabling { word: WORD_SILENT, relays });
                    return Ok(());
                }
            }
        }
        if pq_keys::get(&self.store, me.as_hex()).await?.is_some() {
            // Another device turned the protection on: this one is to be
            // confirmed, which the next look tells.
            self.rest(false);
            *self.auto.turn.lock().unwrap() = None;
            self.wake();
            return Ok(());
        }
        if brought {
            // A record of the account this build does not read: «seen»,
            // never «none». Nothing is made; asked again after the gap,
            // for a record that reads.
            self.put_off(connected);
            self.rest(true);
            return Ok(());
        }
        match self.identity.pq_create().await {
            Ok(pq) => {
                // The decision is made: what was counted for it is
                // forgotten, and the next time starts from nothing.
                self.forget_misses(me, Asked::Lists).await;
                self.forget_misses(me, Asked::Far).await;
                self.home_count_over(me).await;
                // The question the loop put about the record of the
                // account while this device knew none (`ask_own`) may
                // have gone without an answer a moment before — a home
                // relay was still at its first try — and the gap it left
                // (a minute at least) held the question of the
                // publication past the end of a short session: the
                // secret was made, and its record waited for a session
                // that lasts. The pass that `wake` starts asks at once,
                // by the standings of this session — a relay it counted
                // out is out for the publication as well, and nothing is
                // signed on less than the decision was made on (round 6
                // of pq/enable).
                self.unanswered_over(me);
                if let Err(e) = note_origin(&self.store, &pq, Some(PqOrigin::Created)).await {
                    eprintln!("messenger pq: how this device got its secret not kept: {e}");
                }
                eprintln!("messenger pq: the protection of the account turned on by itself, generation {}", pq.generation);
            }
            // The person was faster (`pq_enable`).
            Err(e) if PqRefusal::of(&e) == Some(PqRefusal::Exists) => {}
            Err(e) => {
                self.put_off(connected);
                return Err(e);
            }
        }
        self.rest(false);
        *self.auto.turn.lock().unwrap() = None;
        self.own_seen(me).await;
        self.wake();
        Ok(())
    }
}
