// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Relay filters the runtime subscribes with. Kept as JSON (`core::Filter`)
//! so handlers and tests can inspect them without a protocol crate.

use messenger_core::outbound::Filter;
use messenger_core::pqkey::KIND_PQ_KEY;
use messenger_core::presence::{FOCUS_D, KIND_PRESENCE, PRESENCE_D};
use messenger_core::relations::{relations_d, KIND_RELATIONS, RELATIONS_MAX_PAGES};
use messenger_core::{PubKey, Timestamp};

/// Gift wraps carry a `created_at` tweaked randomly up to two days into the
/// past (NIP-59, `nostr` uses the full 0..2d range), so a live subscription
/// must start two days before "now" or it misses wraps created moments ago,
/// and a catch-up must reach as far back behind its cursor.
pub const DM_LIVE_MARGIN_SECS: i64 = 2 * 24 * 3600 + 600;

/// How late a sender may deliver an event and still have it found. The
/// outbox of a sender publishes the same signed event again until a relay
/// takes it, so an event delivered late keeps the `created_at` of its
/// first try: a written message is tried for an hour
/// ([`crate::outbox::MESSAGE_TTL_SECS`]), the person may send it
/// again by hand the next day, a receipt or a reaction is tried until it
/// leaves. A relay matches a live event against the `since` of a
/// subscription, and a catch-up asks from a `since`, so both reach this far
/// behind the margin they reason with ([`dm_inbox`], [`group_live`], the
/// catch-ups of the runtime). An event delivered later than this, while
/// this device was between two sockets, is found by no catch-up.
pub const LATE_SECS: i64 = 24 * 3600;

pub const SUB_DM_LIVE: &str = "dm-live";

/// Live inbox: every gift wrap addressed to me as it comes whose
/// `created_at` is no older than `since` less [`LATE_SECS`], and the
/// ephemeral wraps of a «typing» (kind 21059), which only come live.
/// `limit: 0`: the relay sends none of the wraps it holds, only its EOSE
/// and then what comes. nostr-sdk sends this REQ again on every new
/// connection, and without the limit each relay sent every wrap of the
/// two days again each time (up to its limit of an answer), which the
/// ingress then dropped as seen: on a link that keeps dropping, the same
/// hundreds of wraps over and over. What a relay holds is the catch-up's
/// (`Outbound::Sync` with [`dm_history`]), at the start of a session and
/// after every new connection, always after this REQ went out on it. The
/// `since` stays, and decides only which live wraps match: a wrap's
/// `created_at` lies up to two days before its signing (the callers give
/// `since` with `DM_LIVE_MARGIN_SECS` for it), and its sender may deliver
/// it up to `LATE_SECS` after that; so the filter reaches that much
/// further back. A `since` gone stale on a long socket only lets older
/// wraps match, never fewer.
pub fn dm_inbox(me: &PubKey, since: Timestamp) -> Filter {
    Filter(serde_json::json!({
        "kinds": [1059, 21059],
        "#p": [me.as_hex()],
        "since": (since.secs() - LATE_SECS).max(0),
        "limit": 0,
    }))
}

/// History window for reconciliation or catch-up.
pub fn dm_inbox_window(me: &PubKey, since: Timestamp, until: Timestamp, limit: usize) -> Filter {
    Filter(serde_json::json!({
        "kinds": [1059],
        "#p": [me.as_hex()],
        "since": since.secs(),
        "until": until.secs(),
        "limit": limit,
    }))
}

pub const SUB_PROFILES: &str = "profiles";
pub const SUB_MY_FOLLOWS: &str = "my-follows";

/// Latest kind-0 of each author (relays return the newest replaceable).
pub fn profiles(authors: &[PubKey]) -> Filter {
    Filter(serde_json::json!({
        "kinds": [0],
        "authors": authors.iter().map(|p| p.as_hex()).collect::<Vec<_>>(),
    }))
}

/// One author's profile, for on-demand lookups.
pub fn profile_of(author: &PubKey) -> Filter {
    Filter(serde_json::json!({ "kinds": [0], "authors": [author.as_hex()], "limit": 1 }))
}

/// My own follow list (kind 3), newest only.
pub fn my_follows(me: &PubKey) -> Filter {
    Filter(serde_json::json!({ "kinds": [3], "authors": [me.as_hex()], "limit": 1 }))
}

pub const SUB_DM_RELAYS: &str = "dm-relays";
/// Scope name of the DM history cursor in `msg_sync_cursors`.
pub const CURSOR_DM_INBOX: &str = "dm-inbox";
/// Upper bound of one history catch-up request.
pub const DM_HISTORY_LIMIT: usize = 2000;

/// Inbox relay lists (kind 10050) of the given authors.
pub fn dm_relays(authors: &[PubKey]) -> Filter {
    Filter(serde_json::json!({
        "kinds": [10050],
        "authors": authors.iter().map(|p| p.as_hex()).collect::<Vec<_>>(),
    }))
}

/// The relay lists of `author` itself: its inbox list (kind 10050) and
/// its NIP-65 list (kind 10002). Where the account lives, for a device
/// that was given other relays.
pub fn relay_lists_of(author: &PubKey) -> Filter {
    Filter(serde_json::json!({ "kinds": [10050, 10002], "authors": [author.as_hex()] }))
}

pub const SUB_PQ_KEYS: &str = "pq-keys";
/// The most authors one filter of key records names: a relay answers one
/// filter with 500 events at most (`max_filter_limit` of vrelay), and an
/// older relay refuses a filter whose lists multiply past 10000. The
/// records of more authors are asked by several filters, each its own
/// subscription ([`pq_keys_sub`]).
pub const PQ_KEYS_AUTHORS_MAX: usize = 500;

/// The id of the subscription of the `n`-th filter of key records: the
/// first is [`SUB_PQ_KEYS`], the next `pq-keys.1`, `pq-keys.2`…
pub fn pq_keys_sub(n: usize) -> String {
    match n {
        0 => SUB_PQ_KEYS.to_string(),
        n => format!("{SUB_PQ_KEYS}.{n}"),
    }
}

/// The key records (kind 10390, `messenger_core::pqkey`) of these people;
/// replaceable, so the relays answer with the newest of each.
pub fn pq_keys(authors: &[PubKey]) -> Filter {
    Filter(serde_json::json!({
        "kinds": [KIND_PQ_KEY],
        "authors": authors.iter().map(|p| p.as_hex()).collect::<Vec<_>>(),
    }))
}

/// One author's key record, for a lookup on demand.
pub fn pq_key_of(author: &PubKey) -> Filter {
    Filter(serde_json::json!({ "kinds": [KIND_PQ_KEY], "authors": [author.as_hex()], "limit": 1 }))
}

/// History catch-up: gift wraps for me since `since` (wire time), newest
/// `DM_HISTORY_LIMIT` at most. Used by `Outbound::Sync`.
pub fn dm_history(me: &PubKey, since: Timestamp) -> Filter {
    Filter(serde_json::json!({
        "kinds": [1059],
        "#p": [me.as_hex()],
        "since": since.secs().max(0),
        "limit": DM_HISTORY_LIMIT,
    }))
}

pub const SUB_RELATIONS: &str = "relations";

/// The snapshot of my relations: the events of my key under the given
/// pages (`messenger_core::relations`). Addressable, so the relays answer
/// with the newest of each `d` and no `since` is wanted.
fn relations_of(me: &PubKey, pages: impl Iterator<Item = usize>) -> Filter {
    Filter(serde_json::json!({
        "kinds": [KIND_RELATIONS],
        "authors": [me.as_hex()],
        "#d": pages.map(relations_d).collect::<Vec<_>>(),
    }))
}

/// The header of the snapshot alone: it says how many pages follow.
pub fn relations_header(me: &PubKey) -> Filter {
    relations_of(me, std::iter::once(0))
}

/// The pages after the header of a snapshot of `pages` events in all
/// (page 1 to the last; `pages` is clamped to what may exist).
pub fn relations_pages(me: &PubKey, pages: usize) -> Filter {
    relations_of(me, 1..pages.min(RELATIONS_MAX_PAGES))
}

/// The live subscription: the header and every page there may be, so
/// that what another device of mine publishes comes as it is published.
pub fn relations_live(me: &PubKey) -> Filter {
    relations_of(me, 0..RELATIONS_MAX_PAGES)
}

pub const SUB_GROUPS: &str = "groups";
pub const CURSOR_GROUPS: &str = "groups";
/// Group events carry their real time; the margin covers clock drift.
pub const GROUP_LIVE_MARGIN_SECS: i64 = 600;

/// Events of the groups I am in (kind 9, tag `h`), their ephemeral
/// twins (a «typing», kind 20009), which only come live, and the words of
/// their journals (kind 1009, `KIND_GROUP_JOURNAL`), which a relay keeps
/// for ever.
/// What a catch-up of the groups asks (`Outbound::Sync`): everything since
/// `since`, or all of it.
pub fn group_events(group_ids: &[String], since: Option<Timestamp>) -> Filter {
    let mut f = serde_json::json!({ "kinds": [9, 20009, 1009], "#h": group_ids });
    if let Some(s) = since {
        f["since"] = serde_json::json!(s.secs());
    }
    Filter(f)
}

/// The live subscription of the groups: the kinds of [`group_events`] as
/// they come, and nothing the relay holds (`limit: 0`: its EOSE at once,
/// then what comes). nostr-sdk sends this REQ again on every new
/// connection; without the limit each relay sent its stored events since
/// `since` again each time. What a relay holds is the history's
/// (`GroupsDriver::history_run` in the runtime, with [`group_events`]),
/// after every REQ of this subscription went out. `since` decides only
/// which live events match: the caller gives it with
/// `GROUP_LIVE_MARGIN_SECS` for the clocks, and the filter reaches
/// [`LATE_SECS`] further back for an event its sender delivers late. A
/// `since` gone stale on a long socket only lets older events match.
pub fn group_live(group_ids: &[String], since: Timestamp) -> Filter {
    Filter(serde_json::json!({
        "kinds": [9, 20009, 1009],
        "#h": group_ids,
        "since": (since.secs() - LATE_SECS).max(0),
        "limit": 0,
    }))
}

/// One window of a group's past: its events up to `until`, the newest
/// `limit` of them. What «load earlier» asks for with `Outbound::Sync`.
pub fn group_events_until(group_ids: &[String], until: Timestamp, limit: usize) -> Filter {
    Filter(serde_json::json!({ "kinds": [9], "#h": group_ids, "until": until.secs(), "limit": limit }))
}

pub const SUB_PRESENCE: &str = "presence";

/// Presence beats of the given presence keys (not user keys: a contact
/// beats from a key only its approved contacts know).
pub fn presence_of(authors: &[PubKey]) -> Filter {
    Filter(serde_json::json!({
        "kinds": [KIND_PRESENCE],
        "authors": authors.iter().map(|p| p.as_hex()).collect::<Vec<_>>(),
        "#d": [PRESENCE_D],
    }))
}

pub const SUB_FOCUS: &str = "focus";

/// The focus events of my focus key (`messenger_presence::focus`): which
/// chat my other device is in.
pub fn focus_of(author: &PubKey) -> Filter {
    Filter(serde_json::json!({
        "kinds": [KIND_PRESENCE],
        "authors": [author.as_hex()],
        "#d": [FOCUS_D],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_record_filters_ask_for_kind_10390_of_these_authors() {
        let a = PubKey::parse(&"ab".repeat(32)).unwrap();
        let b = PubKey::parse(&"cd".repeat(32)).unwrap();
        assert_eq!(pq_keys(&[a.clone(), b.clone()]).0, serde_json::json!({ "kinds": [10390], "authors": [a.as_hex(), b.as_hex()] }));
        assert_eq!(pq_key_of(&a).0, serde_json::json!({ "kinds": [10390], "authors": [a.as_hex()], "limit": 1 }));
        assert_eq!((pq_keys_sub(0).as_str(), pq_keys_sub(2).as_str()), ("pq-keys", "pq-keys.2"));
    }

    #[test]
    fn focus_filter_asks_for_the_focus_events_of_my_focus_key() {
        let a = PubKey::parse(&"ab".repeat(32)).unwrap();
        assert_eq!(focus_of(&a).0, serde_json::json!({ "kinds": [30315], "authors": [a.as_hex()], "#d": ["veydan-focus"] }));
        assert_eq!(SUB_FOCUS, "focus");
    }

    #[test]
    fn presence_filter_asks_for_our_beats_of_these_keys() {
        let a = PubKey::parse(&"ab".repeat(32)).unwrap();
        let b = PubKey::parse(&"cd".repeat(32)).unwrap();
        let f = presence_of(&[a.clone(), b.clone()]);
        assert_eq!(
            f.0,
            serde_json::json!({ "kinds": [30315], "authors": [a.as_hex(), b.as_hex()], "#d": ["veydan"] })
        );
        assert_eq!(SUB_PRESENCE, "presence");
    }

    #[test]
    fn dm_filters_target_gift_wraps_for_me() {
        let me = PubKey::parse(&"ab".repeat(32)).unwrap();
        let f = dm_inbox(&me, Timestamp(1_000_000));
        assert_eq!(f.0["kinds"], serde_json::json!([1059, 21059]), "gift wraps, and the ephemeral wraps of a typing");
        assert_eq!(f.0["#p"][0], me.as_hex());
        assert_eq!(f.0["since"], 1_000_000 - LATE_SECS, "a wrap its sender delivers a day late still matches");
        assert_eq!(dm_inbox(&me, Timestamp(100)).0["since"], 0);
        assert_eq!(f.0["limit"], 0, "the live inbox asks for nothing stored: that is the catch-up's");
        let w = dm_inbox_window(&me, Timestamp(1), Timestamp(2), 50);
        assert_eq!(w.0["until"], 2);
        assert_eq!(w.0["limit"], 50);
    }

    #[test]
    fn the_snapshot_of_relations_is_asked_by_its_pages() {
        let me = PubKey::parse(&"c".repeat(64)).unwrap();
        let header = relations_header(&me);
        assert_eq!(header.0, serde_json::json!({ "kinds": [30078], "authors": [me.as_hex()], "#d": ["veydan.relations.v1"] }));
        let pages = relations_pages(&me, 3);
        assert_eq!(pages.0["#d"], serde_json::json!(["veydan.relations.v1.1", "veydan.relations.v1.2"]));
        assert_eq!(relations_pages(&me, 1).0["#d"], serde_json::json!([]), "a header alone has no pages after it");
        assert_eq!(relations_pages(&me, 99).0["#d"].as_array().unwrap().len(), 15, "never past the last page");
        let live = relations_live(&me);
        let ds = live.0["#d"].as_array().unwrap();
        assert_eq!(ds.len(), 16);
        assert_eq!(ds[0], "veydan.relations.v1");
        assert_eq!(ds[15], "veydan.relations.v1.15");
        assert!(live.0.get("since").is_none(), "addressable: the relay gives the newest");
    }

    #[test]
    fn a_window_of_group_history_is_bounded_above() {
        let ids = vec!["a".repeat(64)];
        let since = group_events(&ids, Some(Timestamp(100)));
        assert_eq!(since.0, serde_json::json!({ "kinds": [9, 20009, 1009], "#h": ids, "since": 100 }));
        let past = group_events_until(&ids, Timestamp(500), 200);
        assert_eq!(past.0, serde_json::json!({ "kinds": [9], "#h": ids, "until": 500, "limit": 200 }));
    }

    /// The live subscription of the groups asks for nothing stored, and
    /// matches an event its sender delivered up to a day late; the
    /// catch-up's filter has no limit.
    #[test]
    fn the_live_subscription_of_the_groups_asks_nothing_stored() {
        let ids = vec!["a".repeat(64)];
        let live = group_live(&ids, Timestamp(1_000_000));
        assert_eq!(live.0, serde_json::json!({ "kinds": [9, 20009, 1009], "#h": ids, "since": 1_000_000 - LATE_SECS, "limit": 0 }));
        assert_eq!(group_live(&ids, Timestamp(100)).0["since"], 0);
        assert!(group_events(&ids, Some(Timestamp(100))).0.get("limit").is_none(), "a catch-up asks what is stored");
    }
}

