// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Social Recovery, the one who asks (internal/cloud-recovery.md §8.5,
//! steps 1-3 and 8-10): a clean install, «Восстановить аккаунт» → «Через
//! доверенных людей». The key of the account typed, a temporary key T, the
//! proof of work of `d = 8` («готовим запрос…»), `POST
//! /cloud/v1/recovery/request` signed by T; then the check code computed
//! from T (`AB7K-2QZD-9MXP`), the link `veydan://recover/<npub>?c=<code>`
//! to share, and the listening on T for `recovery.answer`. Every answer is
//! checked against the request and T, counted by the person who sealed it
//! (shown as «подтвердил npub1…»), and at `k` shares of one generation the
//! key is put together (crates/recovery `combine`), the commit and the
//! macs checked, a forged share named by its sender. Then the order of §7
//! through the restore of C3 ([`Restorer`]), `POST …/recovery/close`
//! signed by T, and the 12 words shown once more: the key did not change.
//! Thirty minutes without `k` answers: the request expired, T is wiped.
//!
//! Which answers are the owner's. A share carries its header in the clear
//! to whoever holds one, so a trusted person who turned against the owner
//! can answer with shares of that very header. The owner's device
//! therefore signs, with the key of the account, a statement of each deal
//! ([`crate::statement`]): vcloud keeps it and hands it to the request.
//! Checked here against the key typed, it makes the shares it lists a
//! group of their own, which no other share enters and nothing evicts.
//! vcloud is not trusted with it: one it changed or signed itself is not
//! believed, and since it may withhold the statement or serve one of an
//! older deal, the statement refuses nothing — every other answer is kept
//! by the rules of before, the hash of the set among them: a group of the
//! commit whose hash vcloud keeps, or the statement itself names, stays
//! of the set of the owner beside a statement that does not list it,
//! after the listed (row 122 of the plan). What passes the limit of a request for being of the set is
//! bounded all the same ([`MAX_SET_ANSWERS`]): the commit is known to
//! every trusted person, who can make shares of it under any header.
//!
//! The same request from the locked screen of a device that has the
//! account (§8.5, «с запертого экрана»): the key typed is checked against
//! the account of the device before anything goes, and at `k` answers the
//! words open the lock of this device ([`LockOpener`], `Lock::recover_keep`)
//! instead of the restore of §7 — no escrow is read, nothing of the account
//! changes; then `close` signed by T and the words once more.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Serialize;
use tauri::{AppHandle, Manager, Runtime};
use tokio::sync::mpsc;
use veydan_recovery::{pow, shamir, Share};
use veydan_shell::seams::{code, CloudError, Note, PeerNotes, SeamFuture, Signer, TempKey};
use zeroize::Zeroizing;

use crate::api::{now, CloudApi, Purpose};
pub use crate::escrow::ClassicalAnswers;
use crate::nip98;
use crate::restore::{NewSecret, Restored, Vault};
use crate::social::{unhex32, Clock};
use crate::trustee::{npub_bech32_to_hex, T_ANSWER};

/// The difficulty of the proof of a request (§9).
pub const REQUEST_DIFFICULTY: u8 = pow::RECOVERY_REQUEST_DIFFICULTY;
/// The prefix of the link to a trusted person.
pub const LINK_PREFIX: &str = "veydan://recover/";

/// The words of the refusals of this side, beside the server's
/// (`not_configured`, `request_open`, `frozen`, `rate_limited`).
pub mod words {
    /// What was typed is not a key of an account.
    pub const BAD_NPUB: &str = "bad_npub";
    /// No request is under way on this device.
    pub const REQUEST_STATE: &str = "request_state";
    /// The key is not put together yet: fewer than `k` answers.
    pub const NOT_COLLECTED: &str = "not_collected";
    /// The thirty minutes passed without `k` answers.
    pub const REQUEST_EXPIRED: &str = "request_expired";
    /// The key typed on a locked screen is not the account of this device.
    pub const NOT_THIS_ACCOUNT: &str = "not_this_account";
    /// The words put together do not open the lock of this device, or the
    /// lock has no wrap under the 12 words.
    pub const NOT_THIS_LOCK: &str = "not_this_lock";
}

/// Where the request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestPhase {
    /// No request on this device.
    Idle,
    /// The proof of work, the request to the server: «готовим запрос…».
    Preparing,
    /// The request is open; T listens: «Подтвердили: 1 из 3».
    Waiting,
    /// `k` shares came and the key is put together: the words wait for
    /// the new secret of the lock.
    Collected,
    /// The account is restored by the order of §7.
    Restored,
    /// Thirty minutes passed with fewer than `k` answers.
    Expired,
    /// The server refused the request.
    Failed,
}

/// One person who answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Confirmation {
    /// The sealer of the answer, 64 hex.
    pub npub: String,
    /// `index` of the share they sent.
    pub index: u8,
    /// The mac of their share did not match the key: «доля повреждена».
    pub forged: bool,
    /// Their share came in a hybrid wrap; `false`: without the
    /// post-quantum seal (their app is older, or the key of this request
    /// did not reach them), and the twelve words stop carrying the
    /// protection once the account is back (cloud-recovery.md 8.7).
    pub hybrid: bool,
}

/// What «Запрос отправлен» shows (§11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestView {
    pub phase: RequestPhase,
    /// The account asked for, 64 hex.
    pub npub: Option<String>,
    pub request_id: Option<String>,
    /// `AB7K-2QZD-9MXP`, to say by voice.
    pub code: Option<String>,
    /// `veydan://recover/<npub>?c=<code>`, to share.
    pub link: Option<String>,
    pub k: u8,
    pub n: u8,
    pub created_at: Option<u64>,
    pub expires_at: Option<u64>,
    pub confirmed: Vec<Confirmation>,
    /// Attempts of the proof so far, while preparing.
    pub attempts: u64,
    /// Why the request failed.
    pub error: Option<CloudError>,
    /// The request was made from the locked screen of this device: its end
    /// opens the lock ([`Requester::unlock`]), never the restore of §7.
    pub for_lock: bool,
    /// How many keys put together were found not to be the key: the
    /// screen looks into the escrow again when it changes (third review, 4).
    pub tried: u32,
    /// How many answers came that are not of the set of the owner
    /// (review of the branch, S): neither a share the statement of the
    /// account lists nor of the commit whose hash vcloud keeps; 0 when
    /// vcloud keeps neither.
    pub other_sets: u32,
    /// The account's own statement of its set is in hand
    /// ([`crate::statement`]): the shares it lists are told from every
    /// other, forged ones with their header among them.
    pub stated: bool,
}

/// What the restore after the shares ends with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Recovered {
    pub restored: Restored,
    /// The 12 words, to write down: the key did not change.
    pub words: String,
    /// Whether the server took `close`: without it the request expires by
    /// itself and no card `recovery.restored` goes to the owner.
    pub closed: bool,
    /// A share came without the post-quantum seal: the words are written
    /// down as classical ones (`escrow_pq_withheld: answers`), and the
    /// escrow under them no longer carries the secret (cloud-recovery.md
    /// 8.7). The screen may offer new words.
    pub answers_classical: bool,
}

/// The restore of §7 by the words put together: the module's own
/// `cloud_restore_with_words` in the app, a fake in the tests.
/// `answers`: the shares of the words that came back in a NIP-44 wrap,
/// written down before any escrow under them is (cloud-recovery.md 8.7).
///
/// `account`: the key of the request, 64 hex — an escrow under the words
/// that is of another account is refused with
/// [`crate::escrow::words::OTHER_ACCOUNT`] before anything is written (N4
/// of the second re-review).
pub trait Restorer: Send + Sync {
    fn restore<'a>(
        &'a self,
        words: &'a str,
        account: &'a str,
        secret: NewSecret,
        vault: Vault,
        answers: ClassicalAnswers,
    ) -> SeamFuture<'a, Restored>;
}

/// What opened the lock of this device by the words put together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unlocked {
    /// The 12 words, to write down once more: the key did not change.
    pub words: String,
    /// Whether the server took `close`, as in [`Recovered`].
    pub closed: bool,
    /// As in [`Recovered`].
    pub answers_classical: bool,
}

/// The lock of this device for a request from its locked screen: the app's
/// `Lock` and the identity of the messenger, a fake in the tests.
pub trait LockOpener: Send + Sync {
    /// The account of this device, 64 hex, read without the lock's key;
    /// `None` when the device has no identity.
    fn account(&self) -> SeamFuture<'_, Option<String>>;
    /// Whether the lock is on and its second wrap is the 12 words.
    fn has_words(&self) -> SeamFuture<'_, bool>;
    /// `Lock::recover_keep`: the words open the second wrap, the new secret
    /// wraps the key, the session opens. The words, the escrow and the
    /// shares stay. [`words::NOT_THIS_LOCK`] when the words do not open it.
    fn open<'a>(&'a self, words: &'a str, secret: NewSecret) -> SeamFuture<'a, ()>;
    /// Once the lock is open: `answers` of the key whose escrow is at
    /// `address` came back in a NIP-44 wrap, and the key is written down as
    /// a classical one, the shares counted
    /// (`escrow::mark_answered_classically`), the escrow written again
    /// without the secret (cloud-recovery.md 8.7).
    fn answered_classically<'a>(&'a self, _address: &'a str, _answers: &'a ClassicalAnswers) -> SeamFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// [`Self::answered_classically`] did not take after
    /// [`ANSWERED_TRIES`]: it is tried again in the background until it
    /// takes (R8), with the address and the answers alone — no words in
    /// memory (finding 7); a restart of the app loses it.
    fn answered_classically_later(&self, _address: &str, _answers: &ClassicalAnswers) {}
}

/// How many times the mark of a classical answer is tried at once on the
/// locked screen before it goes to the background (R8).
pub const ANSWERED_TRIES: u32 = 5;
/// How many times, 30 s apart, the background tries the mark before it
/// hands it to the hourly pass (review of the branch, 14).
const LATER_TRIES: u32 = 120;

/// A share that came, with who sealed it.
struct Answer {
    from: String,
    share: Share,
    /// It came in a hybrid wrap.
    hybrid: bool,
    /// Where the session put it ([`Session::group_of`]).
    group: Group,
}

/// The shares that may be put together: one generation, one commit, one
/// `k` and `n` (N4 of the second re-review) — and, of the set the account
/// stated, the shares it listed apart from every other with their header
/// (row 122 of the plan): a share anyone can make never sits with them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Group {
    generation: u32,
    commit: [u8; 16],
    k: u8,
    n: u8,
    /// The shares the statement of the account lists
    /// ([`crate::statement::Verified::lists`]).
    listed: bool,
}

impl Group {
    /// The header the shares of the group carry, listed or not.
    fn header(self) -> Self {
        Self { listed: false, ..self }
    }

    /// The group of `share` by its header alone: not a listed one.
    fn of(share: &Share) -> Self {
        Self {
            generation: share.generation,
            commit: *share.commit(),
            k: share.k,
            n: share.n,
            listed: false,
        }
    }
}

/// A group put together: a key, not yet the account's. A forger who split
/// a key of his own makes one too; the escrow of the account or the lock
/// proves the real one.
struct Candidate {
    group: Group,
    words: Zeroizing<String>,
    /// A restore, a look or an unlock took it up: never evicted.
    tried: bool,
    /// Its escrow is of a version this build does not read: tried after
    /// the others (second review of the branch, F2).
    newer: bool,
}

/// At most this many answers are kept by a request.
pub const MAX_ANSWERS: usize = 64;
/// At most this many answers more, past [`MAX_ANSWERS`], are kept for
/// being of the commit whose hash vcloud keeps, or a statement names, and
/// not listed by a statement: room for one whole set (`n` is 7 at most). The hash is of
/// the commit alone, and every trusted person, former ones too, knows the
/// commit: shares of it under made-up generations and numbers are each a
/// group of the set by the hash. Without a bound they passed the limit of
/// the request without end and nothing evicted them. A bound on the
/// numbers the server answered would not do: the generation stays free,
/// and the numbers of a record are stale as often as its hash is fresh.
/// The shares a statement lists are bounded by themselves: one an index,
/// `n` at most. So a request keeps `MAX_ANSWERS + MAX_SET_ANSWERS` answers
/// and the listed ones, whatever comes.
pub const MAX_SET_ANSWERS: usize = shamir::MAX_SHARES as usize;
/// At most this many groups of one sender.
pub const MAX_GROUPS_OF_A_SENDER: usize = 2;
/// At most this many candidates are tried by one call of the restore, the
/// look into the escrow or the unlock (third review, 13); the next call
/// goes on from there.
pub const MAX_CANDIDATES_PER_TRY: usize = 8;
/// A restore or a look stops after so many candidates without an escrow
/// (review of the branch, 4): each look is a `GET` under the limit of
/// vstore, which the real key must not find spent.
pub const MAX_MISSES_PER_TRY: usize = 3;
/// The look of the screen, its own, stops for the request after so many
/// candidates that were not the key (second review of the branch, F3);
/// the restore on the person's word goes on.
pub const MAX_AUTO_MISSES: u32 = 10;

/// A request under way.
struct Session {
    round: u64,
    npub: String,
    npub_bytes: [u8; 32],
    t: TempKey,
    request_id: String,
    k: u8,
    n: u8,
    created_at: u64,
    expires_at: u64,
    code: String,
    answers: Vec<Answer>,
    confirmed: Vec<Confirmation>,
    phase: RequestPhase,
    /// The groups put together, in the order they came together; after a
    /// restore, the one that took alone. Wiped with the session.
    candidates: Vec<Candidate>,
    error: Option<CloudError>,
    /// Made from the locked screen of this device.
    for_lock: bool,
    /// SHA-256 of the commit of the set the owner wrote (vcloud 0.4.2,
    /// third review, 3): its answers are never evicted and its candidate is
    /// tried first — a preference, never a filter (review of the branch,
    /// S). `None` from an older vcloud or before the owner wrote it.
    /// It holds beside [`Self::stated`] too: after the listed.
    set_hash: Option<[u8; 32]>,
    /// The statement of the set the account signed, checked against the
    /// key asked for (cloud-recovery.md §8.5): the shares it lists are the
    /// set of the owner, a group of their own that nothing else enters —
    /// never evicted, tried first. Nothing is refused by it: what it does
    /// not list is kept by the rules of before, [`Self::set_hash`] among
    /// them, since vcloud may serve a statement of an older deal. `None`
    /// when vcloud served none, or one whose signature is not the
    /// account's.
    stated: Option<crate::statement::Verified>,
    /// Answers that came of another set than the owner's
    /// ([`Self::registered`]).
    other_sets: u32,
    /// Candidates the look of the screen found not to be the key
    /// ([`MAX_AUTO_MISSES`]).
    auto_misses: u32,
    /// The groups found not to be the key (third review, 7): their answers
    /// went and no more are taken.
    refused: Vec<Group>,
    /// How many candidates were dropped.
    tried: u32,
}

impl Session {
    /// The sender of `answer` is shown once, whatever groups it answered in.
    fn confirm(&mut self, answer: &Answer, forged: bool) {
        if self.confirmed.iter().any(|c| c.npub == answer.from) {
            return;
        }
        self.confirmed.push(Confirmation {
            npub: answer.from.clone(),
            index: answer.share.index,
            forged,
            hybrid: answer.hybrid,
        });
    }

    /// The answers of `group` go; so do the people who answered nothing else.
    fn forget(&mut self, group: Group) {
        self.answers.retain(|a| a.group != group);
        let answers = &self.answers;
        self.confirmed.retain(|c| answers.iter().any(|a| a.from == c.npub));
    }

    /// How much `group` is the set of the owner: 2 for the shares the
    /// statement of the account lists, 1 for any other group of the commit
    /// whose hash vcloud keeps — with a statement too, which may be of an
    /// older deal of the same key, or be there before the people of the
    /// deal before were dealt to anew — or whose hash the statement itself
    /// names, and 0 for the rest. The listed go before the others in
    /// everything.
    fn standing(&self, group: Group) -> u8 {
        if group.listed {
            2
        } else if self.of_the_commit(&group.commit) {
            1
        } else {
            0
        }
    }

    /// Whether `commit` is the one the session was told the set is of: by
    /// the hash vcloud serves, or by the hash the statement names — the
    /// account signed that one, so it stands when vcloud withholds its
    /// own beside a statement of an older deal of the same key. Both are
    /// under the same bound ([`MAX_SET_ANSWERS`]).
    fn of_the_commit(&self, commit: &[u8; 16]) -> bool {
        let hash = hash_of_commit(commit);
        self.set_hash.is_some_and(|h| h == hash) || self.stated.as_ref().is_some_and(|stated| stated.set_hash == hash)
    }

    /// Whether `group` is of the set of the owner ([`Self::standing`]).
    fn registered(&self, group: Group) -> bool {
        self.standing(group) > 0
    }

    /// How many answers kept are not of the shares a statement lists.
    fn unlisted(&self) -> usize {
        self.answers.iter().filter(|a| !a.group.listed).count()
    }

    /// Whether the session was told which set is the owner's.
    fn knows_set(&self) -> bool {
        self.stated.is_some() || self.set_hash.is_some()
    }

    /// The group `share` belongs to: by its header, and apart from every
    /// other of that header when the statement of the account lists it.
    fn group_of(&self, share: &Share) -> Group {
        Group { listed: self.stated.as_ref().is_some_and(|stated| stated.lists(share)), ..Group::of(share) }
    }

    /// Room for an answer of `arriving` from `from` in a full request
    /// (third review, 3; review of the branch, 4): the group not put
    /// together with the fewest distinct indexes goes, the oldest of them
    /// first; with none, and only for a sender new to the request, the
    /// candidate no try took up with the fewest distinct senders, the
    /// oldest first. Never `arriving`, never the set of the owner
    /// ([`Self::registered`]). Whether there is room now.
    fn evict_for(&mut self, arriving: Group, from: &str) -> bool {
        let mut groups: Vec<(Group, usize)> = Vec::new();
        for a in &self.answers {
            let g = a.group;
            if g == arriving
                || self.registered(g)
                || self.candidates.iter().any(|c| c.group == g)
                || groups.iter().any(|(h, _)| *h == g)
            {
                continue;
            }
            groups.push((g, self.indexes_of(g)));
        }
        // The first of the fewest: the order of `answers` is the order they came.
        if let Some((victim, _)) = groups.iter().min_by_key(|(_, n)| *n).copied() {
            self.forget(victim);
            return true;
        }
        if self.answers.iter().any(|a| a.from == from) {
            return false;
        }
        let mut untried: Vec<(Group, usize, usize)> = Vec::new();
        for (at, a) in self.answers.iter().enumerate() {
            let g = a.group;
            if g == arriving || self.registered(g) || untried.iter().any(|(h, _, _)| *h == g) {
                continue;
            }
            if !self.candidates.iter().any(|c| c.group == g && !c.tried) {
                continue;
            }
            untried.push((g, self.senders_of(g), at));
        }
        let Some((victim, _, _)) = untried.iter().min_by_key(|(_, n, at)| (*n, *at)).copied() else {
            return false;
        };
        self.candidates.retain(|c| c.group != victim);
        self.forget(victim);
        true
    }

    /// How many distinct senders answered in `group`.
    fn senders_of(&self, group: Group) -> usize {
        let mut senders: Vec<&str> =
            self.answers.iter().filter(|a| a.group == group).map(|a| a.from.as_str()).collect();
        senders.sort_unstable();
        senders.dedup();
        senders.len()
    }

    /// A group put together becomes a candidate: the set of the owner is
    /// tried first — the shares a statement lists, then a group of the
    /// commit whose hash vcloud keeps — then the newer before the older (a
    /// flood of forged groups comes before the real answers; review of the
    /// branch, S and 4).
    fn add_candidate(&mut self, group: Group, words: Zeroizing<String>) {
        let standing = self.standing(group);
        let at = self.candidates.iter().take_while(|c| self.standing(c.group) > standing).count();
        self.candidates.insert(at, Candidate { group, words, tried: false, newer: false });
    }

    /// The candidate tried next, taken up: no eviction takes it from now.
    fn next_candidate(&mut self) -> Option<&Candidate> {
        let first = self.candidates.first_mut()?;
        first.tried = true;
        Some(first)
    }

    /// How many distinct indexes `group` holds.
    fn indexes_of(&self, group: Group) -> usize {
        let mut indexes: Vec<u8> = self.answers.iter().filter(|a| a.group == group).map(|a| a.share.index).collect();
        indexes.sort_unstable();
        indexes.dedup();
        indexes.len()
    }

    /// The group «Подтвердили n из k» speaks of (third review, 12): the
    /// candidate tried first, else the group with the most distinct
    /// indexes, the first of them.
    fn shown_group(&self) -> Option<Group> {
        if let Some(c) = self.candidates.first() {
            return Some(c.group);
        }
        // The set of the owner leads while it is not together, the listed first.
        let mut best: Option<(Group, (u8, usize))> = None;
        for a in &self.answers {
            let g = a.group;
            let rank = (self.standing(g), self.indexes_of(g));
            if best.is_none_or(|(_, m)| rank > m) {
                best = Some((g, rank));
            }
        }
        best.map(|(g, _)| g)
    }

    /// The people who answered in the shown group, in the order they came,
    /// with the share they sent in it.
    fn shown(&self) -> Vec<Confirmation> {
        let Some(group) = self.shown_group() else {
            return Vec::new();
        };
        self.confirmed
            .iter()
            .filter_map(|c| {
                let a = self.answers.iter().find(|a| a.from == c.npub && a.group == group)?;
                Some(Confirmation {
                    npub: c.npub.clone(),
                    index: a.share.index,
                    forged: c.forged,
                    hybrid: a.hybrid,
                })
            })
            .collect()
    }
}

/// SHA-256 of a commit, as the owner writes it (cloud-api 5.1).
fn hash_of_commit(commit: &[u8; 16]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(commit).into()
}

/// The request of this device, kept by the module between the commands.
#[derive(Default)]
pub struct Sessions {
    current: Mutex<Option<Session>>,
    rounds: Mutex<u64>,
    /// While the proof is worked: the key asked for, the attempts so far,
    /// whether the request is for the lock of this device.
    preparing: Mutex<Option<(String, u64, bool)>>,
    /// The account and the T of a request whose answer never came (row
    /// 153 of the plan): the server may have opened it, and only this T
    /// gives it up. Kept in memory until the next request, which reads
    /// what stands and abandons it first.
    orphan: Mutex<Option<(String, TempKey)>>,
}

fn guard<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn crypto(e: impl std::fmt::Display) -> CloudError {
    CloudError::new(code::CRYPTO, e.to_string())
}

/// The key of an account as typed: 64 hex or `npub1…`, as hex.
pub fn parse_npub(input: &str) -> Result<String, CloudError> {
    let text = input.trim();
    let text = text.strip_prefix("nostr:").unwrap_or(text).to_ascii_lowercase();
    if unhex32(&text).is_some() {
        return Ok(text);
    }
    npub_bech32_to_hex(&text)
        .ok_or_else(|| CloudError::new(words::BAD_NPUB, "type the key of the account: npub1… or 64 hex"))
}

/// The link to a trusted person.
pub fn link_of(npub: &str, code: &str) -> String {
    format!("{LINK_PREFIX}{npub}?c={code}")
}

/// The one who asks, over the seams.
#[derive(Clone)]
pub struct Requester {
    api: Arc<dyn CloudApi>,
    notes: Arc<dyn PeerNotes>,
    sessions: Arc<Sessions>,
    clock: Clock,
    /// The least difficulty worked; the server may ask more (3.4).
    difficulty: u8,
}

impl Requester {
    pub fn new(api: Arc<dyn CloudApi>, notes: Arc<dyn PeerNotes>, sessions: Arc<Sessions>) -> Self {
        Self {
            api,
            notes,
            sessions,
            clock: Arc::new(|| now().unwrap_or(0)),
            difficulty: REQUEST_DIFFICULTY,
        }
    }

    /// The same with another clock and a difficulty of its own: the tests.
    pub fn with(mut self, clock: Clock, difficulty: u8) -> Self {
        self.clock = clock;
        self.difficulty = difficulty;
        self
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Steps 1-3: T, the proof, the request, the code; T listens until the
    /// request expires. An earlier request of this device is forgotten.
    pub async fn start(&self, npub_input: &str) -> Result<RequestView, CloudError> {
        let npub = parse_npub(npub_input)?;
        self.start_as(npub, false).await
    }

    /// [`Requester::start`] from the locked screen of this device: the key
    /// typed must be the account of the device ([`words::NOT_THIS_ACCOUNT`])
    /// and the lock must have the wrap of the 12 words
    /// ([`words::NOT_THIS_LOCK`]), both before anything goes to the server
    /// or to the trusted people. The answer confirms or denies the key
    /// typed; the device never shows whose it is.
    pub async fn start_for_lock(&self, npub_input: &str, lock: &dyn LockOpener) -> Result<RequestView, CloudError> {
        let npub = parse_npub(npub_input)?;
        if !lock.has_words().await? {
            return Err(CloudError::new(words::NOT_THIS_LOCK, "the lock has no wrap under the 12 words"));
        }
        if let Some(own) = lock.account().await? {
            if own != npub {
                return Err(CloudError::new(words::NOT_THIS_ACCOUNT, "the key is not the account of this device"));
            }
        }
        self.start_as(npub, true).await
    }

    async fn start_as(&self, npub: String, for_lock: bool) -> Result<RequestView, CloudError> {
        let npub_bytes = unhex32(&npub).ok_or_else(|| crypto("the key is not 64 hex"))?;
        self.cancel().await;
        *guard(&self.sessions.preparing) = Some((npub.clone(), 0, for_lock));
        let prepared = self.prepare(&npub).await;
        *guard(&self.sessions.preparing) = None;
        let (t, made) = match prepared {
            Ok(done) => done,
            Err(e) => {
                let round = self.next_round();
                *guard(&self.sessions.current) = Some(Session {
                    round,
                    npub,
                    npub_bytes,
                    t: TempKey::generate()?,
                    request_id: String::new(),
                    k: 0,
                    n: 0,
                    created_at: 0,
                    expires_at: 0,
                    code: String::new(),
                    answers: Vec::new(),
                    confirmed: Vec::new(),
                    phase: RequestPhase::Failed,
                    candidates: Vec::new(),
                    error: Some(e.clone()),
                    for_lock,
                    set_hash: None,
                    stated: None,
                    other_sets: 0,
                    auto_misses: 0,
                    refused: Vec::new(),
                    tried: 0,
                });
                return Err(e);
            }
        };
        let t_pub = nip98::temp_pub(&t)?;
        let t_bytes = unhex32(&t_pub).ok_or_else(|| crypto("T is not 64 hex"))?;
        let code = pow::check_code(&t_bytes);
        // T with its one-time post-quantum key: the hybrid answers open.
        let listener = t.again();
        let heard = match self.notes.listen_as(listener).await {
            Ok(heard) => heard,
            Err(e) => {
                // Nothing would hear the answers: the request goes at once
                // (N6 of the second re-review), as in finding 3.
                self.abandon_unused(&made.request_id, &t).await;
                return Err(e);
            }
        };
        // The statement vcloud served is believed only under the signature
        // of the key asked for; any other is as none.
        let stated = made.statement.as_ref().and_then(|statement| match crate::statement::verify(statement, &npub) {
            Ok(stated) => Some(stated),
            Err(why) => {
                eprintln!("cloud: the statement of the set vcloud served is not the account's, the answers are kept as without one: {why}");
                None
            }
        });
        let round = self.next_round();
        let expires_at = made.expires_at;
        *guard(&self.sessions.current) = Some(Session {
            round,
            npub,
            npub_bytes,
            t,
            request_id: made.request_id.clone(),
            k: made.k.unwrap_or(0),
            n: made.n.unwrap_or(0),
            created_at: made.created_at,
            expires_at,
            code,
            answers: Vec::new(),
            confirmed: Vec::new(),
            phase: RequestPhase::Waiting,
            candidates: Vec::new(),
            error: None,
            for_lock,
            set_hash: made.set_hash.as_deref().and_then(unhex32),
            stated,
            other_sets: 0,
            auto_misses: 0,
            refused: Vec::new(),
            tried: 0,
        });
        tokio::spawn(self.clone().hear(round, heard, made.request_id, t_pub, expires_at));
        Ok(self.poll())
    }

    /// A request that cannot go on is abandoned under T (cloud-api 5.5a,
    /// third review, 14): it expires at once with no card, and the person
    /// asks again at once. A vcloud before 0.4.2 knows no `abandon`: the
    /// request expires by itself, and no `close` is sent — that would tell
    /// the owner «восстановлен» of a request that restored nothing.
    async fn abandon_unused(&self, request_id: &str, t: &TempKey) {
        if let Err(e) = self.api.recovery_abandon(request_id, t).await {
            eprintln!("cloud: a request that cannot go on stays open until it expires: {e}");
        }
    }

    /// The request an earlier try may have left open under a T kept in
    /// [`Sessions::orphan`] is read and given up, as
    /// `request_after_replay` of the client does while T is in hand.
    /// Nothing open under that T: T goes. What cannot be read, or an
    /// `abandon` that did not answer (it may have been served: the next
    /// reading tells): T stays for the try after this one.
    async fn give_up_orphan(&self) {
        let Some((npub, t)) = guard(&self.sessions.orphan).take() else {
            return;
        };
        let Ok(t_pub) = nip98::temp_pub(&t) else {
            return;
        };
        let standing = match self.api.recovery_request_get(&npub).await {
            Ok(found) => found.filter(|r| {
                r.temp_pub.as_deref() == Some(t_pub.as_str()) && r.state.as_deref().unwrap_or("open") == "open"
            }),
            Err(e) => {
                eprintln!("cloud: the request of an earlier try was not read, its key is kept: {e}");
                *guard(&self.sessions.orphan) = Some((npub, t));
                return;
            }
        };
        let Some(open) = standing else {
            return;
        };
        if let Err(e) = self.api.recovery_abandon(&open.request_id, &t).await {
            eprintln!("cloud: the request of an earlier try was not given up, its key is kept: {e}");
            *guard(&self.sessions.orphan) = Some((npub, t));
        }
    }

    fn next_round(&self) -> u64 {
        let mut rounds = guard(&self.sessions.rounds);
        *rounds += 1;
        *rounds
    }

    /// The proof and the request: T and what the server answered. T
    /// carries a one-time ML-KEM-768 key, offered on the relays under T's
    /// signature before the server hears of T (decision D16 of
    /// internal/pq-plan.md, cloud-recovery.md 8.7): a trusted device of a
    /// build that reads it seals its answer hybrid to it. Not offered (the
    /// relays took nothing): no request. Offered again once the request is
    /// made, to the term the server gave it and a day more (R3: the
    /// proof of work may take minutes; row 150: our relay hands out no
    /// expired event, so it must not expire while the request lives); not offered again: the request is
    /// closed under T at once (finding 3 of the re-review) and the person
    /// asks anew without waiting for it to expire. A messenger that cannot
    /// offer it asks for classical answers.
    async fn prepare(&self, npub: &str) -> Result<(TempKey, crate::api::RecoveryRequest), CloudError> {
        self.give_up_orphan().await;
        let t = TempKey::generate_with_kem()?;
        let offered_at = self.now();
        let offered = match self.notes.offer_answer_key(&t, offered_at, offered_at + ANSWER_KEY_TTL_SECS).await {
            Ok(()) => true,
            Err(e) if e.is(code::NOT_SUPPORTED) => false,
            Err(e) => return Err(e),
        };
        let challenge = self.api.challenge(Purpose::RecoveryRequest).await?;
        let sessions = self.sessions.clone();
        let pow = crate::activate::solve(
            &challenge,
            self.difficulty,
            move |attempts| {
                if let Some((_, n, _)) = guard(&sessions.preparing).as_mut() {
                    *n = attempts;
                }
            },
            None,
        )
        .await?;
        let made = match self.api.recovery_request(npub, &t, pow).await {
            Ok(made) => made,
            Err(e) => {
                // The request may stand all the same: the answer of the
                // only host left was lost, or the reading after a replay
                // failed. T is the one key that gives it up, so it is
                // kept for the next try (row 153 of the plan); dropped
                // here, the request stood for its thirty minutes and
                // every try met `request_open`.
                *guard(&self.sessions.orphan) = Some((npub.to_string(), t));
                return Err(e);
            }
        };
        if offered {
            // Later than the first, so that it replaces it on every relay.
            let again_at = self.now().max(offered_at + 1);
            if let Err(e) = self.notes.offer_answer_key(&t, again_at, made.expires_at + ANSWER_KEY_MARGIN_SECS).await {
                // The first offer may outlive the request: then it goes on
                // under it, and nothing is closed (N5 of the second
                // re-review). Measured on this device's clock alone.
                let lives = made.expires_at.saturating_sub(made.created_at);
                if offered_at + ANSWER_KEY_TTL_SECS >= self.now() + lives {
                    eprintln!("cloud: the key of the answers was not offered again; the first offer outlives the request: {e}");
                } else {
                    self.abandon_unused(&made.request_id, &t).await;
                    return Err(e);
                }
            }
        }
        Ok((t, made))
    }

    /// Step 8: the answers to T until the key is together or the time is
    /// over, and after it until the session goes (the restore or the
    /// unlock): a classical answer that comes late is counted too (finding
    /// 12 of the re-review). An answer of another request or T, a share of
    /// another owner or not of the form, is dropped; a second answer of one
    /// person is not counted twice.
    async fn hear(
        self,
        round: u64,
        mut heard: mpsc::Receiver<Note>,
        request_id: String,
        t_pub: String,
        expires_at: u64,
    ) {
        let left = Duration::from_secs(expires_at.saturating_sub(self.now()));
        let deadline = tokio::time::Instant::now() + left;
        loop {
            // Looked at now and then: a session that went stops the ears.
            let until = deadline.min(tokio::time::Instant::now() + LISTEN_LOOK);
            let note = match tokio::time::timeout_at(until, heard.recv()).await {
                Ok(Some(note)) => note,
                Ok(None) => return,
                Err(_) if until < deadline => {
                    if !self.listening(round) {
                        return;
                    }
                    continue;
                }
                Err(_) => {
                    self.expire(round);
                    return;
                }
            };
            let Some(answer) = answer_of(&note, &request_id, &t_pub) else {
                continue;
            };
            if self.take(round, answer) {
                return;
            }
        }
    }

    /// Whether the session of `round` still waits for answers or holds the
    /// key not yet used.
    fn listening(&self, round: u64) -> bool {
        guard(&self.sessions.current)
            .as_ref()
            .is_some_and(|s| s.round == round && matches!(s.phase, RequestPhase::Waiting | RequestPhase::Collected))
    }

    /// One answer into the session of `round`; whether to stop listening.
    /// The answers are kept by their group (N4 of the second re-review):
    /// one per sender in a group, two groups of a sender at most,
    /// [`MAX_ANSWERS`] in all with eviction ([`Session::evict_for`]), a
    /// group no larger than its `n` (and than a combine takes). Never a
    /// group found not to be the key (third review, 7). The set of the
    /// owner — the shares the statement of the account lists, each index
    /// once whoever sends it, and any group of the commit whose hash vcloud
    /// keeps — is preferred, never the only one taken (review of the
    /// branch, S): its answers pass a full request, the listed always and
    /// the others up to [`MAX_SET_ANSWERS`] more, and the rest are counted
    /// in [`RequestView::other_sets`]. A share
    /// under the header of the listed ones that is not listed is of a
    /// group of its own (row 122). Any classical share of a sender in a
    /// group after a hybrid one makes the answer classical (N7, third
    /// review 8). A group with `k` of its own distinct indexes is put
    /// together (N8) and becomes a candidate; to a group already put
    /// together only a share its key vouches for is added, past the limits
    /// of the request (a classical answer that came late, finding 12; third
    /// review, 6). The shares are put together outside the lock of the
    /// session (review of the branch, 10).
    fn take(&self, round: u64, mut answer: Answer) -> bool {
        let (group, shares, vouch, answer) = {
            let mut current = guard(&self.sessions.current);
            let Some(s) = current.as_mut().filter(|s| s.round == round) else {
                return true;
            };
            if !matches!(s.phase, RequestPhase::Waiting | RequestPhase::Collected) {
                return true;
            }
            let group = s.group_of(&answer.share);
            answer.group = group;
            if answer.share.npub != s.npub_bytes || s.refused.contains(&group) {
                return false;
            }
            // Any share of this sender under this header without the seal,
            // the same or not, listed or not: theirs left classically at
            // least once (N7; 8). So for a listed share that came once more
            // from anyone: of the shares the account listed each index is
            // one share, whoever sends it.
            if !answer.hybrid {
                for kept in s.answers.iter_mut().filter(|a| a.hybrid) {
                    let theirs = kept.from == answer.from && kept.group.header() == group.header();
                    let the_same = group.listed && kept.group == group && kept.share.index == answer.share.index;
                    if theirs || the_same {
                        kept.hybrid = false;
                        if let Some(c) = s.confirmed.iter_mut().find(|c| c.npub == kept.from) {
                            c.hybrid = false;
                        }
                    }
                }
            }
            // One answer of a sender in a group, and one of an index among
            // the listed: a second sender of a listed share takes no place.
            let held = |a: &Answer| a.from == answer.from || (group.listed && a.share.index == answer.share.index);
            if s.answers.iter().any(|a| a.group == group && held(a)) {
                return false;
            }
            let registered = s.registered(group);
            if s.knows_set() && !registered {
                s.other_sets = s.other_sets.saturating_add(1);
            }
            let in_group = s.answers.iter().filter(|a| a.group == group).count();
            if in_group >= usize::from(group.n).min(shamir::MAX_COMBINE_SHARES) {
                return false;
            }
            let mut shares: Vec<Share> = s
                .answers
                .iter()
                .filter(|a| a.group == group)
                .map(|a| a.share.clone())
                .collect();
            shares.push(answer.share.clone());
            if s.candidates.iter().any(|c| c.group == group) {
                // A hybrid answer more changes nothing for a key together; a
                // classical one its key vouches for is counted past the
                // limits of the request (third review, 6).
                if answer.hybrid {
                    return false;
                }
                (group, shares, true, Some(answer))
            } else {
                let mut groups_of_sender: Vec<Group> = Vec::new();
                for a in s.answers.iter().filter(|a| a.from == answer.from) {
                    let g = a.group;
                    if !groups_of_sender.contains(&g) {
                        groups_of_sender.push(g);
                    }
                }
                if groups_of_sender.len() >= MAX_GROUPS_OF_A_SENDER {
                    return false;
                }
                if s.answers.len() >= MAX_ANSWERS && !s.evict_for(group, &answer.from) {
                    // No room was made. The shares the account listed have
                    // theirs always: one an index, `n` at most. The rest of
                    // the set of the owner passes the limit by one set and
                    // no further: anyone who knows the commit makes groups
                    // of it without end.
                    let room = group.listed || (registered && s.unlisted() < MAX_ANSWERS + MAX_SET_ANSWERS);
                    if !room {
                        return false;
                    }
                }
                s.confirm(&answer, false);
                s.answers.push(answer);
                let mut indexes: Vec<u8> = shares.iter().map(|share| share.index).collect();
                indexes.sort_unstable();
                indexes.dedup();
                if indexes.len() < usize::from(group.k.max(shamir::MIN_THRESHOLD)) {
                    return false;
                }
                (group, shares, false, None)
            }
        };
        let recovered = shamir::combine(&shares);
        let mut current = guard(&self.sessions.current);
        let Some(s) = current.as_mut().filter(|s| s.round == round) else {
            return true;
        };
        if !matches!(s.phase, RequestPhase::Waiting | RequestPhase::Collected) {
            return true;
        }
        if s.refused.contains(&group) {
            return false;
        }
        if vouch {
            let last = shares.len() - 1;
            let Some(answer) = answer else {
                return false;
            };
            let vouched = recovered.is_ok_and(|r| !r.forged.contains(&last));
            let together = s.candidates.iter().any(|c| c.group == group);
            let twice = s.answers.iter().any(|a| a.from == answer.from && a.group == group);
            if vouched && together && !twice {
                s.confirm(&answer, false);
                s.answers.push(answer);
            }
            return false;
        }
        let Ok(recovered) = recovered else {
            return false;
        };
        // The same shares as before the lock went, still kept, the group
        // not a candidate yet.
        let senders: Vec<String> = s
            .answers
            .iter()
            .filter(|a| a.group == group)
            .map(|a| a.from.clone())
            .collect();
        if senders.len() != shares.len() || s.candidates.iter().any(|c| c.group == group) {
            return false;
        }
        for position in &recovered.forged {
            if let Some(bad) = senders.get(*position) {
                if let Some(c) = s.confirmed.iter_mut().find(|c| &c.npub == bad) {
                    c.forged = true;
                }
            }
        }
        s.add_candidate(group, recovered.rk.words());
        s.phase = RequestPhase::Collected;
        false
    }

    /// The time is over with fewer than `k` answers: T is wiped.
    fn expire(&self, round: u64) {
        let mut current = guard(&self.sessions.current);
        if let Some(s) = current.as_mut().filter(|s| s.round == round) {
            if s.phase == RequestPhase::Waiting {
                s.phase = RequestPhase::Expired;
                s.t = TempKey::new(Zeroizing::new([0u8; 32]));
            }
        }
    }

    /// Where the request stands.
    pub fn poll(&self) -> RequestView {
        if let Some((npub, attempts, for_lock)) = guard(&self.sessions.preparing).clone() {
            return RequestView {
                phase: RequestPhase::Preparing,
                npub: Some(npub),
                request_id: None,
                code: None,
                link: None,
                k: 0,
                n: 0,
                created_at: None,
                expires_at: None,
                confirmed: Vec::new(),
                attempts,
                error: None,
                for_lock,
                tried: 0,
                other_sets: 0,
                stated: false,
            };
        }
        let mut current = guard(&self.sessions.current);
        let Some(s) = current.as_mut() else {
            return RequestView {
                phase: RequestPhase::Idle,
                npub: None,
                request_id: None,
                code: None,
                link: None,
                k: 0,
                n: 0,
                created_at: None,
                expires_at: None,
                confirmed: Vec::new(),
                attempts: 0,
                error: None,
                for_lock: false,
                tried: 0,
                other_sets: 0,
                stated: false,
            };
        };
        if s.phase == RequestPhase::Waiting && self.now() >= s.expires_at {
            s.phase = RequestPhase::Expired;
        }
        let open = !matches!(s.phase, RequestPhase::Failed);
        RequestView {
            phase: s.phase,
            npub: Some(s.npub.clone()),
            request_id: open.then(|| s.request_id.clone()),
            code: open.then(|| s.code.clone()),
            link: open.then(|| link_of(&s.npub, &s.code)),
            k: s.k,
            n: s.n,
            created_at: open.then_some(s.created_at),
            expires_at: open.then_some(s.expires_at),
            confirmed: s.shown(),
            attempts: 0,
            error: s.error.clone(),
            for_lock: s.for_lock,
            tried: s.tried,
            other_sets: s.other_sets,
            stated: s.stated.is_some(),
        }
    }

    /// The words of the key once it is together (for the look into the
    /// escrow before the secret of the lock is asked, `restore::peek`).
    pub fn collected_words(&self) -> Result<Zeroizing<String>, CloudError> {
        let mut current = guard(&self.sessions.current);
        let s = current
            .as_mut()
            .ok_or_else(|| CloudError::new(words::REQUEST_STATE, "no request is under way on this device"))?;
        if s.for_lock {
            return Err(for_lock_only());
        }
        if !matches!(s.phase, RequestPhase::Collected | RequestPhase::Restored) {
            return Err(CloudError::new(words::NOT_COLLECTED, "fewer than k people answered"));
        }
        s.next_candidate()
            .map(|c| Zeroizing::new(c.words.to_string()))
            .ok_or_else(|| CloudError::new(words::NOT_COLLECTED, "the key is not together"))
    }

    /// The look into the escrow of [`Self::collected_words`], candidate by
    /// candidate: one whose escrow is not there or is of another account
    /// is dropped and the next is looked at (N4 of the second re-review).
    pub async fn peek_with<T, F, Fut>(&self, look: F) -> Result<T, CloudError>
    where
        F: Fn(Zeroizing<String>, String) -> Fut,
        Fut: std::future::Future<Output = Result<T, CloudError>>,
    {
        let mut misses = 0;
        for _ in 0..MAX_CANDIDATES_PER_TRY {
            self.may_look()?;
            let words = self.collected_words()?;
            let account = self.account()?;
            match look(words.clone(), account).await {
                Err(e) if not_the_key(&e) => {
                    self.looked_wrong();
                    let last = e.clone();
                    misses += usize::from(e.is(crate::escrow::words::NOT_FOUND));
                    self.drop_candidate(&words, e)?;
                    if self.candidates() == 0 || misses >= MAX_MISSES_PER_TRY {
                        return Err(last);
                    }
                }
                Err(e) if e.is(crate::escrow::words::ESCROW_NEWER) => {
                    self.looked_wrong();
                    self.defer_newer(&words, e)?;
                }
                other => return other,
            }
        }
        Err(CloudError::new(words::NOT_COLLECTED, "the candidates tried were not the key; look again"))
    }

    /// Whether the look of the screen, its own, may read the escrow of the
    /// next candidate (second review of the branch, F3): not past
    /// [`MAX_AUTO_MISSES`] for the request, and with the hash of the set
    /// known only the set of the owner — the others on the person's word
    /// ([`Self::finish`]).
    fn may_look(&self) -> Result<(), CloudError> {
        let current = guard(&self.sessions.current);
        let Some(s) = current.as_ref() else {
            return Ok(());
        };
        if s.auto_misses >= MAX_AUTO_MISSES {
            return Err(CloudError::new(
                words::NOT_COLLECTED,
                "the screen looked at enough keys that were not the account's; the restore tries the others",
            ));
        }
        if s.knows_set() && s.candidates.first().is_some_and(|c| !s.registered(c.group)) {
            return Err(CloudError::new(
                words::NOT_COLLECTED,
                "the set of the owner is not together; the restore tries the others",
            ));
        }
        Ok(())
    }

    /// One more candidate the look of the screen found not to be the key.
    fn looked_wrong(&self) {
        if let Some(s) = guard(&self.sessions.current).as_mut() {
            s.auto_misses = s.auto_misses.saturating_add(1);
        }
    }

    /// How many groups put together wait to be tried.
    fn candidates(&self) -> usize {
        guard(&self.sessions.current).as_ref().map_or(0, |s| s.candidates.len())
    }

    /// How many answers the request keeps: what a test of a flood counts.
    #[cfg(test)]
    pub(crate) fn kept(&self) -> usize {
        guard(&self.sessions.current).as_ref().map_or(0, |s| s.answers.len())
    }

    /// Whether `words` are the key of a group put together: what a test
    /// waits for before it tries the candidates.
    #[cfg(test)]
    pub(crate) fn holds_candidate(&self, words: &str) -> bool {
        guard(&self.sessions.current).as_ref().is_some_and(|s| s.candidates.iter().any(|c| c.words.as_str() == words))
    }

    /// The key of the request, 64 hex.
    fn account(&self) -> Result<String, CloudError> {
        guard(&self.sessions.current)
            .as_ref()
            .map(|s| s.npub.clone())
            .ok_or_else(|| CloudError::new(words::REQUEST_STATE, "no request is under way on this device"))
    }

    /// The candidate of `words` is not the key: it goes, its group is
    /// remembered and its answers with the people who answered nothing
    /// else go too (third review, 7). With none left the session waits
    /// again (or is expired), and `why` is the answer.
    fn drop_candidate(&self, words: &str, why: CloudError) -> Result<(), CloudError> {
        let mut current = guard(&self.sessions.current);
        let Some(s) = current.as_mut() else {
            return Err(why);
        };
        let refused: Vec<Group> = s.candidates.iter().filter(|c| c.words.as_str() == words).map(|c| c.group).collect();
        s.candidates.retain(|c| c.words.as_str() != words);
        s.tried = s.tried.saturating_add(1);
        for group in refused {
            if !s.refused.contains(&group) {
                s.refused.push(group);
            }
            s.forget(group);
        }
        if !s.candidates.is_empty() {
            return Ok(());
        }
        if s.phase == RequestPhase::Collected {
            s.phase = if self.now() >= s.expires_at {
                RequestPhase::Expired
            } else {
                RequestPhase::Waiting
            };
        }
        Err(why)
    }

    /// The escrow of the candidate of `words` is of a version this build
    /// does not read (`why`, second review of the branch, F2). Anyone can
    /// put such an object under words of their own, so it is no stop: the
    /// candidate goes behind the others, and `Ok` says another is to be
    /// tried. Of the set whose hash vcloud keeps it is the real key: `why`
    /// at once. One such of another set at most: a second is dropped as not
    /// the key. When nothing else is left: «not together yet» while the
    /// request is open — the real key may still come, and one forged object
    /// must not tell the person to update (round 7 of the review, 8) —
    /// and `why` after.
    fn defer_newer(&self, words: &str, why: CloudError) -> Result<(), CloudError> {
        let only_newer = |s: &Session| s.candidates.iter().all(|c| c.newer);
        let wait = |s: &Session, why: CloudError| {
            if self.now() < s.expires_at {
                CloudError::new(words::NOT_COLLECTED, "only escrows of a newer version so far: the key may still come")
            } else {
                why
            }
        };
        {
            let mut current = guard(&self.sessions.current);
            let Some(s) = current.as_mut() else {
                return Err(why);
            };
            let Some(at) = s.candidates.iter().position(|c| c.words.as_str() == words) else {
                return Err(why);
            };
            let group = s.candidates[at].group;
            if s.registered(group) {
                return Err(why);
            }
            let another = s.candidates.iter().any(|c| c.newer && c.words.as_str() != words);
            if !another {
                let mut candidate = s.candidates.remove(at);
                candidate.newer = true;
                s.candidates.push(candidate);
                return if only_newer(s) { Err(wait(s, why)) } else { Ok(()) };
            }
        }
        self.drop_candidate(words, why.clone())?;
        let current = guard(&self.sessions.current);
        match current.as_ref() {
            Some(s) if only_newer(s) => Err(wait(s, why)),
            _ => Ok(()),
        }
    }

    /// Step 9: the key is together — the restore of §7 with the new secret
    /// of the lock (without the vault when its storage is out of reach and
    /// the person said so), then `close` signed by T; the words once more.
    pub async fn finish(
        &self,
        secret: NewSecret,
        vault: Vault,
        restorer: &dyn Restorer,
    ) -> Result<Recovered, CloudError> {
        // Candidate by candidate (N4 of the second re-review): words whose
        // escrow is not there, or is of another account, are not the key;
        // at most [`MAX_CANDIDATES_PER_TRY`] in one call (third review, 13).
        let (mut tried, mut misses) = (0, 0);
        let (words, request_id, round, answers_classical, restored) = loop {
            let (words, request_id, round, account, answers) = {
                let mut current = guard(&self.sessions.current);
                let s = current
                    .as_mut()
                    .ok_or_else(|| CloudError::new(words::REQUEST_STATE, "no request is under way on this device"))?;
                if s.for_lock {
                    return Err(for_lock_only());
                }
                match s.phase {
                    RequestPhase::Collected | RequestPhase::Restored => {}
                    RequestPhase::Expired => {
                        return Err(CloudError::new(words::REQUEST_EXPIRED, "the request expired"))
                    }
                    _ => return Err(CloudError::new(words::NOT_COLLECTED, "fewer than k people answered")),
                }
                let (words, group) = s
                    .next_candidate()
                    .map(|c| (Zeroizing::new(c.words.to_string()), c.group))
                    .ok_or_else(|| CloudError::new(words::NOT_COLLECTED, "the key is not together"))?;
                (words, s.request_id.clone(), s.round, s.npub.clone(), classical_of(s, Some(group)))
            };
            let answers_classical = answers.any();
            tried += 1;
            match restorer.restore(&words, &account, secret.clone(), vault, answers).await {
                Ok(restored) => break (words, request_id, round, answers_classical, restored),
                Err(e) if not_the_key(&e) => {
                    let last = e.clone();
                    misses += usize::from(e.is(crate::escrow::words::NOT_FOUND));
                    self.drop_candidate(&words, e)?;
                    if tried >= MAX_CANDIDATES_PER_TRY || misses >= MAX_MISSES_PER_TRY {
                        return Err(last);
                    }
                }
                Err(e) if e.is(crate::escrow::words::ESCROW_NEWER) => {
                    let last = e.clone();
                    self.defer_newer(&words, e)?;
                    if tried >= MAX_CANDIDATES_PER_TRY {
                        return Err(last);
                    }
                }
                Err(e) => return Err(e),
            }
        };
        // The restore took its time: the session in place may be another
        // request by now (a new one started over this one, which went with
        // its T). Only the session of the round the words came from is
        // touched, and only its T signs the close of its request, as
        // [`Self::unlock`] does (row 153 of the plan): the T of a later
        // request never closes this one, and a later request is left as it
        // is — waiting, with its T.
        let closed = {
            let t = {
                let mut current = guard(&self.sessions.current);
                current.as_mut().filter(|s| s.round == round).map(|s| {
                    s.candidates.retain(|c| c.words.as_str() == words.as_str());
                    s.phase = RequestPhase::Restored;
                    TempKey::new(Zeroizing::new(*s.t.secret_bytes()))
                })
            };
            match t {
                Some(t) => self.api.recovery_close(&request_id, &t).await.is_ok(),
                None => false,
            }
        };
        // T goes; the words stay for the screen that shows them once.
        if let Some(s) = guard(&self.sessions.current).as_mut().filter(|s| s.round == round) {
            s.t = TempKey::new(Zeroizing::new([0u8; 32]));
        }
        Ok(Recovered {
            restored,
            words: words.to_string(),
            closed,
            answers_classical,
        })
    }

    /// The key is together on a request from the locked screen: the words
    /// open the lock of this device under the new secret (`recover_keep`),
    /// then `close` signed by T, and the session goes with T and the words;
    /// they are returned once, to be written down. A refusal of the lock —
    /// the words do not open it ([`words::NOT_THIS_LOCK`]), a secret it does
    /// not take — leaves the session as it is, nothing closed: another
    /// secret may be tried, or the request cancelled. The lock counts and
    /// pauses its failures as for words typed by hand.
    pub async fn unlock(&self, secret: NewSecret, lock: &dyn LockOpener) -> Result<Unlocked, CloudError> {
        // Candidate by candidate (N4 of the second re-review): words that
        // do not open the lock are not the key; the lock counts them. At
        // most [`MAX_CANDIDATES_PER_TRY`] in one unlock (third review, 13).
        let mut tried = 0;
        let (words, request_id, round, answers) = loop {
            let (words, request_id, round, answers) = {
                let mut current = guard(&self.sessions.current);
                let s = current
                    .as_mut()
                    .ok_or_else(|| CloudError::new(words::REQUEST_STATE, "no request is under way on this device"))?;
                if !s.for_lock {
                    return Err(CloudError::new(words::REQUEST_STATE, "the request on this device is not for its lock"));
                }
                match s.phase {
                    RequestPhase::Collected => {}
                    RequestPhase::Expired => {
                        return Err(CloudError::new(words::REQUEST_EXPIRED, "the request expired"))
                    }
                    _ => return Err(CloudError::new(words::NOT_COLLECTED, "fewer than k people answered")),
                }
                let (words, group) = s
                    .next_candidate()
                    .map(|c| (Zeroizing::new(c.words.to_string()), c.group))
                    .ok_or_else(|| CloudError::new(words::NOT_COLLECTED, "the key is not together"))?;
                (words, s.request_id.clone(), s.round, classical_of(s, Some(group)))
            };
            tried += 1;
            match lock.open(&words, secret.clone()).await {
                Ok(()) => break (words, request_id, round, answers),
                // The last one stays, as a refusal of the lock always
                // left the session: a group put together later is tried
                // after it.
                Err(e) if e.is(words::NOT_THIS_LOCK) && self.candidates() > 1 => {
                    let last = e.clone();
                    self.drop_candidate(&words, e)?;
                    if tried >= MAX_CANDIDATES_PER_TRY {
                        return Err(last);
                    }
                }
                Err(e) => return Err(e),
            }
        };
        let answers_classical = answers.any();
        if answers_classical {
            let rk = veydan_recovery::RecoveryKey::from_words(&words)
                .map_err(|e| CloudError::new(crate::escrow::words::BAD_WORDS, e.to_string()))?;
            let address = crate::escrow::address_of_key(&rk)?;
            drop(rk);
            // The lock is open and the words are as before: what came
            // without the post-quantum seal is written down now (the box
            // `cloud` opens with the lock, not before). A failure does not
            // close the lock again: the mark is tried again until it takes,
            // at once and then in the background (R8), since without it
            // this device would go on writing the secret under the words.
            let mut written = false;
            for attempt in 1..=ANSWERED_TRIES {
                match lock.answered_classically(&address, &answers).await {
                    Ok(()) => {
                        written = true;
                        break;
                    }
                    Err(e) => {
                        eprintln!("cloud: a classical answer was not written down (try {attempt}): {e}");
                        tokio::time::sleep(Duration::from_millis(100 * u64::from(attempt))).await;
                    }
                }
            }
            if !written {
                lock.answered_classically_later(&address, &answers);
            }
        }
        // The lock is open: the session of this round goes, T with it once
        // it signed the close.
        let session = guard(&self.sessions.current).take_if(|s| s.round == round);
        let closed = match &session {
            Some(s) => self.api.recovery_close(&request_id, &s.t).await.is_ok(),
            None => false,
        };
        drop(session);
        Ok(Unlocked {
            words: words.to_string(),
            closed,
            answers_classical,
        })
    }

    /// «Отменить», and a new request over a running one: the request is
    /// forgotten here and given up on the server under T (`abandon`, review
    /// of the branch, 7), as best it goes — a vcloud before 0.4.2 lets it
    /// expire by itself; only the owner's own key may cancel it. T is wiped.
    pub async fn cancel(&self) {
        *guard(&self.sessions.preparing) = None;
        let session = guard(&self.sessions.current).take();
        if let Some(s) = session {
            if !s.request_id.is_empty() && matches!(s.phase, RequestPhase::Waiting | RequestPhase::Collected) {
                self.abandon_unused(&s.request_id, &s.t).await;
            }
        }
    }
}

/// A request from the locked screen ends in [`Requester::unlock`] alone:
/// its words never go to the restore of §7 or to the screen before the
/// lock is open.
fn for_lock_only() -> CloudError {
    CloudError::new(words::REQUEST_STATE, "the request on this device is for its lock")
}

/// How long the one-time key of the answers is offered on the relays
/// before the request is made, when its term is not known yet: the thirty
/// minutes of a request and [`ANSWER_KEY_MARGIN_SECS`]. Once the request
/// is made, its own term and the margin (R3).
const ANSWER_KEY_TTL_SECS: u64 = 30 * 60 + ANSWER_KEY_MARGIN_SECS;

/// How often the ears of a request look whether its session is still
/// there once the key is together (finding 12).
const LISTEN_LOOK: Duration = Duration::from_secs(5);

/// What the key event of the answers outlives the request by: a day (row
/// 150 of the plan). Our relay takes no expired event and drops one at its
/// `expiration`, so to a trusted device an event that ran out is no event
/// at all — and «no event» reads as an asking app of before the key, whose
/// answer leaves under NIP-44 unless the share is of a set all hybrid: the
/// rule «an expired event is never an old app» (R3) cannot fire there. The
/// event therefore never runs out while its request can still be answered:
/// the request lives thirty minutes by vcloud's clock, the event a day
/// more by the relay's, and neither a difference of the clocks nor the
/// wait of the proof of work between the two offers reaches that. It holds
/// a public one-time key under T's signature, nothing that is better
/// forgotten sooner.
const ANSWER_KEY_MARGIN_SECS: u64 = 24 * 3600;

/// The shares of the generation put together that came in a NIP-44 wrap,
/// with the threshold of their set: the shares' own `k` (the least of it
/// and the server's when both are known), not the server's word alone
/// (finding 5 of the re-review). A stale share of another generation is no
/// share of this key.
fn classical_of(s: &Session, group: Option<Group>) -> ClassicalAnswers {
    let Some(group) = group else {
        return ClassicalAnswers {
            indexes: s.answers.iter().filter(|a| !a.hybrid).map(|a| a.share.index).collect(),
            k: s.k,
        };
    };
    let forged = |a: &Answer| s.confirmed.iter().any(|c| c.npub == a.from && c.forged);
    let mut indexes: Vec<u8> = s
        .answers
        .iter()
        .filter(|a| !a.hybrid && a.group == group && !forged(a))
        .map(|a| a.share.index)
        .collect();
    indexes.sort_unstable();
    indexes.dedup();
    ClassicalAnswers {
        indexes,
        k: if s.k == 0 { group.k } else { group.k.min(s.k) },
    }
}

/// A refusal that belongs to the candidate, not to the way to the store:
/// the words put together are not the key of the request (no escrow under
/// them, bytes that do not open or of other parameters, one of another
/// account). A transport or store error stops the try and keeps the
/// candidate (third review, 1). An escrow of a version this build does not
/// read is neither: the candidate goes behind the others
/// ([`Requester::defer_newer`], second review of the branch, F2).
fn not_the_key(e: &CloudError) -> bool {
    use crate::escrow::words as w;
    [w::NOT_FOUND, w::OTHER_ACCOUNT, w::ESCROW_INVALID, w::ESCROW_OTHER_ACCOUNT, w::BAD_WORDS]
        .iter()
        .any(|word| e.is(word))
}

/// The share of a `recovery.answer` to this request and T, with its sealer.
fn answer_of(note: &Note, request_id: &str, t_pub: &str) -> Option<Answer> {
    if note.t != T_ANSWER {
        return None;
    }
    let from = note.from.as_deref()?;
    unhex32(from)?;
    if note.fields.get("request_id")?.as_str()? != request_id
        || note.fields.get("t_pub")?.as_str()? != t_pub
    {
        return None;
    }
    let generation = note.fields.get("generation")?.as_u64()?;
    let bytes = Zeroizing::new(B64.decode(note.fields.get("share")?.as_str()?).ok()?);
    let share = Share::from_bytes(&bytes).ok()?;
    if u64::from(share.generation) != generation {
        return None;
    }
    Some(Answer {
        from: from.to_string(),
        group: Group::of(&share),
        share,
        hybrid: note.hybrid,
    })
}

// ── The app ──────────────────────────────────────────────────────────────

fn stopped(what: &str) -> CloudError {
    CloudError::new(
        code::MESSENGER_STOPPED,
        format!("the messenger gives no {what} in this product"),
    )
}

/// The requester of the app.
fn requester_of<R: Runtime>(app: &AppHandle<R>) -> Result<Requester, CloudError> {
    let notes = veydan_shell::seam::<dyn PeerNotes, _, _>(app).ok_or_else(|| stopped("notes"))?;
    let sessions = app
        .try_state::<Arc<Sessions>>()
        .map(|s| s.inner().clone())
        .ok_or_else(|| CloudError::new(words::REQUEST_STATE, "the module cloud is not set up"))?;
    Ok(Requester::new(crate::client(app), notes, sessions))
}

/// [`Restorer`] of the running app: the restore of C3.
struct AppRestorer(AppHandle);

impl Restorer for AppRestorer {
    fn restore<'a>(
        &'a self,
        words: &'a str,
        account: &'a str,
        secret: NewSecret,
        vault: Vault,
        answers: ClassicalAnswers,
    ) -> SeamFuture<'a, Restored> {
        Box::pin(async move {
            let account = unhex32(account).ok_or_else(|| CloudError::new(words::BAD_NPUB, "the key is not 64 hex"))?;
            crate::recovery::restore_with_words(
                words.to_string(),
                Some(account),
                Some(secret.password),
                secret.kind,
                secret.hint,
                Some(secret.old),
                Some(vault == Vault::Skip),
                answers,
                self.0.clone(),
            )
            .await
        })
    }
}

/// [`LockOpener`] of the running app: the lock of the shell and the key of
/// the messenger's identity, which is not behind the lock.
struct AppLock<R: Runtime>(AppHandle<R>);

impl<R: Runtime> AppLock<R> {
    fn lock(&self) -> Result<tauri::State<'_, veydan_lock::Lock>, CloudError> {
        self.0
            .try_state::<veydan_lock::Lock>()
            .ok_or_else(|| CloudError::new(code::STORAGE, "the app has no lock in place"))
    }
}

impl<R: Runtime> LockOpener for AppLock<R> {
    fn account(&self) -> SeamFuture<'_, Option<String>> {
        Box::pin(async move {
            let signer = veydan_shell::seam::<dyn Signer, _, _>(&self.0).ok_or_else(|| stopped("signer"))?;
            match signer.pubkey().await {
                Ok(npub) => Ok(Some(npub)),
                Err(e) if e.is(code::NO_IDENTITY) => Ok(None),
                Err(e) => Err(e),
            }
        })
    }

    fn has_words(&self) -> SeamFuture<'_, bool> {
        Box::pin(async move { Ok(lock_has_words(self.lock()?.inner()).await) })
    }

    fn open<'a>(&'a self, words: &'a str, secret: NewSecret) -> SeamFuture<'a, ()> {
        Box::pin(async move { open_lock(self.lock()?.inner(), words, secret).await })
    }

    fn answered_classically<'a>(&'a self, address: &'a str, answers: &'a ClassicalAnswers) -> SeamFuture<'a, ()> {
        Box::pin(async move { crate::recovery::answered_classically(&self.0, address, answers).await })
    }

    fn answered_classically_later(&self, address: &str, answers: &ClassicalAnswers) {
        let (app, address, answers) = (self.0.clone(), address.to_string(), answers.clone());
        tauri::async_runtime::spawn(async move {
            // An hour of tries, then the hourly pass of this run (review
            // of the branch, 14).
            for _ in 0..LATER_TRIES {
                tokio::time::sleep(Duration::from_secs(30)).await;
                match crate::recovery::answered_classically(&app, &address, &answers).await {
                    Ok(()) => return,
                    // The box is closed with the lock: no line every 30 s.
                    Err(e) if e.is(code::LOCKED) => {}
                    Err(e) => eprintln!("cloud: a classical answer is still not written down: {e}"),
                }
            }
            crate::recovery::keep_for_settle(&app, &address, &answers);
        });
    }
}

/// Whether `lock` is on and its second wrap is the 12 words.
async fn lock_has_words(lock: &veydan_lock::Lock) -> bool {
    let status = lock.status().await;
    status.enabled && status.recovery_version == Some(veydan_lock::RECOVERY_VERSION_WORDS)
}

/// `Lock::recover_keep` in the words of this module: words that do not
/// open the second wrap are [`words::NOT_THIS_LOCK`].
async fn open_lock(lock: &veydan_lock::Lock, words: &str, secret: NewSecret) -> Result<(), CloudError> {
    match lock.recover_keep(words, secret.password, secret.kind, secret.hint).await {
        Ok(()) => Ok(()),
        Err(veydan_lock::Error::RecoveryInvalid) => Err(CloudError::new(
            words::NOT_THIS_LOCK,
            "the words do not open the lock of this device",
        )),
        Err(e) => Err(crate::restore::lock_error(e)),
    }
}

/// «Через доверенных людей» → the key of the account: the proof, the
/// request, the code and the link; T listens. `lock`: asked from the
/// locked screen of this device, for its lock ([`Requester::start_for_lock`]).
#[tauri::command]
pub async fn cloud_recover_start<R: Runtime>(
    npub: String,
    lock: Option<bool>,
    app: AppHandle<R>,
) -> Result<RequestView, CloudError> {
    let requester = requester_of(&app)?;
    if lock == Some(true) {
        requester.start_for_lock(&npub, &AppLock(app.clone())).await
    } else {
        requester.start(&npub).await
    }
}

/// Where the request stands: the count of the people who confirmed.
#[tauri::command]
pub async fn cloud_recover_poll<R: Runtime>(app: AppHandle<R>) -> Result<RequestView, CloudError> {
    Ok(requester_of(&app)?.poll())
}

/// The key is together: whether the account has a lock, read from the
/// escrow before anything is written, so the secret is asked only then.
#[tauri::command]
pub async fn cloud_recover_peek(app: AppHandle) -> Result<crate::restore::Peeked, CloudError> {
    requester_of(&app)?
        .peek_with(|words, account| {
            let app = app.clone();
            async move {
                let account = unhex32(&account).ok_or_else(|| CloudError::new(words::BAD_NPUB, "the key is not 64 hex"))?;
                // Boxed: the peek grew with the leave of a vault before (F12) and
                // the note of an own read (F6), past the stack of the bridge thread.
                Box::pin(crate::recovery::restore_peek(words.to_string(), Some(account), app)).await
            }
        })
        .await
}

/// The key is together: the restore of §7 with the new secret of the
/// lock, `close`, the words once more. `without_vault` is the person's
/// answer to `vault_unreachable`.
#[tauri::command]
pub async fn cloud_recover_finish(
    password: Option<String>,
    kind: Option<String>,
    hint: Option<String>,
    old: Option<bool>,
    without_vault: Option<bool>,
    app: AppHandle,
) -> Result<Recovered, CloudError> {
    let requester = requester_of(&app)?;
    requester
        .finish(
            NewSecret {
                password: password.unwrap_or_default().trim().to_string(),
                kind,
                hint,
                old: old == Some(true),
            },
            Vault::of(without_vault),
            &AppRestorer(app.clone()),
        )
        .await
}

/// The key is together on a request from the locked screen: the lock of
/// this device opens under the new secret, the request is closed, the 12
/// words come back once to be written down.
#[tauri::command]
pub async fn cloud_recover_unlock<R: Runtime>(
    password: String,
    kind: Option<String>,
    hint: Option<String>,
    app: AppHandle<R>,
) -> Result<Unlocked, CloudError> {
    let requester = requester_of(&app)?;
    let secret = NewSecret {
        password: password.trim().to_string(),
        kind,
        hint,
        old: false,
    };
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move { requester.unlock(secret, &AppLock(app.clone())).await }).await
}

/// «Отменить»: the request is forgotten here.
#[tauri::command]
pub async fn cloud_recover_cancel<R: Runtime>(app: AppHandle<R>) -> Result<(), CloudError> {
    requester_of(&app)?.cancel().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, Value};

    #[test]
    fn a_key_is_read_as_hex_or_npub_and_the_link_is_written() {
        let hex = "ab".repeat(32);
        assert_eq!(parse_npub(&format!(" {} ", hex.to_ascii_uppercase())).expect("hex"), hex);
        assert_eq!(
            parse_npub("npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg").expect("npub"),
            "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e"
        );
        assert_eq!(parse_npub("nobody").err().map(|e| e.code).as_deref(), Some(words::BAD_NPUB));
        assert_eq!(link_of(&hex, "AB7K-2QZD-9MXP"), format!("veydan://recover/{hex}?c=AB7K-2QZD-9MXP"));
    }

    #[test]
    fn an_answer_is_taken_only_for_this_request_and_t() {
        let rk = veydan_recovery::RecoveryKey::generate().expect("rk");
        let owner = [0x3f; 32];
        let shares = shamir::split(&rk, &owner, 2, 2, 3).expect("split");
        let t_pub = "ab".repeat(32);
        let note = |request_id: &str, t: &str, generation: u64, share: &Share| {
            let mut fields = Map::new();
            fields.insert("request_id".into(), Value::String(request_id.into()));
            fields.insert("t_pub".into(), Value::String(t.into()));
            fields.insert("generation".into(), Value::from(generation));
            fields.insert("share".into(), Value::String(B64.encode(share.to_bytes().as_slice())));
            let mut n = Note::new(T_ANSWER, fields);
            n.from = Some("cd".repeat(32));
            n
        };
        assert!(answer_of(&note("9c", &t_pub, 2, &shares[0]), "9c", &t_pub).is_some());
        assert!(answer_of(&note("9d", &t_pub, 2, &shares[0]), "9c", &t_pub).is_none());
        assert!(answer_of(&note("9c", &"ef".repeat(32), 2, &shares[0]), "9c", &t_pub).is_none());
        assert!(answer_of(&note("9c", &t_pub, 3, &shares[0]), "9c", &t_pub).is_none(), "the generation lies");
        let mut other = note("9c", &t_pub, 2, &shares[0]);
        other.t = "device.link".into();
        assert!(answer_of(&other, "9c", &t_pub).is_none());
        let mut nobody = note("9c", &t_pub, 2, &shares[0]);
        nobody.from = None;
        assert!(answer_of(&nobody, "9c", &t_pub).is_none());
    }

    /// The lock of a device, closed, whose second wrap is the 12 words: the
    /// words of another key do not open it and count as a failure; its own
    /// open it under the new secret and stay.
    #[tokio::test]
    async fn the_words_open_the_lock_of_this_device_and_stay() {
        use veydan_core::{db, Schema};
        let dir = tempfile::tempdir().expect("dir");
        let schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, schema]).await.expect("db");
        let lock = veydan_lock::Lock::new(pool.clone());
        lock.open_default().await.expect("open");
        assert!(!lock_has_words(&lock).await, "no lock yet");
        let words = lock.set(Some("4821".into()), None, Some("pin".into()), None).await.expect("set").expect("words");
        assert!(lock_has_words(&lock).await);
        lock.lock();
        let secret = |p: &str| NewSecret { password: p.into(), kind: Some("pin".into()), hint: None, old: false };

        let other = veydan_recovery::RecoveryKey::generate().expect("rk").words().to_string();
        let e = open_lock(&lock, &other, secret("1357")).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(words::NOT_THIS_LOCK));
        assert!(lock.is_locked().await);
        let e = open_lock(&lock, &words, secret("12")).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::BAD_REQUEST), "a PIN too short");
        assert!(lock.is_locked().await);

        open_lock(&lock, &words, secret("1357")).await.expect("opened");
        assert!(!lock.is_locked().await);
        lock.lock();
        lock.unlock("1357").await.expect("the new PIN");
        assert!(lock_has_words(&lock).await, "the words stay");
        lock.recovery_check(&words).await.expect("the same words");
        pool.close().await;
    }

    /// Review of the branch, 15: an escrow of a newer app under the words
    /// stops the try and keeps the candidate.
    #[test]
    fn a_newer_escrow_is_not_a_key_refused() {
        assert!(!not_the_key(&CloudError::new(crate::escrow::words::ESCROW_NEWER, "")));
        assert!(not_the_key(&CloudError::new(crate::escrow::words::NOT_FOUND, "")));
    }

    #[tokio::test]
    async fn without_the_seams_the_commands_say_so() {
        let app = tauri::test::mock_app();
        let e = cloud_recover_start("ab".repeat(32), None, app.handle().clone()).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::MESSENGER_STOPPED));
        let e = cloud_recover_unlock("4821".into(), None, None, app.handle().clone()).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::MESSENGER_STOPPED));
        let e = cloud_recover_poll(app.handle().clone()).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::MESSENGER_STOPPED));
        let e = cloud_recover_cancel(app.handle().clone()).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::MESSENGER_STOPPED));
        let json = serde_json::to_value(RequestPhase::Collected).expect("json");
        assert_eq!(json, "collected");
    }
}
