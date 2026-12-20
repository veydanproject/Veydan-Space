// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What the service asks of the relays of its channels
//! (internal/communities-stage1.md §7, row 1.3; internal/communities-wire.md
//! §3–§8): the live subscriptions of every channel this device follows,
//! the catch-up after a start from where each kind of event was heard
//! last (`cm_sync`), and the pages of the feed and of a thread that the
//! database does not hold yet.
//!
//! Everything goes out as `Outbound::Subscribe` / `Outbound::Sync` with
//! `Scope::Channel`: which relays that is, is the host's to resolve (the
//! relays of the channel, `ChannelService::relays`). What the relays send
//! back comes in through `on_event` like everything else.

use crate::db::{self, channels::ChannelRow, content::MessageRow};
use crate::roles::Role;
use crate::service::{ChannelService, MEMBERSHIP_DISBANDED, MEMBERSHIP_JOINED, MEMBERSHIP_LEFT};
use crate::state::SCOPE_EVERYONE;
use crate::wire;
use messenger_core::outbound::{Filter, SyncItem};
use messenger_core::{Envelope, EventId, MessengerError, Outbound, PubKey, Result, Scope, SubId, TextFormat, Timestamp};
use messenger_richtext::md;
/// A block of a Markdown text, as the messenger's chats have it.
pub use messenger_richtext::md::MdBlock;

/// The blocks of words written in Markdown, as a page of the feed gets them
/// (`FeedItem::rich`); `None` when they are too long or too many pieces to
/// be shown as Markdown, and are shown as plain text.
pub fn rich_of(text: &str) -> Option<Vec<MdBlock>> {
    md::parse(text)
}
use nostr::key::Keys;
use serde::{Deserialize, Serialize};

/// Live subscriptions start this far back: the clocks of the writers.
pub const LIVE_MARGIN_SECS: i64 = 600;
/// NIP-59 dates a gift wrap up to two days back: notes are asked for from
/// that far before what was heard.
pub const WRAP_MARGIN_SECS: i64 = 2 * 24 * 3600;
/// The notes to a key paged in a run are paged again by a later round of
/// it only this long after (`catch_up_round`): what came meanwhile, the
/// live subscription brought. Counted from when the set was asked, by a
/// round that went on to owe nothing (`notes_caught`) or by the round still
/// under way, which asks the rest of it itself (`NoteRound::sets`).
pub const NOTES_RECATCH_SECS: i64 = 600;
/// The route of my own relays: a `Scope::Channel` of this id, which no
/// channel has, is resolved by the host to the relays the notes to me are
/// listened to on outside every channel (the module's `own_notes`). Their
/// past is paged with the catch-up, as a channel's notes are: a live
/// subscription that brought it came back with two days of wraps every
/// time it went out, ahead of everything live (живой запуск 2026-10-23).
pub const OWN_ROUTE: &str = "";
/// A page of the feed or of a thread when the caller names none.
pub const PAGE: i64 = 20;
/// The same page of a channel is asked of the relays again only this long
/// after.
pub const PAGE_REASK_SECS: i64 = 60;
/// How many of the newest sealed events held are named to the relays as
/// held when a page is asked for.
pub const LOCAL_ITEMS: i64 = 2000;
/// The largest page the relays are asked for.
pub const MAX_PAGE: i64 = 200;

/// The most events one page of a catch-up asks for: below what relays
/// cap a page at (strfry 500), so that a page that comes back full is
/// known to be cut, and the next one is asked for.
pub const CATCH_UP_LIMIT: i64 = 200;
/// A round of catch-up that came back short counts as whole only this
/// long after it started: a run that ended before its pages were read
/// leaves the cursor where it was.
pub const ROUND_SETTLE_SECS: i64 = 60;

/// The most events a round of catch-up of one part keeps as counted
/// (`PageSeen`): past it a copy counts again.
const MAX_PAGE_SEEN: usize = 100_000;

/// The most wraps a window of the notes names to the relays as held (a
/// round that holds wraps of its key, `NoteRound`). A window asks for its
/// held and `NOTES_WINDOW_NEW` more (`limit`), at most 480: below what
/// relays cap the answer of a REQ at (strfry, vrelay: 500), so that a relay
/// that answers by a REQ (no NIP-77 there, a run refused or cut on the
/// probe) hands its whole window, of which the pool drops what was named.
/// A relay keeps to the `limit` in a reconciliation too (vrelay, nostr-sdk's
/// own relay: the newest of the filter), so the window is what keeps both
/// ways whole, not a page of the newest.
pub const NOTES_WINDOW_HELD: usize = 380;
/// How many wraps of a window it did not name, heard from a catch-up, mean
/// the relay may have cut it: the window asks for `held + NOTES_WINDOW_NEW`,
/// so a relay that cut it handed at least this many it does not hold. Then
/// its span is asked again naming them too, in windows of its own
/// (`NoteRound::heard`). Fewer: the relay held no more than it handed. It
/// is also the most a run of NIP-77 hands through nostr-sdk 0.45: its
/// `sync` fetches the first 100 it found missing and stops (the pool takes
/// the run as whole), so a run that found more is one that was cut.
pub const NOTES_WINDOW_NEW: usize = 100;
/// How many wraps a window did not name, heard from a catch-up, have its
/// span asked again (`NoteRound::heard`): any. By a REQ the relay hands the
/// newest `held + NOTES_WINDOW_NEW` of the window, so fewer than
/// `NOTES_WINDOW_NEW` new mean it held no more; but a run of NIP-77 through
/// the pool hands only the first batch of what the relay found missing
/// (nostr-sdk 0.45.7: the run returns when the second batch was asked,
/// before its events came, and the pool counts what the run counted), any
/// number from 1 up, never 0 when anything was missing. So a window is done
/// only when an answer brought nothing it did not name. The pool now asks
/// by ids what a run named and did not bring (`sync_down`, `remote`), so a
/// run through it is whole and `NOTES_WINDOW_NEW` here would save a run a
/// window; 1 is kept as the side that loses nothing whatever a relay or a
/// pool hands.
const NOTES_WINDOW_AGAIN: usize = 1;
/// How long the span of a window found cut waits for the stream to read what
/// came before it (`ChannelService::note_cut_asks`); past it, it is asked
/// anyway (what came twice is read twice, nothing is missed).
const NOTE_CUT_SETTLE: std::time::Duration = std::time::Duration::from_secs(20);
/// The most wraps of this run kept as held (`HeardWraps`), as
/// `ForeignWraps::MAX`: past it the oldest by date go, and a relay hands
/// them again (read and dropped as before, nothing lost).
const MAX_HEARD_WRAPS: usize = 50_000;
/// The most windows of a round of the notes to a key: past them a cut
/// window asks for nothing more, said (a guard; a round needs a window for
/// every `NOTES_WINDOW_NEW` wraps the relays held beyond what was named).
const MAX_NOTE_WINDOWS: usize = 10_000;

fn id_bytes(id: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    hex::decode_to_slice(id, &mut out).ok()?;
    Some(out)
}

/// The gift wraps of this run that a relay need never hand again, by the
/// key of their `#p` and their date (`ChannelService::heard_wraps`): those
/// set aside as not the channels' (`foreign`, named only while
/// `foreign_wraps` still holds them) and those a keeper took. The notes of
/// the channels to me are not among them: a note read before its journal
/// came, or before a role it waits for, is read again by the next round,
/// as it always was.
#[derive(Debug, Default)]
pub(crate) struct HeardWraps {
    by_key: std::collections::HashMap<String, std::collections::BTreeMap<(i64, [u8; 32]), bool>>,
    len: usize,
}

impl HeardWraps {
    pub(crate) fn insert(&mut self, key: &str, id: &str, at: i64, foreign: bool) {
        let Some(id) = id_bytes(id) else { return };
        if key.is_empty() {
            return;
        }
        if self.by_key.entry(key.to_string()).or_default().insert((at, id), foreign).is_none() {
            self.len += 1;
        }
        while self.len > MAX_HEARD_WRAPS {
            // The oldest of the key that holds the most: the least likely
            // to be in a window again.
            let Some(most) = self.by_key.iter().max_by_key(|(_, s)| s.len()).map(|(k, _)| k.clone()) else { break };
            let Some(set) = self.by_key.get_mut(&most) else { break };
            if set.pop_first().is_some() {
                self.len -= 1;
            }
            if set.is_empty() {
                self.by_key.remove(&most);
            }
        }
    }

    /// The wraps to `key` dated `lo ..= hi` (no `hi`: to now), newest
    /// first, with whether each was set aside as foreign.
    fn window(&self, key: &str, lo: i64, hi: Option<i64>) -> Vec<(i64, [u8; 32], bool)> {
        let Some(set) = self.by_key.get(key) else { return Vec::new() };
        let lo = (lo, [0u8; 32]);
        let hi = (hi.unwrap_or(i64::MAX), [0xffu8; 32]);
        set.range(lo..=hi).rev().map(|((at, id), f)| (*at, *id, *f)).collect()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

/// A sender of asks of a catch-up under way (`ChannelService::notes_sending`).
pub struct NotesSending(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for NotesSending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One window of a round of the notes to a key: what it named to the relays
/// as held, the wraps of it heard from a catch-up that it did not, and
/// whether it was found cut (then asked again, and counts no more).
#[derive(Debug)]
struct NoteWindow {
    lo: i64,
    hi: Option<i64>,
    held: std::collections::HashMap<[u8; 32], i64>,
    counted: std::collections::HashMap<[u8; 32], i64>,
    cut: bool,
}

impl NoteWindow {
    fn ask(&self, key: &str, scope: Scope) -> Outbound {
        let mut filter = note_filter(key);
        filter["since"] = serde_json::json!(self.lo.max(0));
        if let Some(hi) = self.hi {
            filter["until"] = serde_json::json!(hi);
        }
        filter["limit"] = serde_json::json!(self.held.len() + NOTES_WINDOW_NEW);
        let local = self.held.iter().filter_map(|(id, at)| Some(SyncItem { id: EventId::parse(&hex::encode(id))?, created_at: Timestamp(*at) })).collect();
        Outbound::Sync { scope, filter: Filter(filter), local }
    }
}

/// The windows `lo ..= hi` is asked in, newest first, each naming at most
/// `NOTES_WINDOW_HELD` of `held` (newest first, all within it): one window
/// down to `lo` when they are no more, else windows that meet one second
/// apart. The wraps of one second stay in one window; a second that holds
/// more than `NOTES_WINDOW_HELD` of them is a window of its own.
fn note_windows(held: &[(i64, [u8; 32], bool)], lo: i64, hi: Option<i64>) -> Vec<NoteWindow> {
    let window = |lo: i64, hi: Option<i64>, items: &[(i64, [u8; 32], bool)]| NoteWindow {
        lo,
        hi,
        held: items.iter().map(|(at, id, _)| (*id, *at)).collect(),
        counted: std::collections::HashMap::new(),
        cut: false,
    };
    let mut out = Vec::new();
    let (mut hi, mut i) = (hi, 0usize);
    loop {
        let rest = &held[i..];
        if rest.len() <= NOTES_WINDOW_HELD {
            out.push(window(lo, hi, rest));
            return out;
        }
        // The window ends above the second of the last it may name, unless
        // that second is the newest of what is left: then it is that
        // second alone, whatever it holds.
        let edge = rest[NOTES_WINDOW_HELD - 1].0;
        let from = if hi.is_some_and(|h| edge >= h) || rest[0].0 == edge { edge } else { edge + 1 };
        let n = rest.iter().take_while(|(at, ..)| *at >= from).count();
        out.push(window(from, hi, &rest[..n]));
        if from <= lo {
            return out;
        }
        hi = Some(from - 1);
        i += n;
    }
}

/// A round of the notes to a key that names what this run holds of them
/// (`HeardWraps`): its windows, every window asked of every set of relays
/// of the round. A relay answers a window with what it holds of it that
/// was not named, at most `NOTES_WINDOW_NEW` more than was: once that many
/// came, it may hold more, and its span is asked again naming what it named
/// and every wrap of it that came, not below the oldest that came: a run of
/// NIP-77 hands what it found in no order, and nostr-sdk 0.45 fetches only
/// the first 100 of them (see `NOTES_WINDOW_NEW`). The span is asked again
/// only once the stream read what came before (`ChannelService::
/// note_cut_asks`, a settle marker): asked at the hundredth, the rest of
/// the same answer (a REQ hands up to `limit`, all of it beyond the named
/// when they are older) came a second time, and its copies cut the windows
/// asked again — 14 000 handed for 1500 in the model of the tests. Each
/// window is asked once and a span asked again names at least
/// `NOTES_WINDOW_NEW` more than before, so the rule ends: when every window
/// came back with fewer.
/// A round that holds nothing of the key (`paged`) has no windows: it pages
/// as before, and keeps here only the sets of relays it asked, which the
/// page before a full page is asked of (`heard`).
///
/// One round of a key at a time, and it is never replaced while it owes
/// anything (`ChannelService::note_round_owes`): a later catch-up of the key
/// joins it (its windows, or its first page, asked of the sets that catch-up
/// adds), so what it still owes on the sets it asked (the pages before, the
/// spans found cut) stays its own. Only a round that owes nothing closes:
/// the cursor of the key moves and its sets are marked caught
/// (`close_note_round`).
#[derive(Debug, Default)]
pub(crate) struct NoteRound {
    paged: bool,
    /// Where the round asks from (`open_round`): a catch-up that joins it
    /// asks from there too.
    since: Option<i64>,
    scopes: Vec<Scope>,
    /// The sets of relays the round asked (`notes_key`), each with when it
    /// was asked last: a catch-up skips a set asked less than
    /// `NOTES_RECATCH_SECS` ago (the round asks the rest of it itself), and
    /// they are marked caught with these dates once the round closes.
    sets: std::collections::HashMap<(String, Vec<String>), i64>,
    /// When the round last asked anything (opened, joined, a page before a
    /// full one, the spans found cut taken): it owes for `ROUND_SETTLE_SECS`
    /// after, the time for what was asked to come and be read.
    last_ask: i64,
    /// The connections were forgotten (`forget_caught`) since the round
    /// asked its sets: what it asked may have been lost with a socket, so it
    /// owes until a catch-up asks them again.
    forgotten: bool,
    windows: Vec<NoteWindow>,
    asked: std::collections::HashSet<(i64, Option<i64>, usize)>,
    /// The windows found cut whose span is not asked again yet (indices of
    /// `windows`, which only grows).
    pending: Vec<usize>,
}

/// The rounds of the notes a catch-up met, by part: where each asks from,
/// and the sets (`Scope`s) asked in this catch-up.
type NoteRounds = std::collections::BTreeMap<String, (Option<i64>, Vec<Scope>)>;

impl NoteRound {
    /// The round joined by a catch-up: its windows made anew over its span,
    /// naming every wrap of it this run holds now (`held`) and every one its
    /// windows counted, in place of those it had; the sets they are to be
    /// asked of beside the one joining. The windows it had named what was
    /// held when they were made, and each was asked once more on every join:
    /// the window of a round before and the span of it asked again were
    /// both asked together, neither naming what the other brought, and a
    /// wrap came once for each (the real pool, a relay connected anew three
    /// times in a minute). Now each span of the round is in one window and
    /// asked once. The spans found cut and not asked yet are in the new
    /// windows, and so is what the pages of a round that paged still owed:
    /// then the windows go to every set the round asked. Nothing held and
    /// nothing counted: a round that pages goes on paging.
    fn rewindow(&mut self, held: &[(i64, [u8; 32], bool)], lo: i64) -> Vec<Scope> {
        let mut named: Vec<(i64, [u8; 32], bool)> = held.to_vec();
        for w in &self.windows {
            named.extend(w.counted.iter().map(|(id, at)| (*at, *id, false)));
        }
        named.retain(|(at, ..)| *at >= lo);
        named.sort_by_key(|(at, id, _)| std::cmp::Reverse((*at, *id)));
        named.dedup_by_key(|(at, id, _)| (*at, *id));
        if named.is_empty() {
            return Vec::new();
        }
        let owed = self.paged || !self.pending.is_empty();
        let windows = note_windows(&named, lo, None);
        self.asked = windows.iter().map(|w| (w.lo, w.hi, w.held.len())).collect();
        self.windows = windows;
        self.pending.clear();
        self.paged = false;
        if owed { self.scopes.clone() } else { Vec::new() }
    }

    /// Whether the round still owes something by what it holds itself: a
    /// span found cut not asked yet, an ask too recent to have come and been
    /// read, or what the connections lost. The service adds what it holds
    /// (`ChannelService::note_round_owes`).
    fn owes(&self, now: i64) -> bool {
        self.forgotten || !self.pending.is_empty() || now < self.last_ask || now - self.last_ask < ROUND_SETTLE_SECS
    }

    /// A wrap of a catch-up heard: counted by every window it is in and did
    /// not name (a cut one too: what it counts is named when its span is
    /// asked again); whether it found a window cut.
    fn heard(&mut self, id: [u8; 32], at: i64) -> bool {
        let mut cut = false;
        for (i, w) in self.windows.iter_mut().enumerate() {
            if at < w.lo || w.hi.is_some_and(|h| at > h) || w.held.contains_key(&id) || w.counted.insert(id, at).is_some() {
                continue;
            }
            if !w.cut && w.counted.len() >= NOTES_WINDOW_AGAIN {
                w.cut = true;
                self.pending.push(i);
                cut = true;
            }
        }
        cut
    }

    /// The spans of the windows found cut, taken, each with what its window
    /// named and counted; the round owes for what they ask from `now`.
    #[allow(clippy::type_complexity)]
    fn take_cut(&mut self, now: i64) -> Vec<(i64, Option<i64>, Vec<(i64, [u8; 32], bool)>)> {
        if !self.pending.is_empty() {
            self.last_ask = now;
        }
        std::mem::take(&mut self.pending)
            .into_iter()
            .filter_map(|i| self.windows.get(i))
            .map(|w| (w.lo, w.hi, w.held.iter().chain(w.counted.iter()).map(|(id, at)| (*at, *id, false)).collect()))
            .collect()
    }

    /// `windows` put in, each not asked yet; their asks of every set of
    /// relays of the round.
    fn add(&mut self, key: &str, windows: Vec<NoteWindow>) -> Vec<Outbound> {
        let mut out = Vec::new();
        for w in windows {
            if self.windows.len() >= MAX_NOTE_WINDOWS || !self.asked.insert((w.lo, w.hi, w.held.len())) {
                continue;
            }
            out.extend(self.scopes.iter().map(|s| w.ask(key, s.clone())));
            self.windows.push(w);
        }
        out
    }
}

/// What a round of catch-up of a part has counted toward its pages: the
/// ids, and the `until` of the page asked for last, whose oldest second
/// comes again in it (`until` takes it in) and counts there once, as the
/// relay counts it (`again`).
#[derive(Debug, Default)]
pub(crate) struct PageSeen {
    ids: std::collections::HashSet<String>,
    until: Option<i64>,
    again: std::collections::HashSet<String>,
}

pub(crate) fn catch_up_limit() -> i64 {
    #[cfg(test)]
    if let Some(n) = CATCH_UP_LIMIT_TEST.with(|c| c.get()) {
        return n;
    }
    CATCH_UP_LIMIT
}

#[cfg(test)]
thread_local! {
    pub(crate) static CATCH_UP_LIMIT_TEST: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

pub const PART_JOURNAL: &str = "journal";
pub const PART_CARD: &str = "card";
pub const PART_EPOCHS: &str = "epochs";
pub const PART_SNAPSHOTS: &str = "snapshots";
pub const PART_FEED: &str = "feed";
pub const PART_NOTES: &str = "notes";
pub const PART_HEARTBEAT: &str = "heartbeat";
/// «Typing» under the posts (`wire::KIND_TYPING`): live only, never
/// paged, no cursor (`part_of` says nothing of it).
pub const PART_TYPING: &str = "typing";
/// How far back the live subscription of «typing» looks: a relay keeps
/// none, the margin only covers the clocks.
const TYPING_MARGIN_SECS: i64 = 60;

/// The longest subscription id a relay takes (NIP-01; strfry's
/// `MAX_SUBID_SIZE`): a longer one is answered `CLOSED` («bad req: invalid
/// subscription id length») after the pool sent the REQ, so the pool
/// counts it as taken and nothing of it ever comes.
pub const MAX_SUB_ID: usize = 64;

/// How many hex digits of the SHA-256 of a channel's id name it in the
/// id of a subscription, and of a key in that of its notes.
const SUB_TAG_HEX: usize = 24;
const SUB_KEY_HEX: usize = 20;

/// The id of a subscription of a channel: one per kind of event,
/// `channel:<tag>:<part>`, `<tag>` the first hex digits of the SHA-256 of
/// the channel's id (empty for none: the notes to me outside every
/// channel, `channel::notes`). Never longer than `MAX_SUB_ID`: with the
/// channel's id itself it was 77 to 142 bytes, strfry closed every one,
/// and nothing of a channel came live, only by the catch-up (живой запуск
/// 2026-10-23: a reader's comment never reached the owner's phone). A
/// digest, not a prefix of the id: whoever makes a channel chooses its
/// id, and one made to share another's prefix would take its place.
pub fn sub_id(community_id: &str, part: &str) -> SubId {
    let tag = if community_id.is_empty() { String::new() } else { crate::blobs::sha256_hex(community_id.as_bytes())[..SUB_TAG_HEX].to_string() };
    SubId(format!("channel:{tag}:{part}"))
}

fn scope(community_id: &str) -> Scope {
    Scope::Channel { id: community_id.to_string() }
}

/// The filters of a channel by what this device is in it: the journal,
/// the card, the epochs and the snapshots always; the feed only for a
/// member. The notes go by `note_filter`, one key each.
fn filters(community_id: &str, member: bool) -> Vec<(&'static str, serde_json::Value)> {
    let mut out = vec![
        (PART_JOURNAL, serde_json::json!({ "kinds": [wire::KIND_JOURNAL], "#h": [community_id] })),
        (PART_CARD, serde_json::json!({ "kinds": [wire::KIND_CARD], "#d": [community_id] })),
        (PART_EPOCHS, serde_json::json!({ "kinds": [wire::KIND_EPOCH], "#h": [community_id] })),
        (PART_SNAPSHOTS, serde_json::json!({ "kinds": [wire::KIND_SNAPSHOT], "#h": [community_id] })),
        (PART_HEARTBEAT, serde_json::json!({ "kinds": [wire::KIND_HEARTBEAT], "#d": [community_id] })),
    ];
    if member {
        out.push((PART_FEED, serde_json::json!({ "kinds": [wire::KIND_CONTENT], "#h": [community_id], "#c": [wire::CHANNEL_FEED] })));
    }
    out
}

/// The notes to one key (stage 1: on the relays of the channel, wire §7).
/// One key a filter: a relay with vguard serves a `#p` only to the
/// connection signed in as that key.
fn note_filter(key: &str) -> serde_json::Value {
    serde_json::json!({ "kinds": [crate::notes::KIND_WRAP], "#p": [key] })
}

/// One request of the notes to `key` for each set of relays (a channel's,
/// as its row keeps them): the channels on the same relays share it.
fn notes_key(key: &str, relays_json: &str) -> (String, Vec<String>) {
    let mut relays: Vec<String> = serde_json::from_str(relays_json).unwrap_or_default();
    relays.sort();
    relays.dedup();
    (key.to_string(), relays)
}

/// What `PageSeen` of a part of a channel is kept under.
fn seen_key(community_id: &str, part: &str) -> String {
    format!("{community_id}\n{part}")
}

/// A relay as the pool names it, so that a journal's `wss://r/` and the
/// pool's `wss://r` are one.
fn same_relay(url: &str) -> String {
    messenger_core::RelayUrl::parse(url).map_or_else(|| url.to_string(), |u| u.as_str().to_string())
}

/// The id of the subscription of the notes to `key` in a channel: mine
/// under `notes`, a keeper's own key under `notes:<digest of the key>`.
fn notes_sub(community_id: &str, key: &str, mine: bool) -> SubId {
    if mine {
        sub_id(community_id, PART_NOTES)
    } else {
        sub_id(community_id, &format!("{PART_NOTES}:{}", &crate::blobs::sha256_hex(key.as_bytes())[..SUB_KEY_HEX]))
    }
}

fn with_since(mut f: serde_json::Value, since: Option<i64>) -> Filter {
    if let Some(s) = since {
        f["since"] = serde_json::json!(s.max(0));
    }
    Filter(f)
}

/// The part of a channel an event belongs to, and the channel: what its
/// cursor in `cm_sync` is kept under.
pub(crate) fn part_of(signed: &serde_json::Value) -> Option<(String, String)> {
    let kind = u16::try_from(signed["kind"].as_u64()?).ok()?;
    let tag = |name: &str| signed["tags"].as_array()?.iter().find(|t| t[0] == name).and_then(|t| t[1].as_str()).map(str::to_string);
    Some(match kind {
        wire::KIND_JOURNAL => (tag("h")?, PART_JOURNAL.into()),
        wire::KIND_CARD => (tag("d")?, PART_CARD.into()),
        wire::KIND_EPOCH => (tag("h")?, PART_EPOCHS.into()),
        wire::KIND_SNAPSHOT => (tag("h")?, PART_SNAPSHOTS.into()),
        wire::KIND_HEARTBEAT => (tag("d")?, PART_HEARTBEAT.into()),
        wire::KIND_CONTENT => (tag("h")?, PART_FEED.into()),
        crate::notes::KIND_WRAP => (String::new(), format!("{PART_NOTES}:{}", tag("p")?)),
        _ => return None,
    })
}

/// A post or a comment as a page shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedItem {
    pub id: String,
    pub community_id: String,
    /// Of a comment: its post. Empty for a post.
    pub post_id: String,
    pub parent_id: Option<String>,
    pub author: String,
    pub created_at: i64,
    pub text: Option<String>,
    /// `md` when `text` (a caption too) is written in Markdown, as the
    /// envelope in force says (`fmt`; the edit's, once edited); `None`
    /// for plain text.
    pub fmt: Option<String>,
    /// Of a Markdown text: its blocks, as a chat's message has them
    /// (`md::parse`); `None` when plain, or too long to be shown as
    /// Markdown, which is then shown as plain text.
    pub rich: Option<Vec<MdBlock>>,
    /// The media envelope (`t: media`), when it is one.
    pub media_json: Option<String>,
    /// `ok` | `pending` | `approved` | `rejected` | `released`.
    pub review: String,
    pub hidden: bool,
    pub deleted: bool,
    pub pinned: bool,
    /// Emoji, how many set it, and whether I am one of them.
    pub reactions: Vec<(String, i64, bool)>,
    /// Of a post: how many comments are here.
    pub comments: i64,
    /// The scope (section) it is in (wire §14.3).
    pub scope_id: String,
    /// When the edit in force was written (its author's clock); none
    /// for a message never edited.
    pub edited_at: Option<i64>,
    /// Mine, still in the outbox: no relay has it yet (`channel.outbox`
    /// tells when it went).
    pub pending: bool,
}

/// Where the next page starts: the last item of this one, by date and id
/// (`history_page`, `thread_page`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedCursor {
    pub created_at: i64,
    pub id: String,
}

/// A page and whether the relays were asked for more: what they send
/// comes in as `channel.message` and a second call shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedPage {
    /// Oldest first, the feed and a thread alike: the newest at the bottom.
    pub items: Vec<FeedItem>,
    /// What to pass as `before` for the next page: the oldest date of
    /// this one (of a thread, the oldest comment of it).
    pub next_before: Option<i64>,
    /// The same with the id of that item: what `history_page` and
    /// `thread_page` take, so that items of one second are not skipped.
    pub next: Option<FeedCursor>,
    /// The relays were asked for the page and it came back (the ask is
    /// awaited): what it brought comes as `channel.message` a moment
    /// later, once taken.
    pub asked: bool,
}

impl ChannelService {
    /// The channels this device listens to: every one it knows of but
    /// those it left and those disbanded, and every one it keeps.
    async fn followed(&self) -> Result<Vec<(ChannelRow, bool)>> {
        let kept = self.kept().await?;
        let mut out = Vec::new();
        for row in db::channels::list(&self.env.db).await? {
            let keeps = kept.contains(&row.id);
            if !keeps && (row.membership == MEMBERSHIP_LEFT || row.membership == MEMBERSHIP_DISBANDED) {
                continue;
            }
            out.push((row, keeps));
        }
        Ok(out)
    }

    /// The keys notes of a channel come to on this device: mine, and the
    /// keeper's own key when it is kept here and its journal names that
    /// key as the inbox (journals before `inbox`, wire §3), each in a
    /// filter of its own: a relay with vguard serves a `#p` only to the
    /// connection signed in as that key (the trial of 1.6, problem 5).
    async fn inboxes(&self, keys: &Keys, community_id: &str) -> Result<Vec<String>> {
        let mut out = vec![Self::me(keys)?.as_hex().to_string()];
        // A keeper that does not load costs this channel its keeper's own
        // inbox until it does, never the subscriptions of every channel.
        let keeper = match self.keeper_pubkey(community_id).await {
            Ok(k) => k,
            Err(e) => {
                self.keeper_trouble(community_id, &e);
                None
            }
        };
        if let Some(k) = keeper {
            let named = self.log(community_id).await?.and_then(|l| l.state().keeper().map(|r| r.inbox().clone()));
            if named.as_ref() == Some(&k) {
                out.push(k.as_hex().to_string());
            }
        }
        Ok(out)
    }

    /// The live subscriptions of every channel followed here, from a
    /// little before now.
    pub async fn subscriptions(&self, keys: &Keys) -> Result<Vec<Outbound>> {
        let now = self.now();
        let mut out = Vec::new();
        let mut notes_asked = std::collections::HashSet::new();
        for (row, keeps) in self.followed().await? {
            let inboxes = self.inboxes(keys, &row.id).await?;
            let member = row.membership == MEMBERSHIP_JOINED || keeps;
            for (part, f) in filters(&row.id, member) {
                out.push(Outbound::Subscribe { id: sub_id(&row.id, part), filter: with_since(f, Some(now - LIVE_MARGIN_SECS)), scope: scope(&row.id) });
            }
            // The «typing» of the members, live alone: not in `filters`,
            // which the catch-up and the pages of the relays walk too.
            if member {
                let f = serde_json::json!({ "kinds": [wire::KIND_TYPING], "#h": [row.id.clone()] });
                out.push(Outbound::Subscribe { id: sub_id(&row.id, PART_TYPING), filter: with_since(f, Some(now - TYPING_MARGIN_SECS)), scope: scope(&row.id) });
            }
            for (i, key) in inboxes.iter().enumerate() {
                // The notes to a key once for the relays that bring them,
                // not once a channel, and new ones only (`limit` 0): the
                // catch-up brings what came before. Every channel asking for
                // two days of them again had each round hand the module
                // thousands of the messenger's wraps (живой запуск
                // 2026-10-23: ~2 000 events a round, minutes, a join last).
                if !notes_asked.insert(notes_key(key, &row.relays_json)) {
                    continue;
                }
                let mut filter = with_since(note_filter(key), Some(now - WRAP_MARGIN_SECS));
                filter.0["limit"] = serde_json::json!(0);
                out.push(Outbound::Subscribe { id: notes_sub(&row.id, key, i == 0), filter, scope: scope(&row.id) });
            }
        }
        Ok(out)
    }

    /// The catch-up of every channel followed here: each kind of event
    /// from a little before the newest one heard (all of it when none
    /// was), the journal reconciled against the operations held here.
    pub async fn catch_up(&self, keys: &Keys) -> Result<Vec<Outbound>> {
        self.catch_up_in(keys, false, &[], true).await
    }

    /// The catch-up of a round of a host whose live subscriptions stay up
    /// between its rounds (the module): the notes to a key on a set of
    /// relays paged in this run less than `NOTES_RECATCH_SECS` ago are not
    /// paged again. A gift wrap is dated up to two days back, so a round
    /// pages two days of every wrap to the key (the direct messages of the
    /// messenger among them), and every round did (живой запуск
    /// 2026-10-23: thousands of events a round, long on a phone), though
    /// the live subscription had brought what came since. `forget_caught`
    /// when that may not hold: a relay connected anew, a round that did
    /// not go out. `own`: the relays the notes to me are listened to on
    /// outside the channels (`OWN_ROUTE`); those of them no channel
    /// followed here is on have the notes to me paged too.
    pub async fn catch_up_round(&self, keys: &Keys, own: &[String]) -> Result<Vec<Outbound>> {
        self.catch_up_in(keys, true, own, true).await
    }

    /// The notes of `catch_up_round` alone, by its rule: what a wake of the
    /// keeper asks for when the live subscriptions are up (a note that came
    /// while the phone slept, at most once in `NOTES_RECATCH_SECS`); the
    /// journals, cards, epochs and posts are the subscriptions' to bring.
    pub async fn catch_up_notes(&self, keys: &Keys, own: &[String]) -> Result<Vec<Outbound>> {
        self.catch_up_in(keys, true, own, false).await
    }

    /// The notes of every key are paged again by the next round: the sets
    /// marked caught, and those a round under way asked, which may have lost
    /// their answers with the connections (the round owes until they are
    /// asked again, `NoteRound::forgotten`).
    pub fn forget_caught(&self) {
        if let Ok(mut caught) = self.notes_caught.lock() {
            caught.clear();
        }
        if let Ok(mut rounds) = self.note_windows.lock() {
            for round in rounds.values_mut() {
                round.sets.clear();
                round.forgotten = true;
            }
        }
    }

    /// Whether the round of the notes to `key` owes anything: what it holds
    /// itself (`NoteRound::owes`), a page before a full page it wanted that no
    /// sender took yet (`ask_later`), or a sender of asks under way
    /// (`notes_sending`: what it sends may be the round's, and its answer is
    /// not in the stream before it returned).
    fn note_round_owes(&self, round: &NoteRound, now: i64, queued: bool) -> bool {
        queued || round.owes(now) || self.notes_in_flight.load(std::sync::atomic::Ordering::SeqCst) > 0
    }

    /// Whether an ask of the notes to `key` waits to be taken (`take_asks`).
    fn notes_queued(&self, key: &str) -> bool {
        let of_key = |o: &Outbound| matches!(o, Outbound::Sync { filter, .. } if filter.0["#p"] == serde_json::json!([key]) && filter.0["kinds"] == serde_json::json!([crate::notes::KIND_WRAP]));
        self.asks.lock().is_ok_and(|asks| asks.iter().any(of_key))
    }

    /// The round of the notes to `key` closed if it owes nothing: the cursor
    /// of the key moves to the newest wrap heard (`round_done`), and the sets
    /// it asked are marked caught as of when they were asked. One that owes
    /// stays, for the catch-up to join.
    async fn close_note_round(&self, key: &str, part: &str, now: i64) -> Result<()> {
        let queued = self.notes_queued(key);
        let closed = match self.note_windows.lock() {
            Ok(mut rounds) => match rounds.get(key) {
                Some(round) if !self.note_round_owes(round, now, queued) => rounds.remove(key),
                _ => None,
            },
            Err(_) => None,
        };
        let Some(round) = closed else { return Ok(()) };
        db::channels::round_done(&self.env.db, "", part).await?;
        if let Ok(mut caught) = self.notes_caught.lock() {
            for (set, at) in round.sets {
                let mark = caught.entry(set).or_insert(at);
                *mark = (*mark).max(at);
            }
        }
        Ok(())
    }

    async fn catch_up_in(&self, keys: &Keys, fresh: bool, own: &[String], parts: bool) -> Result<Vec<Outbound>> {
        let mut out = Vec::new();
        let mut notes_rounds = NoteRounds::new();
        let mut notes_asked = std::collections::HashSet::new();
        let mut channels_on: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (row, keeps) in self.followed().await? {
            let inboxes = self.inboxes(keys, &row.id).await?;
            let member = row.membership == MEMBERSHIP_JOINED || keeps;
            channels_on.extend(serde_json::from_str::<Vec<String>>(&row.relays_json).unwrap_or_default().iter().map(|r| same_relay(r)));
            // The notes to a key: one round for the key, its pages asked of
            // every channel that brings them (`heard`), newest first and
            // `limit` at a time, until a page comes back short (the trial
            // of 1.6, problem 6: strfry hands 500 events a REQ, and a keeper
            // back after a day had more).
            for key in &inboxes {
                let asked = notes_key(key, &row.relays_json);
                if !notes_asked.insert(asked.clone()) {
                    continue;
                }
                out.extend(self.notes_page(key, asked, fresh, scope(&row.id), &mut notes_rounds).await?);
            }
            if !parts {
                continue;
            }
            for (part, f) in filters(&row.id, member) {
                let since = self.open_round(&row.id, part, LIVE_MARGIN_SECS).await?;
                let local = if part == PART_JOURNAL {
                    db::channels::op_items(&self.env.db, &row.id)
                        .await?
                        .into_iter()
                        .filter_map(|(id, at)| Some(SyncItem { id: EventId::parse(&id)?, created_at: Timestamp(at) }))
                        .collect()
                } else {
                    vec![]
                };
                let mut filter = with_since(f, since);
                filter.0["limit"] = serde_json::json!(catch_up_limit());
                out.push(Outbound::Sync { scope: scope(&row.id), filter, local });
                // The parents the journal here waits for: older than the
                // round asks from, they come by no page of it.
                if part == PART_JOURNAL {
                    if let Some(log) = self.log(&row.id).await?.filter(|l| l.waiting_len() > 0) {
                        out.extend(self.missing_ask(&row.id, &log).await?);
                    }
                }
            }
        }
        // The journals my keys from my other device wait for.
        if parts {
            for (cid, _) in self.own_waits().await? {
                out.extend(self.journal_asks(&cid).await?);
            }
        }
        // The notes to me on my own relays that no channel's page reaches
        // (an invitation from a channel not known here, the copies of my
        // other devices), in the same round of the notes to me: the relays
        // of a channel hand the same wraps to its page.
        let mut own_only: Vec<String> = own.iter().map(|r| same_relay(r)).filter(|r| !channels_on.contains(r)).collect();
        own_only.sort();
        own_only.dedup();
        if !own_only.is_empty() {
            let me = Self::me(keys)?.as_hex().to_string();
            let asked = (me.clone(), own_only);
            out.extend(self.notes_page(&me, asked, fresh, scope(OWN_ROUTE), &mut notes_rounds).await?);
        }
        Ok(out)
    }

    /// The asks of the notes to `key` on the relays `asked` names, of the
    /// round of the notes to the key (one for every set of relays); none
    /// when `fresh` and the set was paged in this run not long ago.
    ///
    /// A round with nothing of the key held in this run (the first after a
    /// start) pages them, newest first, as a page of a part: every wrap to
    /// the key of two days, the messenger's among them. A round that holds
    /// some (`HeardWraps`: every later one, a relay connected anew, a wake)
    /// asks for its window in windows that name what is held (`NoteRound`):
    /// a relay that speaks NIP-77 hands only what it holds beyond them, one
    /// that does not hands its window, of which the pool drops the named
    /// before the module sees it. Every page of the notes to me had come
    /// again after every reconnect, thousands of the messenger's wraps read
    /// one by one.
    ///
    /// A round of the key that owes nothing closes first (`close_note_round`);
    /// one that owes is joined, never replaced: the sets it asked less than
    /// `NOTES_RECATCH_SECS` ago are its own to finish, the others become its
    /// own too. Joined, its windows are made anew naming what is held now
    /// (`NoteRound::rewindow`) and asked of the set that joins (of every set
    /// of the round when it still owed a span or pages), each set once in a
    /// catch-up; a round that holds nothing yet asks its first page.
    async fn notes_page(&self, key: &str, asked: (String, Vec<String>), fresh: bool, scope: Scope, rounds: &mut NoteRounds) -> Result<Vec<Outbound>> {
        let now = self.now();
        let part = format!("{PART_NOTES}:{key}");
        if !rounds.contains_key(&part) {
            self.close_note_round(key, &part, now).await?;
        }
        if fresh {
            let recent = |at: &i64| now - at < NOTES_RECATCH_SECS && *at <= now;
            let in_round = self.note_windows.lock().ok().and_then(|r| r.get(key).and_then(|r| r.sets.get(&asked).copied()));
            let caught = self.notes_caught.lock().ok().and_then(|c| c.get(&asked).copied());
            if in_round.as_ref().is_some_and(recent) || caught.as_ref().is_some_and(recent) {
                return Ok(Vec::new());
            }
        }
        // The sets of the round the windows made anew are asked of (those it
        // still owed something), besides `scope`.
        let mut again: Vec<Scope> = Vec::new();
        if !rounds.contains_key(&part) {
            // The round under way, joined; else a new one, its windows from
            // what is held as it opens.
            let joined = self.note_windows.lock().ok().and_then(|mut r| {
                r.get_mut(key).map(|r| {
                    r.last_ask = now;
                    r.since
                })
            });
            let since = match joined {
                Some(s) => {
                    let held = self.held_wraps(key, s.unwrap_or(0), None);
                    if let Ok(mut rounds) = self.note_windows.lock() {
                        if let Some(round) = rounds.get_mut(key) {
                            again = round.rewindow(&held, s.unwrap_or(0));
                        }
                    }
                    s
                }
                None => {
                    let s = self.open_round("", &part, WRAP_MARGIN_SECS).await?;
                    let held = self.held_wraps(key, s.unwrap_or(0), None);
                    let round = if held.is_empty() {
                        NoteRound { paged: true, since: s, last_ask: now, ..NoteRound::default() }
                    } else {
                        let windows_of = note_windows(&held, s.unwrap_or(0), None);
                        let asked = windows_of.iter().map(|w| (w.lo, w.hi, w.held.len())).collect();
                        NoteRound { paged: false, since: s, last_ask: now, windows: windows_of, asked, ..NoteRound::default() }
                    };
                    // One opened meanwhile by another catch-up is joined.
                    if let Ok(mut windows) = self.note_windows.lock() {
                        windows.entry(key.to_string()).or_insert(round);
                    }
                    s
                }
            };
            rounds.insert(part.clone(), (since, Vec::new()));
        }
        let Some((mut since, asked_now)) = rounds.get_mut(&part).map(|(s, a)| (*s, a)) else { return Ok(Vec::new()) };
        if let Ok(mut windows) = self.note_windows.lock() {
            if let Some(round) = windows.get_mut(key) {
                if !round.scopes.contains(&scope) {
                    round.scopes.push(scope.clone());
                }
                // A host whose live subscriptions do not stay up (`fresh`
                // none) asks every set every round: it marks none.
                if fresh {
                    round.sets.insert(asked, now);
                }
                round.last_ask = now;
                round.forgotten = false;
                if !round.paged {
                    // Each set once in a catch-up: one the windows made anew
                    // were asked of already is not asked them again.
                    again.retain(|s| *s != scope);
                    again.insert(0, scope);
                    again.retain(|s| !asked_now.contains(s));
                    asked_now.extend(again.iter().cloned());
                    return Ok(again.into_iter().flat_map(|s| round.windows.iter().map(move |w| w.ask(key, s.clone())).collect::<Vec<_>>()).collect());
                }
                since = round.since;
            }
        }
        if asked_now.contains(&scope) {
            return Ok(Vec::new());
        }
        asked_now.push(scope.clone());
        let mut filter = with_since(note_filter(key), since);
        filter.0["limit"] = serde_json::json!(catch_up_limit());
        Ok(vec![Outbound::Sync { scope, filter, local: vec![] }])
    }

    /// The wraps to `key` dated `lo ..= hi` a relay need not hand again
    /// (`HeardWraps`), newest first: a foreign one only while
    /// `foreign_wraps` still holds it, as only then is it dropped unread.
    fn held_wraps(&self, key: &str, lo: i64, hi: Option<i64>) -> Vec<(i64, [u8; 32], bool)> {
        let all = self.heard_wraps.lock().map(|h| h.window(key, lo, hi)).unwrap_or_default();
        let Ok(foreign) = self.foreign_wraps.lock() else { return all.into_iter().filter(|(.., f)| !f).collect() };
        all.into_iter().filter(|(_, id, f)| !f || foreign.contains(&hex::encode(id))).collect()
    }

    /// A wrap a relay need not hand again in this run: set aside as not the
    /// channels' (`foreign`), or taken by a keeper kept here.
    pub(crate) fn wrap_held(&self, wrap: &serde_json::Value, foreign: bool) {
        let (Some(id), Some(at)) = (wrap["id"].as_str(), wrap["created_at"].as_i64()) else { return };
        let Some(to) = wrap["tags"].as_array().and_then(|tags| tags.iter().find(|t| t[0] == "p")).and_then(|t| t[1].as_str()) else { return };
        if let Ok(mut held) = self.heard_wraps.lock() {
            held.insert(to, id, at, foreign);
        }
    }

    /// A wrap to `key` of a catch-up, in a round that names what it holds:
    /// counted by its windows; whether it found one cut (its span is asked
    /// again by `note_cut_asks`). `None` when the round of the key pages (it
    /// holds nothing), or the wrap has no id.
    fn note_window_heard(&self, key: &str, signed: &serde_json::Value, at: i64) -> Option<bool> {
        let id = id_bytes(signed["id"].as_str()?)?;
        let mut rounds = self.note_windows.lock().ok()?;
        let round = rounds.get_mut(key).filter(|r| !r.paged)?;
        Some(round.heard(id, at))
    }

    /// Whether a window of the notes was found cut and its span waits to be
    /// asked again (`note_cut_asks`).
    pub fn note_cuts_pending(&self) -> bool {
        self.note_windows.lock().is_ok_and(|r| r.values().any(|r| !r.pending.is_empty()))
    }

    /// Held while the asks of a catch-up go out one after the other (the
    /// round's, `send_asks`): a span found cut is not asked again before
    /// the last of them returned, when what they brought is in the stream.
    /// Whoever holds it calls `note_cut_asks` (by `spawn_asks` in the app)
    /// once it let go.
    pub fn notes_sending(&self) -> NotesSending {
        self.notes_in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        NotesSending(self.notes_in_flight.clone())
    }

    /// The asks of the spans of the windows of the notes found cut, each
    /// naming what is held of it and every wrap its window named and
    /// counted. `settle`: first wait (at most `NOTE_CUT_SETTLE`) until the
    /// host's stream read what was put into it before, the rest of the
    /// answer that cut the window among it, so that it is named and does not
    /// come again (a task off the loop: the loop is what reads it). Inline,
    /// in the loop's own turn, what came before was read already.
    pub async fn note_cut_asks(&self, settle: bool) -> Vec<Outbound> {
        if !self.note_cuts_pending() || self.notes_in_flight.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            return Vec::new();
        }
        if settle {
            let _ = self.settle(NOTE_CUT_SETTLE).await;
        }
        let now = self.now();
        let cut: Vec<(String, Vec<_>)> = match self.note_windows.lock() {
            Ok(mut rounds) => rounds.iter_mut().map(|(k, r)| (k.clone(), r.take_cut(now))).filter(|(_, c)| !c.is_empty()).collect(),
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        for (key, spans) in cut {
            for (lo, hi, named) in spans {
                self.mark(Some(format!("a window of the notes to {} cut: asked again naming what came", key.get(..8).unwrap_or(&key))));
                let mut held = self.held_wraps(&key, lo, hi);
                held.extend(named);
                held.sort_by_key(|(at, id, _)| std::cmp::Reverse((*at, *id)));
                held.dedup_by_key(|(at, id, _)| (*at, *id));
                let windows = note_windows(&held, lo, hi);
                let Ok(mut rounds) = self.note_windows.lock() else { return out };
                let Some(round) = rounds.get_mut(&key) else { break };
                if round.windows.len() >= MAX_NOTE_WINDOWS {
                    tracing::warn!(key = %key.get(..8).unwrap_or(&key), "a round of the notes has {MAX_NOTE_WINDOWS} windows: no more asked");
                }
                out.extend(round.add(&key, windows));
            }
        }
        out
    }

    /// A new round of catch-up of a part of a channel; from where. The
    /// round before moves the cursor only if it came back short of its
    /// limit (whole) and had time to be read. `margin`: how far before the
    /// newest event heard the round starts (the clocks of the writers;
    /// a gift wrap dated back two days).
    async fn open_round(&self, community_id: &str, part: &str, margin: i64) -> Result<Option<i64>> {
        let now = self.now();
        if let Some(r) = db::channels::round(&self.env.db, community_id, part).await? {
            if r.round_since.is_some() && r.page_count < catch_up_limit() && now - r.round_started >= ROUND_SETTLE_SECS {
                db::channels::round_done(&self.env.db, community_id, part).await?;
            }
        }
        let since = db::channels::heard_at(&self.env.db, community_id, part).await?.map(|a| a - margin);
        db::channels::round_start(&self.env.db, community_id, part, since.unwrap_or(0).max(0), now).await?;
        if let Ok(mut seen) = self.page_seen.lock() {
            seen.remove(&seen_key(community_id, part));
        }
        Ok(since)
    }

    /// Whether an event of a page counts toward the page of its round: the
    /// first copy of it does, a copy of one counted already does not (the
    /// same page from another relay of the channel, or from another channel
    /// on the same relays), but for one of the oldest second of the page
    /// asked for last, which that page brings again.
    fn counts(&self, community_id: &str, part: &str, signed: &serde_json::Value, at: i64) -> bool {
        let Some(id) = signed["id"].as_str() else { return true };
        let Ok(mut seen) = self.page_seen.lock() else { return true };
        let round = seen.entry(seen_key(community_id, part)).or_default();
        if round.ids.contains(id) {
            return round.until == Some(at) && round.again.insert(id.to_string());
        }
        if round.ids.len() < MAX_PAGE_SEEN {
            round.ids.insert(id.to_string());
        }
        true
    }

    /// The page before `until` is asked for in this round of the part.
    fn page_asked(&self, community_id: &str, part: &str, until: i64) {
        if let Ok(mut seen) = self.page_seen.lock() {
            let round = seen.entry(seen_key(community_id, part)).or_default();
            round.until = Some(until);
            round.again.clear();
        }
    }

    /// Asks the relays of a channel not followed here yet (a link opened)
    /// for its journal and its card: a round of pages, as the catch-up, so
    /// that a journal longer than a relay hands back for one REQ comes
    /// down to its `create` (the trial of 1.6, problem 10).
    pub async fn ask_journal(&self, community_id: &str) -> Result<()> {
        self.ask_journal_answered(community_id).await.map(|_| ())
    }

    /// `ask_journal`; whether a relay answered every page asked.
    pub(crate) async fn ask_journal_answered(&self, community_id: &str) -> Result<bool> {
        let mut answered = true;
        for ask in self.journal_asks(community_id).await? {
            answered &= self.env.net.send(ask).await?.is_delivered();
        }
        Ok(answered)
    }

    /// The pages of `ask_journal`, a round opened for each.
    pub(crate) async fn journal_asks(&self, community_id: &str) -> Result<Vec<Outbound>> {
        let mut out = Vec::new();
        for (part, f) in filters(community_id, false).into_iter().filter(|(p, _)| *p == PART_JOURNAL || *p == PART_CARD) {
            let since = self.open_round(community_id, part, LIVE_MARGIN_SECS).await?;
            let mut filter = with_since(f, since);
            filter.0["limit"] = serde_json::json!(catch_up_limit());
            out.push(Outbound::Sync { scope: scope(community_id), filter, local: vec![] });
        }
        Ok(out)
    }

    /// The channels whose journal a note of my own keys waits for
    /// (`cm_own_wait`), with the relays it names: asked there by every
    /// catch-up until it comes, and routed there meanwhile.
    pub async fn own_waits(&self) -> Result<Vec<(String, Vec<String>)>> {
        let mut out = Vec::new();
        for w in db::channels::own_waits(&self.env.db, self.now()).await? {
            if self.log(&w.community_id).await?.is_some() {
                continue;
            }
            out.push((w.community_id, serde_json::from_str::<Vec<String>>(&w.relays_json).unwrap_or_default()));
        }
        Ok(out)
    }

    /// Asks the relays of a channel for `parts` of it (`PART_EPOCHS`,
    /// `PART_SNAPSHOTS`, …), a page of the catch-up each, as `ask_journal`
    /// does for the journal: what a device that takes the keeper over needs
    /// before it numbers anything.
    pub async fn ask_parts(&self, community_id: &str, parts: &[&str]) -> Result<()> {
        self.ask_parts_answered(community_id, parts).await.map(|_| ())
    }

    /// `ask_parts`; whether a relay answered every page asked.
    pub(crate) async fn ask_parts_answered(&self, community_id: &str, parts: &[&str]) -> Result<bool> {
        let mut answered = true;
        for (part, f) in filters(community_id, false).into_iter().filter(|(p, _)| parts.contains(p)) {
            // The newest page whatever was heard before: what a takeover
            // numbers from must not hang on the cursor of an earlier round
            // (epochs heard before their journal were dropped, not kept).
            let _ = self.open_round(community_id, part, LIVE_MARGIN_SECS).await?;
            let mut filter = with_since(f, None);
            filter.0["limit"] = serde_json::json!(catch_up_limit());
            answered &= self.env.net.send(Outbound::Sync { scope: scope(community_id), filter, local: vec![] }).await?.is_delivered();
        }
        Ok(answered)
    }

    /// Sends the catch-up and the live subscriptions: what a host does at
    /// a start and on every `resubscribe`. Under `notes_sending`: a window
    /// of the notes found cut by what one of them brought is asked again
    /// once the last returned (then, by this call), not while the rest of
    /// the answers is still on its way, which would come a second time.
    pub async fn listen(&self, keys: &Keys) -> Result<()> {
        let requests: Vec<Outbound> = self.catch_up(keys).await?.into_iter().chain(self.subscriptions(keys).await?).collect();
        {
            let _sending = self.notes_sending();
            for out in requests {
                if let Err(e) = self.env.net.send(out).await {
                    tracing::debug!(error = %e, "a request of the channels did not go out");
                }
            }
        }
        if self.note_cuts_pending() {
            self.send_asks(Vec::new()).await;
        }
        Ok(())
    }

    /// The relays of the channels followed here and of those whose journal
    /// a note of my own waits for, each once: what the host puts into its
    /// pool for `Scope::Channel`.
    pub async fn relays(&self) -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        let mut lists: Vec<Vec<String>> = self.followed().await?.into_iter().map(|(row, _)| serde_json::from_str::<Vec<String>>(&row.relays_json).unwrap_or_default()).collect();
        lists.extend(self.own_waits().await?.into_iter().map(|(_, relays)| relays));
        for r in lists.into_iter().flatten() {
            if !out.contains(&r) {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// An event of a part was heard (`live`: not from a catch-up). A part
    /// of a channel, and the notes to a key, only count it in its round
    /// (`open_round` moves the cursor once a round came back whole), and a
    /// page of the catch-up that came back full asks for the page before
    /// it: a relay that caps a page must not lose the rest. The ask is
    /// noted (`ask_later`) and sent off the way of the events: the pool
    /// awaits a `Sync` to its end, and the page of the notes to me asked of
    /// every channel followed held the loop of the owner's phone 26–56 s
    /// after every channel made (живой запуск 2026-10-23, «an event of kind
    /// 1059 held the loop 56 s»).
    pub(crate) async fn heard(&self, signed: &serde_json::Value, live: bool) -> Result<()> {
        let Some((cid, part)) = part_of(signed) else { return Ok(()) };
        let Some(at) = signed["created_at"].as_i64() else { return Ok(()) };
        self.mark(Some(format!("where the catch-up of {} stands", part.get(..14).unwrap_or(&part))));
        // A date far ahead would make the next catch-up start past what
        // is still to come.
        let at = at.min(self.now() + wire::SKEW_SECS);
        let limit = catch_up_limit();
        if let Some(key) = part.strip_prefix(PART_NOTES).and_then(|k| k.strip_prefix(':')) {
            // Heard live with no round of pages open (the notes to me on my
            // own relays, `own_notes` of the module): nothing older waits,
            // the cursor moves at once.
            if live && db::channels::round(&self.env.db, &cid, &part).await?.is_none_or(|r| r.round_since.is_none()) {
                return db::channels::heard(&self.env.db, &cid, &part, at).await;
            }
            // A round that names what it holds: its windows count the wrap,
            // and the span of one the relay may have cut is asked again
            // once what came before was read (`note_cut_asks`); the cursor
            // moves as in a round of pages, to the newest heard, once the
            // round owes nothing (`close_note_round`). A window found cut marks
            // the round in the base as not whole, so that a run that ends
            // before its span came does not have the next start move the
            // cursor past it (`open_round`).
            if !live {
                if let Some(cut) = self.note_window_heard(key, signed, at) {
                    db::channels::round_heard(&self.env.db, &cid, &part, at, false, limit).await?;
                    if cut {
                        db::channels::round_owes(&self.env.db, &cid, &part, limit).await?;
                    }
                    return Ok(());
                }
            }
            if !live && !self.counts(&cid, &part, signed, at) {
                return Ok(());
            }
            // A full page of the notes to a key: the page before it, once
            // for every set of relays of the channels followed (the notes
            // of each come on its relays). Asked of every channel, the
            // channels on the same relays brought the same page each, and
            // every `limit` of those copies asked for it of all of them
            // again: the dev app pulled 95 GB of the same wraps from
            // eu-1-relay-1 in a night, and strfry, holding what it had not
            // sent yet, was killed for its memory (2026-10-23).
            if let Some((since, until)) = db::channels::round_heard(&self.env.db, &cid, &part, at, !live, limit).await? {
                self.mark(Some(format!("the next page of the notes to {} wanted of every set of relays followed", key.get(..8).unwrap_or(key))));
                self.page_asked(&cid, &part, until);
                // The sets of relays the round asked (my own relays among
                // them, `OWN_ROUTE`, which had their first page alone);
                // those of the channels followed when no round says.
                // The round owes the page from now (`NoteRound::last_ask`).
                let now = self.now();
                let of_round = self
                    .note_windows
                    .lock()
                    .ok()
                    .and_then(|mut r| {
                        r.get_mut(key).map(|r| {
                            r.last_ask = now;
                            r.scopes.clone()
                        })
                    })
                    .filter(|s| !s.is_empty());
                let scopes = match of_round {
                    Some(scopes) => scopes,
                    None => {
                        let mut asked = std::collections::HashSet::new();
                        let mut scopes = Vec::new();
                        for (row, _) in self.followed().await? {
                            if asked.insert(notes_key(key, &row.relays_json)) {
                                scopes.push(scope(&row.id));
                            }
                        }
                        scopes
                    }
                };
                for scope in scopes {
                    let mut filter = with_since(note_filter(key), Some(since));
                    filter.0["until"] = serde_json::json!(until);
                    filter.0["limit"] = serde_json::json!(limit);
                    self.ask_later(Outbound::Sync { scope, filter, local: vec![] });
                }
            }
            return Ok(());
        }
        if !live && !self.counts(&cid, &part, signed, at) {
            return Ok(());
        }
        if let Some((since, until)) = db::channels::round_heard(&self.env.db, &cid, &part, at, !live, limit).await? {
            self.page_asked(&cid, &part, until);
            let Some((_, f)) = filters(&cid, true).into_iter().find(|(p, _)| *p == part) else { return Ok(()) };
            let mut filter = with_since(f, Some(since));
            filter.0["until"] = serde_json::json!(until);
            filter.0["limit"] = serde_json::json!(limit);
            self.ask_later(Outbound::Sync { scope: scope(&cid), filter, local: vec![] });
        }
        Ok(())
    }

    /// An event given up on (`on_event_failed`): the cursor of its part
    /// held before it (`db::channels::hold`).
    pub(crate) async fn hold_heard(&self, signed: &serde_json::Value) -> Result<()> {
        let Some((cid, part)) = part_of(signed) else { return Ok(()) };
        let Some(at) = signed["created_at"].as_i64() else { return Ok(()) };
        db::channels::hold(&self.env.db, &cid, &part, at.min(self.now() + wire::SKEW_SECS)).await
    }

    /// Whom `me` sees a channel as: a moderator sees everything (`None`),
    /// anybody else what is released, and their own.
    async fn viewer(&self, keys: &Keys, community_id: &str) -> Result<Option<String>> {
        let me = Self::me(keys)?;
        let state = self.state(community_id).await?;
        Ok(if state.role_of(&me).is_some_and(Role::is_moderator) { None } else { Some(me.as_hex().to_string()) })
    }

    /// The rows as a page shows them to `me` (hex), whose reactions are marked.
    async fn items(&self, community_id: &str, rows: Vec<MessageRow>, me: &str) -> Result<Vec<FeedItem>> {
        let pinned = self.state(community_id).await?.pinned;
        let pending = self.outbox_pending(community_id).await?;
        // The reactions and the counts of comments of the whole page in two asks, not two a row.
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        let posts: Vec<&str> = rows.iter().filter(|r| r.is_post()).map(|r| r.id.as_str()).collect();
        let mut reactions = db::content::reactions_of(&self.env.db, &ids, me).await?;
        let counts = db::content::count_comments_of(&self.env.db, community_id, &posts).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let markdown = !r.deleted && Envelope::parse(&r.envelope_json).is_ok_and(|e| e.format() == TextFormat::Markdown);
            out.push(FeedItem {
                fmt: markdown.then(|| TextFormat::Markdown.name().to_string()),
                rich: if markdown { r.text.as_deref().and_then(rich_of) } else { None },
                reactions: reactions.remove(&r.id).unwrap_or_default(),
                comments: if r.is_post() { counts.get(&r.id).copied().unwrap_or(0) } else { 0 },
                pinned: pinned.contains(&r.id),
                hidden: r.mod_state == db::content::MOD_HIDDEN,
                pending: pending.contains(&r.id),
                id: r.id,
                community_id: r.community_id,
                post_id: r.post_id,
                parent_id: r.parent_id,
                author: r.author,
                created_at: r.created_at,
                text: r.text,
                media_json: r.media_json,
                review: r.review,
                deleted: r.deleted,
                scope_id: r.scope_id,
                edited_at: (r.edited_at > 0).then_some(r.edited_at),
            });
        }
        Ok(out)
    }

    /// The scopes of a channel I hold a key of.
    pub(crate) async fn scopes_keyed(&self, keys: &Keys, state: &crate::state::ChannelState) -> Result<std::collections::BTreeSet<String>> {
        let member = self.member(keys);
        let mut out = std::collections::BTreeSet::new();
        for scope_id in state.scopes.keys() {
            if member.newest_key(&state.community_id, scope_id).await?.is_some() {
                out.insert(scope_id.clone());
            }
        }
        Ok(out)
    }

    /// The newest page of the feed of one section, asked of the relays
    /// (2026-10-23): for a section I was just let into, whose events came
    /// while it was not mine and were dropped (wire §14.5) — its posts and
    /// the meta of a hidden one (§14.1).
    pub(crate) async fn ask_scope_feed(&self, community_id: &str, scope_id: &str) -> Result<bool> {
        let f = serde_json::json!({ "kinds": [wire::KIND_CONTENT], "#h": [community_id], "#s": [scope_id], "#c": [wire::CHANNEL_FEED] });
        self.ask_page(community_id, &format!("{PART_FEED}:in:{scope_id}"), f, None, MAX_PAGE).await
    }

    /// Asks the relays of a channel for one page of the past, off the
    /// caller: the pool waits on each relay (20 s a relay), and a page
    /// awaited on that froze the channel as it opened (живой запуск
    /// 2026-10-23); what the relays send comes through `on_event` as
    /// `channel.message`. The same page (`what`, from the same `before`) of
    /// a channel goes at most once in `PAGE_REASK_SECS` (a channel opened
    /// again and again asks once; a page that came back short of posts
    /// asks on from where it got to), and the events held are named as
    /// `local`, so that the relays hand back none of them again. `true`: a
    /// fetch was started.
    async fn ask_page(&self, community_id: &str, what: &str, mut filter: serde_json::Value, before: Option<i64>, limit: i64) -> Result<bool> {
        let now = self.now();
        let key = format!("{community_id}:{what}:{}", before.map_or_else(String::new, |b| b.to_string()));
        if let Ok(mut asked) = self.pages_asked.lock() {
            if asked.get(&key).is_some_and(|at| now - at < PAGE_REASK_SECS && *at <= now) {
                return Ok(false);
            }
            asked.insert(key, now);
        }
        filter["until"] = serde_json::json!(before.unwrap_or(now));
        filter["limit"] = serde_json::json!(limit.clamp(1, MAX_PAGE));
        let local = db::content::outer_items(&self.env.db, community_id, LOCAL_ITEMS)
            .await?
            .into_iter()
            .filter_map(|(id, at)| Some(SyncItem { id: EventId::parse(&id)?, created_at: Timestamp(at) }))
            .collect();
        let (net, cid) = (self.env.net.clone(), community_id.to_string());
        tokio::spawn(async move {
            if let Err(e) = net.send(Outbound::Sync { scope: scope(&cid), filter: Filter(filter), local }).await {
                tracing::debug!(community = %cid, error = %e, "a page was not asked for");
            }
        });
        // The ask reaches the pool before the page is answered.
        tokio::task::yield_now().await;
        Ok(true)
    }

    /// A page of the feed, the newest `limit` posts strictly older than
    /// `before`, oldest first as a chat reads (the page above goes before
    /// it, `next` is its oldest post):
    /// from the database, and when it holds fewer than `limit` posts the
    /// relays are asked for the stream before the oldest event held here
    /// (wire §4: `#h`, `#c`, `until`, `limit`); comments come in the same
    /// stream, so a page of posts may take more than one ask. By the date
    /// alone: posts of the same second at the edge of a page are skipped,
    /// `history_page` with the cursor `next` does not skip them.
    pub async fn history(&self, keys: &Keys, community_id: &str, limit: i64, before: Option<i64>) -> Result<FeedPage> {
        let cursor = before.map(|b| FeedCursor { created_at: b, id: String::new() });
        self.history_page(keys, community_id, limit, cursor.as_ref()).await
    }

    /// A page of the feed before `before` in the order `(created_at, id)`.
    pub async fn history_page(&self, keys: &Keys, community_id: &str, limit: i64, before: Option<&FeedCursor>) -> Result<FeedPage> {
        self.history_page_in(keys, community_id, None, limit, before).await
    }

    /// The scopes a page of `me` shows (wire §14.3): those the journal
    /// gives me (every scope to a moderator), of them `only` when named.
    async fn shown_scopes(&self, keys: &Keys, community_id: &str, only: Option<&str>) -> Result<Vec<String>> {
        let state = self.state(community_id).await?;
        let mine = state.scopes_of(&Self::me(keys)?);
        Ok(match only {
            Some(s) => mine.into_iter().filter(|m| m == s).collect(),
            None => mine.into_iter().collect(),
        })
    }

    /// The newest post of each channel of `rows` that `me` may read: what
    /// its row in the list of chats shows, and the list is ordered by
    /// (owner 2026-10-23: by the last post, never by what was opened). A
    /// moderator and above (`my_role` of the row) sees every post; a
    /// reader what is released, his own, and only in the sections the
    /// journal gives him: a post of a section he lost stays in the
    /// database and is neither shown nor the date of the row. The journal
    /// is read only for a channel whose newest post is of another section
    /// than `everyone`. No key (`me` none): what the database holds.
    pub async fn last_posts(&self, me: Option<&PubKey>, rows: &[ChannelRow]) -> Result<std::collections::HashMap<String, MessageRow>> {
        let me_hex = me.map(|m| m.as_hex().to_string()).unwrap_or_default();
        let sees_all = |r: &ChannelRow| r.my_role.as_deref().and_then(Role::parse).is_some_and(Role::is_moderator);
        let seeing_all: Vec<String> = rows.iter().filter(|r| sees_all(r)).map(|r| r.id.clone()).collect();
        let mut out = db::content::last_posts(&self.env.db, &me_hex, &seeing_all).await?;
        let Some(me) = me else { return Ok(out) };
        for row in rows.iter().filter(|r| !sees_all(r)) {
            let Some(last) = out.get(&row.id) else { continue };
            if last.scope_id == SCOPE_EVERYONE {
                continue;
            }
            let Some(log) = self.log(&row.id).await? else { continue };
            let scopes: Vec<String> = log.state().scopes_of(me).into_iter().collect();
            if scopes.contains(&last.scope_id) {
                continue;
            }
            match db::content::last_post_in(&self.env.db, &row.id, Some(&me_hex), &scopes).await? {
                Some(m) => out.insert(row.id.clone(), m),
                None => out.remove(&row.id),
            };
        }
        Ok(out)
    }

    /// `history_page` of one section (`scope_id`), or of every scope I
    /// belong to (none): what a section the journal does not give me holds
    /// is never shown.
    pub async fn history_page_in(&self, keys: &Keys, community_id: &str, scope_id: Option<&str>, limit: i64, before: Option<&FeedCursor>) -> Result<FeedPage> {
        let limit = if limit <= 0 { PAGE } else { limit.min(MAX_PAGE) };
        let viewer = self.viewer(keys, community_id).await?;
        let key = before.map(|c| (c.created_at, c.id.as_str()));
        let scopes = self.shown_scopes(keys, community_id, scope_id).await?;
        let rows = db::content::feed_in(&self.env.db, community_id, key, limit, viewer.as_deref(), Some(&scopes)).await?;
        let at = before.map(|c| c.created_at);
        let asked = if (rows.len() as i64) < limit {
            let f = serde_json::json!({ "kinds": [wire::KIND_CONTENT], "#h": [community_id], "#c": [wire::CHANNEL_FEED] });
            let until = db::content::oldest_in_feed(&self.env.db, community_id, at).await?.or(at);
            let what = format!("{PART_FEED}:{}", scope_id.unwrap_or(""));
            self.ask_page(community_id, &what, f, until, limit).await?
        } else {
            false
        };
        let next = rows.last().map(|r| FeedCursor { created_at: r.created_at, id: r.id.clone() });
        // The database gives the newest first; a chat reads down to the newest.
        let rows: Vec<MessageRow> = rows.into_iter().rev().collect();
        Ok(FeedPage { next_before: next.as_ref().map(|c| c.created_at), next, items: self.items(community_id, rows, Self::me(keys)?.as_hex()).await?, asked })
    }

    /// A page of the comments under a post: the newest `limit` older than
    /// `before`, oldest first; the relays are asked for it (`#e` = the
    /// post) when the database holds fewer. By the date alone, as
    /// `history`; `thread_page` takes the cursor.
    pub async fn thread(&self, keys: &Keys, community_id: &str, post_id: &str, limit: i64, before: Option<i64>) -> Result<FeedPage> {
        let cursor = before.map(|b| FeedCursor { created_at: b, id: String::new() });
        self.thread_page(keys, community_id, post_id, limit, cursor.as_ref()).await
    }

    /// A page of a thread before `before` in the order `(created_at, id)`.
    pub async fn thread_page(&self, keys: &Keys, community_id: &str, post_id: &str, limit: i64, before: Option<&FeedCursor>) -> Result<FeedPage> {
        let limit = if limit <= 0 { PAGE } else { limit.min(MAX_PAGE) };
        if post_id.len() != 64 || !post_id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(MessengerError::Invalid("channel: post id".into()));
        }
        let viewer = self.viewer(keys, community_id).await?;
        let key = before.map(|c| (c.created_at, c.id.as_str()));
        let scopes = self.shown_scopes(keys, community_id, None).await?;
        let rows = db::content::thread_in(&self.env.db, community_id, post_id, key, limit, viewer.as_deref(), Some(&scopes)).await?;
        let asked = if (rows.len() as i64) < limit {
            let f = serde_json::json!({ "kinds": [wire::KIND_CONTENT], "#h": [community_id], "#e": [post_id] });
            let what = format!("thread:{post_id}");
            self.ask_page(community_id, &what, f, rows.first().map(|r| r.created_at).or(before.map(|c| c.created_at)), limit).await?
        } else {
            false
        };
        let next = rows.first().map(|r| FeedCursor { created_at: r.created_at, id: r.id.clone() });
        Ok(FeedPage { next_before: next.as_ref().map(|c| c.created_at), next, items: self.items(community_id, rows, Self::me(keys)?.as_hex()).await?, asked })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ab";

    fn id(n: u32) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[..4].copy_from_slice(&n.to_be_bytes());
        out
    }

    /// A relay of `stored` (date, id) answering a window as both ways of the
    /// pool do: the newest `limit` of the window (a relay keeps to it in a
    /// reconciliation as in a REQ), of which what the window named is not
    /// handed. By a REQ (`batch` none) newest first, as a relay sends them;
    /// by a run of NIP-77 in no order (here the oldest first, the worst for
    /// a rule that asks below the oldest) and only its first batch of them,
    /// as the pool hands through nostr-sdk 0.45.7 (`NOTES_WINDOW_AGAIN`).
    fn answer(stored: &[(i64, [u8; 32])], ask: &Outbound, batch: Option<usize>) -> Vec<(i64, [u8; 32])> {
        let Outbound::Sync { filter, local, .. } = ask else { panic!("{ask:?}") };
        let lo = filter.0["since"].as_i64().unwrap_or(0);
        let hi = filter.0["until"].as_i64().unwrap_or(i64::MAX);
        let limit = usize::try_from(filter.0["limit"].as_u64().unwrap()).unwrap();
        assert!(limit <= 500, "within what a relay hands for a REQ: {limit}");
        let named: std::collections::HashSet<String> = local.iter().map(|i| i.id.as_hex().to_string()).collect();
        let mut window: Vec<(i64, [u8; 32])> = stored.iter().filter(|(at, _)| (lo..=hi).contains(at)).copied().collect();
        window.sort_by(|a, b| b.cmp(a));
        window.truncate(limit);
        let mut out: Vec<(i64, [u8; 32])> = window.into_iter().filter(|(_, i)| !named.contains(&hex::encode(i))).collect();
        if let Some(batch) = batch {
            out.reverse();
            out.truncate(batch);
        }
        out
    }

    /// One round of the notes to `KEY` against a relay of `stored`, run to
    /// its end as the module runs it: the windows of what `held` names, each
    /// wrap handed counted and then held, the windows found cut asked again.
    /// What the relay handed, and every ask.
    fn round(held: &mut HeardWraps, stored: &[(i64, [u8; 32])], since: i64, batch: Option<usize>) -> (Vec<(i64, [u8; 32])>, Vec<Outbound>) {
        let scope = Scope::Channel { id: String::new() };
        let first = note_windows(&held.window(KEY, since, None), since, None);
        let asked = first.iter().map(|w| (w.lo, w.hi, w.held.len())).collect();
        let mut r = NoteRound { paged: false, scopes: vec![scope.clone()], windows: first, asked, ..NoteRound::default() };
        let mut queue: std::collections::VecDeque<Outbound> = r.windows.iter().map(|w| w.ask(KEY, scope.clone())).collect();
        let (mut handed, mut asks) = (Vec::new(), Vec::new());
        while let Some(ask) = queue.pop_front() {
            assert!(asks.len() < 1000, "the round never ends");
            for (at, i) in answer(stored, &ask, batch) {
                handed.push((at, i));
                // Counted as it is heard, held once it was read: the module's
                // order (`heard`, then `wrap_held`).
                r.heard(i, at);
                held.insert(KEY, &hex::encode(i), at, false);
            }
            // What the answer brought read: the spans found cut asked again
            // (`note_cut_asks`).
            for (lo, hi, named) in r.take_cut(0) {
                let mut again = held.window(KEY, lo, hi);
                again.extend(named);
                again.sort_by_key(|(at, id, _)| std::cmp::Reverse((*at, *id)));
                again.dedup_by_key(|(at, id, _)| (*at, *id));
                queue.extend(r.add(KEY, note_windows(&again, lo, hi)));
            }
            asks.push(ask);
        }
        (handed, asks)
    }

    fn stored(n: u32, from: i64, every: i64) -> Vec<(i64, [u8; 32])> {
        (0..n).map(|i| (from + i64::from(i) * every, id(i))).collect()
    }

    /// The windows of what is held: each names at most `NOTES_WINDOW_HELD`,
    /// asks for no more than a relay hands for a REQ, and together they
    /// cover the round's span with no gap; a second of many wraps stays in
    /// one window.
    #[test]
    fn the_windows_cover_the_span_and_name_at_most_their_share() {
        let mut held = HeardWraps::default();
        for (at, i) in stored(1000, 10_000, 7) {
            held.insert(KEY, &hex::encode(i), at, false);
        }
        // Thirty of one second, across the edge of a window.
        for n in 0..30 {
            held.insert(KEY, &hex::encode(id(5000 + n)), 13_000, false);
        }
        let all = held.window(KEY, 0, None);
        let windows = note_windows(&all, 0, None);
        assert!(windows.len() >= 3);
        assert_eq!(windows[0].hi, None, "the newest window reaches now");
        assert_eq!(windows.last().unwrap().lo, 0, "the oldest reaches the round's start");
        for pair in windows.windows(2) {
            assert_eq!(pair[1].hi, Some(pair[0].lo - 1), "no gap and no overlap");
        }
        assert!(windows.iter().all(|w| w.held.len() <= NOTES_WINDOW_HELD), "{:?}", windows.iter().map(|w| w.held.len()).collect::<Vec<_>>());
        assert_eq!(windows.iter().map(|w| w.held.len()).sum::<usize>(), all.len(), "each held wrap named once");
        let of_second: Vec<usize> = windows.iter().map(|w| w.held.values().filter(|at| **at == 13_000).count()).filter(|n| *n > 0).collect();
        assert_eq!(of_second, vec![30], "one second in one window");
    }

    /// A round that holds every wrap of the relay but those that came while
    /// the socket was down hands exactly those, once, and ends; asked
    /// again, nothing comes.
    #[test]
    fn a_round_that_holds_the_rest_hands_only_what_came_meanwhile() {
        let mut relay = stored(2000, 100_000, 13);
        // Three came meanwhile, dated anywhere in the two days, as a wrap is.
        let meanwhile = vec![(100_005, id(9001)), (113_000, id(9002)), (125_990, id(9003))];
        relay.extend(meanwhile.iter().copied());
        for batch in [None, Some(100), Some(1)] {
            let mut held = HeardWraps::default();
            for (at, i) in &relay {
                if !meanwhile.iter().any(|(_, m)| m == i) {
                    held.insert(KEY, &hex::encode(i), *at, false);
                }
            }
            let (handed, asks) = round(&mut held, &relay, 90_000, batch);
            let mut got = handed.clone();
            got.sort();
            assert_eq!(got, meanwhile, "only what came meanwhile");
            // A window asked once, and once more for each that brought
            // something (one at a time by the smallest batch).
            assert!(asks.len() <= 2000 / NOTES_WINDOW_HELD + 1 + 3, "{batch:?}: {}", asks.len());
            let (again, _) = round(&mut held, &relay, 90_000, batch);
            assert!(again.is_empty(), "nothing the second time: {again:?}");
        }
    }

    /// Far more came than a window asks beyond what it names: the span of a
    /// window found cut is asked again naming what came too, until every
    /// wrap of the relay was handed, each once; no ask goes twice and the
    /// round ends. The same from a round that holds next to nothing (the
    /// start of a run after a few heard live), by a REQ and by NIP-77.
    #[test]
    fn a_cut_window_is_asked_again_until_everything_came() {
        for (held_n, new_n, batch) in [(500u32, 1500u32, None), (3, 2000, None), (1, 1, None), (500, 1500, Some(100)), (3, 2000, Some(100)), (253, 150, Some(100)), (253, 150, Some(7)), (1, 1, Some(100))] {
            let mut held = HeardWraps::default();
            let old = stored(held_n, 50_000, 31);
            for (at, i) in &old {
                held.insert(KEY, &hex::encode(i), *at, false);
            }
            let new: Vec<(i64, [u8; 32])> = (0..new_n).map(|i| (50_001 + i64::from(i) * 17 % 60_000, id(100_000 + i))).collect();
            let relay: Vec<(i64, [u8; 32])> = old.iter().chain(new.iter()).copied().collect();
            let (handed, asks) = round(&mut held, &relay, 40_000, batch);
            let ids: std::collections::HashSet<[u8; 32]> = handed.iter().map(|(_, i)| *i).collect();
            assert!(new.iter().all(|(_, i)| ids.contains(i)), "{held_n}/{new_n}: every new wrap came");
            assert_eq!(ids.len(), handed.len(), "{held_n}/{new_n}/{batch:?}: each once");
            assert!(old.iter().all(|(_, i)| !ids.contains(i)), "{held_n}/{new_n}: nothing held came");
            let mut seen = std::collections::HashSet::new();
            for ask in &asks {
                let Outbound::Sync { filter, local, .. } = ask else { unreachable!() };
                assert!(seen.insert((filter.0.to_string(), local.len())), "{held_n}/{new_n}: asked twice: {}", filter.0);
            }
        }
    }

    // ─── The round of the notes to a key, through the service ──────────────

    const OWN: &str = "wss://own.example";

    /// A gift wrap to `me` of a catch-up, dated `i` seconds before the newest.
    fn wrap_to(me: &str, i: i64) -> serde_json::Value {
        serde_json::json!({ "id": format!("{i:064x}"), "kind": crate::notes::KIND_WRAP, "created_at": crate::testkit::T0 - 100 - i, "tags": [["p", me]] })
    }

    /// The ids of the channels (`OWN_ROUTE` for my own relays) the asks of
    /// the notes go to.
    fn notes_routes(asks: &[Outbound], me: &str) -> Vec<String> {
        asks.iter()
            .filter_map(|a| match a {
                Outbound::Sync { scope: Scope::Channel { id }, filter, .. } if filter.0["kinds"] == serde_json::json!([crate::notes::KIND_WRAP]) && filter.0["#p"] == serde_json::json!([me]) => Some(id.clone()),
                _ => None,
            })
            .collect()
    }

    async fn cursor(n: &crate::testkit::Node) -> Option<i64> {
        db::channels::heard_at(n.svc.db(), "", &format!("{PART_NOTES}:{}", n.me.as_hex())).await.unwrap_or_else(|e| panic!("{e}"))
    }

    /// The reviewer's sequence: a round pages the notes on the relays of a
    /// channel; five seconds later the route of my own relays is known and a
    /// catch-up comes, the channel's set being asked a moment ago. It joins
    /// the round, and as wraps of the key are held by then, the round asks
    /// in windows from then on: of my own relays, and of the channel's again
    /// over its whole span (what the rest of its pages owed). The rest of
    /// the first page, heard after, finds a window cut; a round a minute
    /// later, while that span is owed, does not move the cursor; once nothing
    /// is owed, the round closes, the cursor moves and both sets are caught.
    #[tokio::test]
    async fn a_round_of_my_own_relays_alone_keeps_what_the_round_before_owes_the_channel() {
        CATCH_UP_LIMIT_TEST.with(|c| c.set(Some(5)));
        let w = crate::testkit::World::new();
        let n = w.node().await;
        let new = crate::service::NewChannel {
            name: "News".into(),
            about: String::new(),
            picture: String::new(),
            join: crate::op::JoinMode::Open,
            history: crate::op::History::Open,
            relays: vec!["wss://r1.example".into()],
            storage: vec![crate::testkit::H1.into(), crate::testkit::H2.into()],
        };
        let (cid, _) = n.svc.create(&n.keys, new).await.unwrap_or_else(|e| panic!("create: {e}"));
        w.pump(&[&n]).await;
        let _ = n.svc.take_asks();
        let me = n.me.as_hex().to_string();
        let first = n.svc.catch_up_notes(&n.keys, &[]).await.unwrap_or_else(|e| panic!("{e}"));
        let before = cursor(&n).await;
        assert_eq!(notes_routes(&first, &me), vec![cid.clone()], "the channel's relays, paged");
        // Three of its page came, wraps that are not the channels' (held).
        for i in 0..3 {
            n.svc.heard(&wrap_to(&me, i), false).await.unwrap_or_else(|e| panic!("{e}"));
            n.svc.wrap_held(&wrap_to(&me, i), false);
        }
        w.clock.advance(5);
        let own = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}"));
        let mut routes = notes_routes(&own, &me);
        routes.sort();
        assert_eq!(routes, vec![OWN_ROUTE.to_string(), cid.clone()], "my own relays, and the channel's again: {own:?}");
        assert!(own.iter().all(|a| matches!(a, Outbound::Sync { local, filter, .. } if local.len() == 3 && filter.0.get("until").is_none())), "in windows over the whole span naming what is held: {own:?}");
        // The rest of the first page.
        for i in 3..5 {
            n.svc.heard(&wrap_to(&me, i), false).await.unwrap_or_else(|e| panic!("{e}"));
        }
        assert!(n.svc.note_cuts_pending(), "the rest counted by the windows: cut");

        // A minute on, the connections made anew: the span is still owed.
        w.clock.advance(65);
        n.svc.forget_caught();
        let again = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cursor(&n).await, before, "the cursor stays while the span is owed");
        // The span owed, in the windows of the round made anew: of the
        // channel's relays too, naming what came.
        let names = |a: &Outbound, i: i64| matches!(a, Outbound::Sync { local, .. } if local.iter().any(|l| l.id.as_hex() == format!("{i:064x}")));
        let of_channel: Vec<&Outbound> = again.iter().filter(|a| matches!(a, Outbound::Sync { scope: Scope::Channel { id }, .. } if *id == cid)).collect();
        assert!(of_channel.iter().any(|a| names(a, 3) && names(a, 4)), "the span asked of the channel's relays naming what came: {again:?}");

        // Answered; a minute with nothing owed.
        w.clock.advance(61);
        let later = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}"));
        assert!(notes_routes(&later, &me).is_empty(), "both sets caught: {later:?}");
        assert_eq!(cursor(&n).await, Some(crate::testkit::T0 - 100), "the round closed: the cursor at the newest heard");
    }

    /// A round of windows (it holds wraps of the key) whose window was found
    /// cut, its span not asked yet, when a round of the key a minute later
    /// comes (the connections made anew): the span is still asked, and the
    /// cursor does not move.
    #[tokio::test]
    async fn a_span_found_cut_is_still_asked_after_a_round_a_minute_later() {
        let w = crate::testkit::World::new();
        let n = w.node().await;
        let me = n.me.as_hex().to_string();
        for i in 0..3 {
            n.svc.wrap_held(&wrap_to(&me, i), false);
        }
        let first = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}"));
        assert!(first.iter().all(|a| matches!(a, Outbound::Sync { local, .. } if local.len() == 3)), "windows that name what is held: {first:?}");
        let before = cursor(&n).await;
        n.svc.heard(&wrap_to(&me, 50), false).await.unwrap_or_else(|e| panic!("{e}"));
        assert!(n.svc.note_cuts_pending(), "a wrap the window did not name: cut");

        w.clock.advance(61);
        n.svc.forget_caught();
        let cut = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cursor(&n).await, before, "the cursor stays while the span is owed");
        let named = format!("{:064x}", 50);
        assert!(
            cut.iter().any(|a| matches!(a, Outbound::Sync { local, .. } if local.iter().any(|i| i.id.as_hex() == named))),
            "the span asked again naming what came: {cut:?}"
        );
    }

    /// The set of relays a round asked is marked caught only once the round
    /// owes nothing: not while a span found cut waits, not in the minute its
    /// asks have to come; then it is, as of when it was asked.
    #[tokio::test]
    async fn a_set_is_caught_only_once_its_round_owes_nothing() {
        let w = crate::testkit::World::new();
        let n = w.node().await;
        let me = n.me.as_hex().to_string();
        n.svc.wrap_held(&wrap_to(&me, 0), false);
        let asked_at = n.svc.now();
        let _ = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}"));
        let caught = |n: &crate::testkit::Node| n.svc.notes_caught.lock().map(|c| c.clone()).unwrap_or_default();
        assert!(caught(&n).is_empty(), "not caught as it is asked");
        n.svc.heard(&wrap_to(&me, 9), false).await.unwrap_or_else(|e| panic!("{e}"));
        w.clock.advance(61);
        let _ = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}"));
        assert!(caught(&n).is_empty(), "not caught while a span found cut waits");
        let cut = n.svc.note_cut_asks(false).await;
        assert!(!cut.is_empty());
        w.clock.advance(30);
        let _ = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}"));
        assert!(caught(&n).is_empty(), "not caught in the minute the span asked again has to come");
        w.clock.advance(31);
        let _ = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(caught(&n).values().copied().collect::<Vec<_>>(), vec![asked_at], "caught once nothing is owed, as of when asked");
    }

    /// `run_asks` while another sender holds `notes_sending` and a span found
    /// cut waits: it returns (the other takes the span up when it lets go),
    /// it does not go round without a pause. Run on a runtime of one thread
    /// on a thread of its own, so that a loop that never yields fails the
    /// test rather than hangs it.
    #[test]
    fn run_asks_returns_while_another_sender_holds_the_cut() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap_or_else(|e| panic!("{e}"));
            rt.block_on(async {
                let w = crate::testkit::World::new();
                let n = w.node().await;
                let me = n.me.as_hex().to_string();
                n.svc.wrap_held(&wrap_to(&me, 0), false);
                let _ = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}"));
                n.svc.heard(&wrap_to(&me, 9), false).await.unwrap_or_else(|e| panic!("{e}"));
                assert!(n.svc.note_cuts_pending());
                let other = n.svc.notes_sending();
                let sent = n.svc.run_asks().await;
                let left = n.svc.note_cuts_pending();
                // The other lets go: as `send_all` and the hosts do, it asks
                // for the span then.
                drop(other);
                let taken = n.svc.note_cut_asks(false).await.len();
                let _ = tx.send((sent, left, taken));
            });
        });
        let (sent, left, taken) = rx.recv_timeout(std::time::Duration::from_secs(120)).unwrap_or_else(|e| panic!("run_asks never returned: {e}"));
        assert_eq!(sent, 0, "nothing could go while the other sender holds it");
        assert!(left, "the span still waits");
        assert!(taken > 0, "and is taken by the sender that let go last");
    }

    /// One round of the notes to me on my own relays against a relay of
    /// `stored`, run as the module runs it: the asks of the catch-up, each
    /// answered (`answer`), what it hands heard and held, then the asks the
    /// events wanted and the spans found cut, until none is left. Every wrap
    /// handed, each time it was.
    async fn own_round(n: &crate::testkit::Node, stored: &[(i64, [u8; 32])], batch: Option<usize>) -> Vec<[u8; 32]> {
        let me = n.me.as_hex().to_string();
        let mut queue: std::collections::VecDeque<Outbound> = n.svc.catch_up_notes(&n.keys, &[OWN.to_string()]).await.unwrap_or_else(|e| panic!("{e}")).into();
        let mut handed = Vec::new();
        let mut asks = 0;
        while let Some(ask) = queue.pop_front() {
            asks += 1;
            assert!(asks < 500, "the round never ends");
            // A page names nothing: the pool fetches what a run found by its
            // ids, whole; the batch of nostr-sdk only cuts a run that names.
            let batch = if matches!(&ask, Outbound::Sync { local, .. } if local.is_empty()) { None } else { batch };
            for (at, i) in answer(stored, &ask, batch) {
                handed.push(i);
                let wrap = serde_json::json!({ "id": hex::encode(i), "kind": crate::notes::KIND_WRAP, "created_at": at, "tags": [["p", me]] });
                n.svc.heard(&wrap, false).await.unwrap_or_else(|e| panic!("{e}"));
                n.svc.wrap_held(&wrap, false);
            }
            queue.extend(n.svc.take_asks());
            queue.extend(n.svc.note_cut_asks(false).await);
        }
        handed
    }

    /// A link that drops three times in a minute: one round of the notes,
    /// joined after every `forget_caught`. The first pages every wrap; the
    /// next hands exactly the three that came meanwhile, and the one after
    /// the 150 that came then (more than a window asks beyond what it
    /// names), each once; the last nothing. By a REQ and by NIP-77.
    #[tokio::test]
    async fn a_round_joined_after_the_connections_were_forgotten_hands_each_wrap_once() {
        CATCH_UP_LIMIT_TEST.with(|c| c.set(Some(200)));
        for batch in [None, Some(100)] {
            let w = crate::testkit::World::new();
            let n = w.node().await;
            let at = |i: u32| crate::testkit::T0 - 100 - i64::from(i) * 7 % 100_000;
            let mut relay: Vec<(i64, [u8; 32])> = (0..250).map(|i| (at(i), id(i))).collect();
            let first = own_round(&n, &relay, batch).await;
            assert_eq!(first.iter().collect::<std::collections::HashSet<_>>().len(), 250, "{batch:?}: the first round brings every wrap");

            for (round, new) in [(1u32, 3u32), (2, 150)] {
                let came: Vec<(i64, [u8; 32])> = (0..new).map(|i| (at(round * 10_000 + i), id(round * 10_000 + i))).collect();
                relay.extend(came.iter().copied());
                n.svc.forget_caught();
                let mut handed = own_round(&n, &relay, batch).await;
                handed.sort();
                let mut want: Vec<[u8; 32]> = came.iter().map(|(_, i)| *i).collect();
                want.sort();
                assert_eq!(handed, want, "{batch:?}: exactly the {new} that came meanwhile, each once");
            }
            n.svc.forget_caught();
            let last = own_round(&n, &relay, batch).await;
            assert!(last.is_empty(), "{batch:?}: nothing the last time: {}", last.len());
        }
    }

    /// Past its bound the oldest by date go, those of the key that holds
    /// the most first.
    #[test]
    fn the_wraps_held_are_bounded() {
        let mut held = HeardWraps::default();
        for i in 0..u32::try_from(MAX_HEARD_WRAPS).unwrap() + 10 {
            held.insert(KEY, &hex::encode(id(i)), i64::from(i), false);
        }
        held.insert("cd", &hex::encode(id(1)), 5, true);
        assert_eq!(held.len(), MAX_HEARD_WRAPS);
        assert!(held.window(KEY, 0, Some(10)).is_empty(), "the oldest went");
        assert_eq!(held.window("cd", 0, None).len(), 1);
    }
}
