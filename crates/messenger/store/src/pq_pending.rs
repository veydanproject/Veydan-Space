// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! `msg_pq_pending`: hybrid gift wraps to me that this device could not
//! open (internal/messenger-wire.md §0, «Отложенные обёртки»): it held no
//! post-quantum secret of the account when they came, or one that does not
//! open them. Each is kept as it came, by its id, and goes through the
//! ingress again when the secret changes (`messenger_ingress::Ingress`,
//! the runtime's `pqkeys`).
//!
//! **Bounded.** Anybody may address a wrap to anybody, and one that is
//! framed as hybrid cannot be told from a real one without the secret, so
//! the table is held to [`MAX_ROWS`] wraps and [`MAX_BYTES`] of events
//! ([`put`]). A wrap whose own expiration (NIP-40, on its outside) passed
//! is worth nothing and goes, and so does one kept longer than
//! [`MAX_AGE_SECS`] ([`prune`]) — but never on one reading of the clock:
//! a sweep marks a wrap past its term, and a sweep [`OVER_CONFIRM_SECS`]
//! or more after it, that still finds it so, drops it (**Past its term**
//! below). Over a bound some wrap kept goes rather than the one that
//! comes: a flood then costs what was waiting, never what comes after it,
//! and has to go on to keep doing harm.
//!
//! **Eviction order.** While a class is over one of its bounds, wraps of
//! that class go in this order, and the wrap just put never does:
//! 1. those tried with the very keys this device holds now (`tried` is the
//!    tag `held` that [`put`] got; none on a device without a key), the
//!    lowest `seq` first;
//! 2. then the lowest `seq` of the *receive day* that holds the most of the
//!    class. The receive day is the UTC day of `received_at`
//!    (`received_at / 86400`); "the most" counts rows while the class is
//!    over its count of rows, and bytes while it is within that count and
//!    over its bytes; of two days that hold as much, the later goes first.
//!    Every row of the class counts toward its day, the wrap just put too;
//!    a day whose only row is that wrap is passed over.
//!
//! A flood therefore pays with its own day: the days before it keep what
//! they hold until the flood's day holds no more than the fullest of them,
//! and what waited longest (past the relays' 7 days, the only copy) goes
//! last. What is left: a flood that goes on every day at about a
//! thirtieth of a bound ([`MAX_AGE_SECS`] holds 30 days) levels every day to
//! that share, and within each day the wraps that came earlier than the
//! flood go first; a device with the keys of the account tells most of
//! such a flood apart by step 1.
//!
//! **What went through every key goes first.** A wrap tried with all the
//! keys this device holds now and opened by none (`tried` names them) is
//! most likely not for any of them: step 1 drops those before a wrap not
//! tried yet, and [`count`] can leave them out. This tells nothing apart on
//! a device without a key, or one whose secret is not the account's: there
//! every wrap is as likely as the next, and only step 2 holds.
//!
//! **Past its term** (row 24 of the review of 2026-12-12). A clock that
//! jumps a month ahead, once, would otherwise drop at the next sweep
//! every wrap that waits for the secret of the account, and one that was
//! behind when the wrap came would drop it early once set right. So:
//!
//! - a wrap is past its term when its own expiration is not after now, or
//!   when the later of when it came here (`received_at`, this device's
//!   clock) and its date (`created_at`, the clock of its sender, up to two
//!   days back by NIP-59) is more than [`MAX_AGE_SECS`] before now: two
//!   clocks must say it is old, so a wrap that came while this clock was
//!   behind keeps its month from the date its sender gave it (a date
//!   further ahead counts as [`MAX_AGE_SECS`] after it came: a wrap dated
//!   in years to come is kept two months at most, not for ever);
//! - a sweep marks a wrap past its term (`over_at`, migration 058), and
//!   takes the mark away from one that is not past it any more (the clock
//!   was set right); a mark ahead of the clock is made again now;
//! - a wrap goes only at a sweep that finds it past its term and marked
//!   [`OVER_CONFIRM_SECS`] or more before: two readings of the clock, a
//!   day apart, both after the jump. A clock that stays wrong for that day
//!   cannot be told from a month that went by, and a wrap then goes a
//!   day after its term, never earlier;
//! - a marked wrap is not opened ([`untried`] passes it): one whose own
//!   expiration passed is not shown after it, as before; once its mark
//!   goes it is tried again ([`Swept::cleared`]).
//!
//! **Two classes.** The wraps of this device ([`put_mine`], named when
//! they are made) and everything else. Each is held to bounds of its own
//! ([`MAX_MINE_ROWS`] and [`MAX_MINE_BYTES`] for the first) by the same
//! order, counted within the class, and [`count`] tells the second alone.
//! A wrap of this device keeps the `received_at` of when it was named.

use crate::{storage, Store};
use messenger_core::{EventId, EventSource, PubKey, RawEvent, Result, Timestamp};

/// The most wraps kept. A small hybrid wrap (a short message, a receipt, a
/// note of my own devices) weighs about 3 KB: this many are about 15 MB,
/// weeks of an active account on a device not confirmed yet.
pub const MAX_ROWS: i64 = 5_000;
/// The most bytes of events kept: the bound that holds when the wraps are
/// large (a wrap is at most about 89 KB, a relay's event 128 KiB).
pub const MAX_BYTES: i64 = 32 * 1024 * 1024;
/// How long a wrap is kept. The relays keep one for 7 days; past that the
/// table is the only copy this device has, and a device left unconfirmed
/// for more than a month takes the older history from the archive or from
/// nowhere, as a new device does.
pub const MAX_AGE_SECS: i64 = 30 * 86_400;
/// How long after a sweep found a wrap past its term another must still
/// find it so before it goes (the module's **Past its term**).
pub const OVER_CONFIRM_SECS: i64 = 86_400;
/// The bounds of the wraps this device made itself ([`put_mine`]): its own
/// copies and the notes to its other devices, sealed to a key of the
/// account it cannot open with. Apart from the others, so that a device
/// in use while it waits for the secret does not push out what was sent
/// to it by what it sends.
pub const MAX_MINE_ROWS: i64 = 2_000;
pub const MAX_MINE_BYTES: i64 = 8 * 1024 * 1024;

/// What [`put`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Put {
    /// The wrap was not kept before.
    pub new: bool,
    /// How many older wraps went to keep the table within its bounds.
    pub dropped: u64,
}

/// What the table holds of one wrap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waits {
    /// What names the key that did not open it; `None`: no key was held.
    pub tried: Option<String>,
    /// The event is kept (a wrap of this device no relay brought back yet
    /// is named without it).
    pub kept: bool,
    /// This device made the wrap ([`put_mine`]).
    pub mine: bool,
}

/// The bounds of one of the two classes of rows: `(rows, bytes)`.
fn bounds(mine: bool) -> (i64, i64) {
    if mine {
        (MAX_MINE_ROWS, MAX_MINE_BYTES)
    } else {
        (MAX_ROWS, MAX_BYTES)
    }
}

/// One receive day of a class, as [`trim`] weighs it.
#[derive(Clone, Copy, Debug)]
struct Day {
    /// The UTC day of `received_at`: `received_at / 86400`.
    day: i64,
    rows: i64,
    bytes: i64,
    /// The rows that may go: all but the row just put.
    free: i64,
}

/// Holds the rows of one class to its bounds, in the order the module
/// tells (**Eviction order**): the rows tried with the keys `held` names,
/// the oldest first; then the oldest of the receive day that holds the
/// most of the class, rows when it is over its count, bytes when it is
/// over its bytes alone, the later day of two as full; never the row
/// `newest`. How many went.
async fn trim(tx: &mut sqlx::SqliteConnection, mine: bool, newest: i64, held: Option<&str>) -> Result<u64> {
    let (max_rows, max_bytes) = bounds(mine);
    let mut dropped = 0;
    loop {
        // The class by receive day: one grouped scan of a few thousand
        // rows at most (a full scan, as the sum before it was).
        let days: Vec<Day> = sqlx::query_as::<_, (i64, i64, i64, i64)>(
            "SELECT received_at / 86400, COUNT(*), SUM(bytes), SUM(seq != ?) FROM msg_pq_pending WHERE mine = ? GROUP BY 1",
        )
        .bind(newest)
        .bind(mine)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?
        .into_iter()
        .map(|(day, rows, bytes, free)| Day { day, rows, bytes, free })
        .collect();
        let rows: i64 = days.iter().map(|d| d.rows).sum();
        let bytes: i64 = days.iter().map(|d| d.bytes).sum();
        if rows <= max_rows && bytes <= max_bytes {
            break;
        }
        // Over the count: up to the surplus at once, days weighed by their
        // rows. Over the bytes alone: one row, days weighed by their bytes,
        // and the sums again.
        let by_rows = rows > max_rows;
        let surplus = if by_rows { rows - max_rows } else { 1 };
        // What went through the keys of now, wherever it came.
        let gone = match held {
            Some(held) => sqlx::query(
                "DELETE FROM msg_pq_pending WHERE seq IN (
                     SELECT seq FROM msg_pq_pending WHERE mine = ? AND seq != ? AND tried = ? ORDER BY seq LIMIT ?)",
            )
            .bind(mine)
            .bind(newest)
            .bind(held)
            .bind(surplus)
            .execute(&mut *tx)
            .await
            .map_err(storage)?
            .rows_affected(),
            None => 0,
        };
        if gone > 0 {
            dropped += gone;
            continue;
        }
        // The fullest day with a row that may go; of two as full, the later.
        let weight = |d: &Day| if by_rows { d.rows } else { d.bytes };
        let mut open: Vec<Day> = days.into_iter().filter(|d| d.free > 0).collect();
        open.sort_by_key(|d| std::cmp::Reverse((weight(d), d.day)));
        let Some(top) = open.first() else { break };
        // As many as keep it the fullest (the next one on a tie), so that
        // a surplus taken at once goes as one row at a time would.
        let take = match (by_rows, open.get(1)) {
            (true, Some(next)) => surplus.min((top.rows - next.rows).max(1)),
            (true, None) => surplus,
            (false, _) => 1,
        };
        let gone = sqlx::query(
            "DELETE FROM msg_pq_pending WHERE seq IN (
                 SELECT seq FROM msg_pq_pending WHERE mine = ? AND seq != ? AND received_at / 86400 = ? ORDER BY seq LIMIT ?)",
        )
        .bind(mine)
        .bind(newest)
        .bind(top.day)
        .bind(take)
        .execute(&mut *tx)
        .await
        .map_err(storage)?
        .rows_affected();
        if gone == 0 {
            break;
        }
        dropped += gone;
    }
    Ok(dropped)
}

/// Keeps `raw` (or, for a wrap kept already, notes the key that did not
/// open it): `expires_at` is the expiration its outside names, `tried`
/// what names the keys held when it did not open (`None`: none was held,
/// or it was not tried at all). A wrap of this device named by
/// [`put_mine`] gets its event here and stays of its class. When the class
/// is over its bounds the wraps tried with these very keys go first, then
/// the oldest of the fullest receive day (the module's **Eviction
/// order**); the one just put stays, whatever it weighs. `now` is the
/// receive time of a new row; a row kept or named before keeps its own.
pub async fn put(store: &Store, raw: &RawEvent, expires_at: Option<i64>, tried: Option<&str>, now: i64) -> Result<Put> {
    let mut tx = store.pool().begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    let put = put_in(&mut tx, raw, expires_at, tried, now).await?;
    tx.commit().await.map_err(storage)?;
    Ok(put)
}

/// A hybrid wrap that stands in `msg_events_raw` as seen and was never
/// read (a build from before the hybrid wrap took it for one it could not
/// read and kept its id) comes here to wait, not tried, and is seen no
/// more: both or neither. The bounds hold as for [`put`].
pub async fn put_from_seen(store: &Store, raw: &RawEvent, expires_at: Option<i64>, now: i64) -> Result<Put> {
    let mut tx = store.pool().begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    let put = put_in(&mut tx, raw, expires_at, None, now).await?;
    sqlx::query("DELETE FROM msg_events_raw WHERE event_id = ?").bind(raw.id.as_hex()).execute(&mut *tx).await.map_err(storage)?;
    tx.commit().await.map_err(storage)?;
    Ok(put)
}

async fn put_in(tx: &mut sqlx::SqliteConnection, raw: &RawEvent, expires_at: Option<i64>, tried: Option<&str>, now: i64) -> Result<Put> {
    let json = raw.json.to_string();
    let source = serde_json::to_string(&raw.source).unwrap_or_else(|_| "{}".into());
    let before: Option<(i64, bool, bool)> = sqlx::query_as("SELECT seq, raw_json != '', mine FROM msg_pq_pending WHERE event_id = ?")
        .bind(raw.id.as_hex())
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
    let (new, dropped) = match before {
        // Kept already: only the key that did not open it changes.
        Some((_, true, _)) => {
            sqlx::query("UPDATE msg_pq_pending SET tried = ? WHERE event_id = ?")
                .bind(tried)
                .bind(raw.id.as_hex())
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
            (false, 0)
        }
        // Named by this device when it made it: the event comes now.
        Some((seq, false, mine)) => {
            sqlx::query("UPDATE msg_pq_pending SET tried = ?, bytes = ?, source_json = ?, raw_json = ? WHERE seq = ?")
                .bind(tried)
                .bind(json.len() as i64)
                .bind(&source)
                .bind(&json)
                .bind(seq)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
            (true, trim(tx, mine, seq, tried).await?)
        }
        None => {
            let seq = sqlx::query(
                "INSERT INTO msg_pq_pending (event_id, created_at, received_at, expires_at, bytes, tried, source_json, raw_json, mine)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0)",
            )
            .bind(raw.id.as_hex())
            .bind(raw.created_at.secs())
            .bind(now)
            .bind(expires_at)
            .bind(json.len() as i64)
            .bind(tried)
            .bind(&source)
            .bind(&json)
            .execute(&mut *tx)
            .await
            .map_err(storage)?
            .last_insert_rowid();
            (true, trim(tx, false, seq, tried).await?)
        }
    };
    Ok(Put { new, dropped })
}

/// Names the wrap `id` as one this device made for its own account and
/// cannot open: when a relay brings it back it is kept as such ([`put`]),
/// apart from what others sent. Nothing changes for a wrap named or kept
/// already.
pub async fn put_mine(store: &Store, id: &EventId, created_at: i64, expires_at: Option<i64>, now: i64) -> Result<()> {
    let mut tx = store.pool().begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    let res = sqlx::query(
        "INSERT OR IGNORE INTO msg_pq_pending (event_id, created_at, received_at, expires_at, bytes, tried, source_json, raw_json, mine)
         VALUES (?, ?, ?, ?, 0, NULL, 'null', '', 1)",
    )
    .bind(id.as_hex())
    .bind(created_at)
    .bind(now)
    .bind(expires_at)
    .execute(&mut *tx)
    .await
    .map_err(storage)?;
    if res.rows_affected() == 1 {
        trim(&mut tx, true, res.last_insert_rowid(), None).await?;
    }
    tx.commit().await.map_err(storage)?;
    Ok(())
}

/// What the table holds of the wrap `id`, `None` when nothing.
pub async fn waits(store: &Store, id: &EventId) -> Result<Option<Waits>> {
    let row: Option<(Option<String>, bool, bool)> = sqlx::query_as("SELECT tried, raw_json != '', mine FROM msg_pq_pending WHERE event_id = ?")
        .bind(id.as_hex())
        .fetch_optional(store.pool())
        .await
        .map_err(storage)?;
    Ok(row.map(|(tried, kept, mine)| Waits { tried, kept, mine }))
}

/// The wrap `id` is kept no more (opened, or refused for good). Whether it
/// was kept or named.
pub async fn remove(store: &Store, id: &EventId) -> Result<bool> {
    let res = sqlx::query("DELETE FROM msg_pq_pending WHERE event_id = ?").bind(id.as_hex()).execute(store.pool()).await.map_err(storage)?;
    Ok(res.rows_affected() > 0)
}

/// The row `seq` is kept no more: its event does not read, and never will.
pub async fn remove_seq(store: &Store, seq: i64) -> Result<()> {
    sqlx::query("DELETE FROM msg_pq_pending WHERE seq = ?").bind(seq).execute(store.pool()).await.map_err(storage)?;
    Ok(())
}

/// How many wraps of others wait: what `pq_pending` of the runtime tells.
/// Not the wraps this device made itself ([`put_mine`]). With
/// `tried_with`, not those tried with the keys it names either: they
/// stay in the table (the same wrap brought again is not tried again) and
/// wait for nothing these keys could give. A wrap is not a message:
/// receipts, reactions and the notes of my other devices are wraps too,
/// and nothing tells them apart before they open.
pub async fn count(store: &Store, tried_with: Option<&str>) -> Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM msg_pq_pending WHERE mine = 0 AND (? IS NULL OR tried IS NOT ?)")
        .bind(tried_with)
        .bind(tried_with)
        .fetch_one(store.pool())
        .await
        .map_err(storage)
}

/// The condition «past its term» at the clock `?1` (the module's **Past
/// its term**): its own expiration is not after now, or the later of when
/// it came and its date (counted at most [`MAX_AGE_SECS`] past when it
/// came) is more than [`MAX_AGE_SECS`] (`?2`) before now.
const OVER: &str =
    "((expires_at IS NOT NULL AND expires_at <= ?1) OR MAX(received_at, MIN(created_at, received_at + ?2)) < ?1 - ?2)";

/// What a sweep ([`prune`]) did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// The wraps that went.
    pub gone: u64,
    /// The wraps whose mark went (the clock was set right): they are to be
    /// tried again ([`untried`] passed them while they were marked).
    pub cleared: u64,
}

/// One sweep at the clock `now` (the module's **Past its term**): the
/// wraps past their term and marked so [`OVER_CONFIRM_SECS`] or more
/// before go; the others past it are marked (a mark ahead of the clock is
/// made again now); the mark of one no longer past it goes.
pub async fn prune(store: &Store, now: i64) -> Result<Swept> {
    let mut tx = store.pool().begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    let cleared = sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE msg_pq_pending SET over_at = NULL WHERE over_at IS NOT NULL AND NOT {OVER}")))
        .bind(now)
        .bind(MAX_AGE_SECS)
        .execute(&mut *tx)
        .await
        .map_err(storage)?
        .rows_affected();
    let gone = sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM msg_pq_pending WHERE {OVER} AND over_at IS NOT NULL AND over_at <= ?1 - ?3")))
        .bind(now)
        .bind(MAX_AGE_SECS)
        .bind(OVER_CONFIRM_SECS)
        .execute(&mut *tx)
        .await
        .map_err(storage)?
        .rows_affected();
    sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE msg_pq_pending SET over_at = ?1 WHERE {OVER} AND (over_at IS NULL OR over_at > ?1)")))
        .bind(now)
        .bind(MAX_AGE_SECS)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
    tx.commit().await.map_err(storage)?;
    Ok(Swept { gone, cleared })
}

/// Up to `limit` wraps kept and not tried with the key `tag` names, in the
/// order they came, after the row `after` (0 for the start): `(seq,
/// event)`. A row whose event does not read is `None`; its `seq` still
/// moves the caller on. A wrap the last sweep found past its term is not
/// among them ([`prune`]): it is not opened while it waits to go, and is
/// tried again once a sweep takes the mark away ([`Swept::cleared`]).
pub async fn untried(store: &Store, tag: &str, after: i64, limit: i64) -> Result<Vec<(i64, Option<RawEvent>)>> {
    let rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT seq, source_json, raw_json FROM msg_pq_pending
         WHERE seq > ? AND raw_json != '' AND tried IS NOT ? AND over_at IS NULL ORDER BY seq LIMIT ?",
    )
    .bind(after)
    .bind(tag)
    .bind(limit)
    .fetch_all(store.pool())
    .await
    .map_err(storage)?;
    Ok(rows.into_iter().map(|(seq, source, json)| (seq, event_of(&source, &json))).collect())
}

/// The event of a row, as the ingress takes one.
fn event_of(source: &str, json: &str) -> Option<RawEvent> {
    let json: serde_json::Value = serde_json::from_str(json).ok()?;
    Some(RawEvent {
        id: EventId::parse(json["id"].as_str()?)?,
        kind: u16::try_from(json["kind"].as_u64()?).ok()?,
        pubkey: PubKey::parse(json["pubkey"].as_str()?)?,
        created_at: Timestamp(json["created_at"].as_i64()?),
        source: serde_json::from_str(source).ok()?,
        json,
    })
}

/// `(id, created_at, source)` of the wraps kept since `since`: they belong
/// to the local set of the reconciliation with the relays beside
/// `events_raw::items_since_with_source`, or a relay would send each of
/// them again at every catch-up. A wrap of this device no relay brought
/// back yet is not among them: the catch-up is what brings it.
pub async fn items_since_with_source(store: &Store, since: i64) -> Result<Vec<(EventId, i64, Option<EventSource>)>> {
    let rows: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT event_id, created_at, source_json FROM msg_pq_pending WHERE created_at >= ? AND raw_json != '' ORDER BY created_at DESC",
    )
    .bind(since)
    .fetch_all(store.pool())
    .await
    .map_err(storage)?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, at, source)| Some((EventId::parse(&id)?, at, serde_json::from_str::<EventSource>(&source).ok())))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_core::RelayUrl;
    use std::collections::BTreeSet;

    fn raw(n: u64, bytes: usize) -> RawEvent {
        let id = format!("{n:064x}");
        RawEvent {
            id: EventId::parse(&id).unwrap(),
            kind: 1059,
            pubkey: PubKey::parse(&"ab".repeat(32)).unwrap(),
            created_at: Timestamp(1_000 + n as i64),
            json: serde_json::json!({ "id": id, "kind": 1059, "pubkey": "ab".repeat(32), "created_at": 1_000 + n, "content": "U".repeat(bytes) }),
            source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
        }
    }

    async fn tried_of(s: &Store, id: &EventId) -> Result<Option<Option<String>>> {
        Ok(waits(s, id).await?.map(|w| w.tried))
    }

    async fn ids(s: &Store, tag: &str) -> Vec<String> {
        untried(s, tag, 0, 100_000).await.unwrap().into_iter().filter_map(|(_, e)| e).map(|e| e.id.as_hex().to_string()).collect()
    }

    #[tokio::test]
    async fn a_wrap_is_kept_once_and_comes_back_as_it_came() {
        let s = Store::open_in_memory().await.unwrap();
        let w = raw(1, 10);
        assert_eq!(put(&s, &w, Some(77), None, 100).await.unwrap(), Put { new: true, dropped: 0 });
        assert_eq!(put(&s, &w, Some(77), None, 200).await.unwrap(), Put { new: false, dropped: 0 }, "the same id again is no second row");
        assert_eq!(count(&s, None).await.unwrap(), 1);
        assert_eq!(tried_of(&s, &w.id).await.unwrap(), Some(None));
        let back = untried(&s, "1:aa", 0, 10).await.unwrap().remove(0).1.unwrap();
        assert_eq!((back.id, back.kind, back.created_at, back.source, back.json), (w.id.clone(), 1059, w.created_at, w.source.clone(), w.json.clone()));
        assert_eq!(items_since_with_source(&s, 0).await.unwrap(), vec![(w.id.clone(), 1_001, Some(w.source.clone()))]);
        assert!(items_since_with_source(&s, 2_000).await.unwrap().is_empty());
        assert!(remove(&s, &w.id).await.unwrap());
        assert!(!remove(&s, &w.id).await.unwrap());
        assert_eq!((count(&s, None).await.unwrap(), tried_of(&s, &w.id).await.unwrap()), (0, None));
    }

    #[tokio::test]
    async fn a_wrap_is_not_handed_out_twice_for_the_key_that_did_not_open_it() {
        let s = Store::open_in_memory().await.unwrap();
        let (a, b) = (raw(1, 10), raw(2, 10));
        put(&s, &a, None, None, 100).await.unwrap();
        put(&s, &b, None, Some("1:aa"), 100).await.unwrap();
        assert_eq!(ids(&s, "1:aa").await, vec![a.id.as_hex().to_string()], "b was tried with this key");
        assert_eq!(ids(&s, "2:bb").await.len(), 2, "another key tries both");
        put(&s, &a, None, Some("1:aa"), 150).await.unwrap();
        assert!(ids(&s, "1:aa").await.is_empty());
        assert_eq!(tried_of(&s, &a.id).await.unwrap(), Some(Some("1:aa".into())));
        // Paged by the order they came in.
        let page = untried(&s, "2:bb", 0, 1).await.unwrap();
        assert_eq!(page.len(), 1);
        let next = untried(&s, "2:bb", page[0].0, 10).await.unwrap();
        assert_eq!(next.len(), 1);
        assert_ne!(page[0].0, next[0].0);
    }

    #[tokio::test]
    async fn a_flood_past_the_count_drops_the_wraps_that_came_first() {
        let s = Store::open_in_memory().await.unwrap();
        let over = 25u64;
        let mut dropped = 0;
        for n in 0..(MAX_ROWS as u64 + over) {
            dropped += put(&s, &raw(n, 4), None, None, 100).await.unwrap().dropped;
        }
        assert_eq!(count(&s, None).await.unwrap(), MAX_ROWS);
        assert_eq!(dropped, over);
        assert_eq!(tried_of(&s, &raw(0, 4).id).await.unwrap(), None, "the first went");
        assert_eq!(tried_of(&s, &raw(over - 1, 4).id).await.unwrap(), None);
        assert_eq!(tried_of(&s, &raw(over, 4).id).await.unwrap(), Some(None), "the rest stayed");
        assert_eq!(tried_of(&s, &raw(MAX_ROWS as u64 + over - 1, 4).id).await.unwrap(), Some(None), "the last one is kept");
    }

    #[tokio::test]
    async fn what_went_through_every_key_is_not_counted_and_goes_first() {
        let s = Store::open_in_memory().await.unwrap();
        let tag = "2:bb+1:aa";
        // The oldest was never tried; then one tried with a key of before,
        // one with the keys of now; the rest came without a key.
        put(&s, &raw(0, 4), None, None, 100).await.unwrap();
        put(&s, &raw(1, 4), None, Some("1:aa"), 100).await.unwrap();
        put(&s, &raw(2, 4), None, Some(tag), 100).await.unwrap();
        assert_eq!(count(&s, None).await.unwrap(), 3);
        assert_eq!(count(&s, Some(tag)).await.unwrap(), 2, "the one these keys did not open waits for nothing");
        assert_eq!(count(&s, Some("1:aa")).await.unwrap(), 2);
        for n in 3..MAX_ROWS as u64 {
            put(&s, &raw(n, 4), None, None, 100).await.unwrap();
        }
        assert_eq!(count(&s, None).await.unwrap(), MAX_ROWS);
        // Over the bound, by a wrap these keys do not open: the one tried
        // with them goes, not the oldest.
        let over = put(&s, &raw(9_000, 4), None, Some(tag), 100).await.unwrap();
        assert_eq!(over, Put { new: true, dropped: 1 });
        assert_eq!(tried_of(&s, &raw(2, 4).id).await.unwrap(), None, "tried with everything: the first to go");
        assert_eq!(tried_of(&s, &raw(0, 4).id).await.unwrap(), Some(None), "the oldest, never tried, stays");
        assert_eq!(tried_of(&s, &raw(1, 4).id).await.unwrap(), Some(Some("1:aa".into())), "tried with another key: as good as not tried");
        // Again: the newest is never the one to go, so the oldest of the
        // rest does.
        put(&s, &raw(9_001, 4), None, Some(tag), 100).await.unwrap();
        assert_eq!(tried_of(&s, &raw(9_000, 4).id).await.unwrap(), None);
        assert_eq!(tried_of(&s, &raw(9_001, 4).id).await.unwrap(), Some(Some(tag.into())));
        assert_eq!(tried_of(&s, &raw(0, 4).id).await.unwrap(), Some(None));
        // Without a key nothing is told apart: the oldest goes.
        put(&s, &raw(9_002, 4), None, None, 100).await.unwrap();
        assert_eq!(tried_of(&s, &raw(0, 4).id).await.unwrap(), None);
        assert_eq!(count(&s, None).await.unwrap(), MAX_ROWS);
        assert_eq!(count(&s, Some(tag)).await.unwrap(), MAX_ROWS - 1);
        // A row that does not read goes by its number.
        let seq = untried(&s, "9:zz", 0, 1).await.unwrap()[0].0;
        remove_seq(&s, seq).await.unwrap();
        assert_eq!(count(&s, None).await.unwrap(), MAX_ROWS - 1);
    }

    #[tokio::test]
    async fn a_wrap_taken_back_from_what_was_seen_waits_untried_and_is_seen_no_more() {
        let s = Store::open_in_memory().await.unwrap();
        let (w, other) = (raw(1, 10), raw(2, 10));
        assert!(crate::events_raw::insert_if_new(&s, &w).await.unwrap());
        assert!(crate::events_raw::insert_if_new(&s, &other).await.unwrap());
        assert_eq!(put_from_seen(&s, &w, Some(77), 100).await.unwrap(), Put { new: true, dropped: 0 });
        assert!(!crate::events_raw::contains(&s, &w.id).await.unwrap());
        assert!(crate::events_raw::contains(&s, &other.id).await.unwrap(), "nothing else moves");
        assert_eq!(waits(&s, &w.id).await.unwrap(), Some(Waits { tried: None, kept: true, mine: false }));
        assert_eq!(ids(&s, "1:aa").await, vec![w.id.as_hex().to_string()], "to be tried with whatever key is held");
        // Again (a pass that was cut short): the same row, nothing lost.
        assert_eq!(put_from_seen(&s, &w, Some(77), 150).await.unwrap(), Put { new: false, dropped: 0 });
        assert_eq!(count(&s, None).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn large_wraps_are_held_to_the_bytes_and_the_newest_always_stays() {
        let s = Store::open_in_memory().await.unwrap();
        let each = 4 * 1024 * 1024;
        for n in 0..12u64 {
            put(&s, &raw(n, each), None, None, 100).await.unwrap();
        }
        let (rows, bytes): (i64, i64) =
            sqlx::query_as("SELECT COUNT(*), SUM(bytes) FROM msg_pq_pending").fetch_one(s.pool()).await.unwrap();
        assert!(bytes <= MAX_BYTES, "{bytes}");
        assert_eq!(rows, 7, "seven of 4 MiB and a little fit 32 MiB");
        assert_eq!(tried_of(&s, &raw(11, each).id).await.unwrap(), Some(None));
        assert_eq!(tried_of(&s, &raw(4, each).id).await.unwrap(), None);
        // One wrap over the whole bound alone is still kept: it is all there is.
        let huge = raw(99, MAX_BYTES as usize + 1);
        assert!(put(&s, &huge, None, None, 100).await.unwrap().new);
        assert_eq!(count(&s, None).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn an_expired_wrap_and_one_kept_too_long_go() {
        let s = Store::open_in_memory().await.unwrap();
        let now = 10_000_000;
        put(&s, &raw(1, 4), Some(now - 1), None, now - 10).await.unwrap();
        put(&s, &raw(2, 4), Some(now + 60), None, now - 10).await.unwrap();
        put(&s, &raw(3, 4), None, None, now - MAX_AGE_SECS - 1).await.unwrap();
        put(&s, &raw(4, 4), None, None, now - MAX_AGE_SECS + 60).await.unwrap();
        // The first sweep that finds them past their term only marks them.
        assert_eq!(prune(&s, now).await.unwrap().gone, 0);
        assert_eq!(count(&s, None).await.unwrap(), 4);
        // Another the same day still keeps them; one a day later drops them.
        assert_eq!(prune(&s, now + OVER_CONFIRM_SECS - 1).await.unwrap().gone, 0);
        assert_eq!(prune(&s, now + OVER_CONFIRM_SECS).await.unwrap().gone, 2);
        assert_eq!(tried_of(&s, &raw(1, 4).id).await.unwrap(), None);
        assert_eq!(tried_of(&s, &raw(3, 4).id).await.unwrap(), None);
        assert_eq!(count(&s, None).await.unwrap(), 2);
        assert_eq!(prune(&s, now + OVER_CONFIRM_SECS).await.unwrap().gone, 0);
    }

    /// A wrap of number `n` dated `created_at` by its sender.
    fn dated(n: u64, created_at: i64) -> RawEvent {
        RawEvent { created_at: Timestamp(created_at), ..raw(n, 4) }
    }

    async fn over_at(s: &Store, n: u64) -> Option<i64> {
        sqlx::query_scalar("SELECT over_at FROM msg_pq_pending WHERE event_id = ?")
            .bind(format!("{n:064x}"))
            .fetch_one(s.pool())
            .await
            .unwrap()
    }

    /// Row 24 of the review of 2026-12-12: a clock that jumps a month
    /// ahead, once, drops nothing that waits; set right, it takes the marks
    /// away, and a wrap that is really past its term still goes, a day
    /// after a sweep first found it so.
    #[tokio::test]
    async fn a_clock_ahead_for_one_reading_drops_nothing_that_waits() {
        let s = Store::open_in_memory().await.unwrap();
        let now = 1_800_000_000;
        put(&s, &dated(1, now - 100), None, None, now - 60).await.unwrap();
        put(&s, &dated(2, now - 100), Some(now + 3_600), None, now - 60).await.unwrap();
        put(&s, &dated(3, now - MAX_AGE_SECS - 10), None, None, now - MAX_AGE_SECS - 5).await.unwrap();
        // The clock jumps 40 days ahead: every wrap seems past its term.
        let ahead = now + 40 * 86_400;
        assert_eq!(prune(&s, ahead).await.unwrap().gone, 0, "one reading drops nothing");
        assert_eq!(over_at(&s, 1).await, Some(ahead));
        assert_eq!(over_at(&s, 2).await, Some(ahead));
        assert!(ids(&s, "1:aa").await.is_empty(), "a marked wrap is not opened");
        // Set right: the marks of those not past their term go, the one
        // really past it is marked anew at the right time.
        assert_eq!(prune(&s, now + 600).await.unwrap(), Swept { gone: 0, cleared: 2 });
        assert_eq!(ids(&s, "1:aa").await, [format!("{:064x}", 1), format!("{:064x}", 2)], "tried again");
        assert_eq!(over_at(&s, 1).await, None);
        assert_eq!(over_at(&s, 2).await, None);
        assert_eq!(over_at(&s, 3).await, Some(now + 600), "a mark ahead of the clock is made again now");
        assert_eq!(count(&s, None).await.unwrap(), 3);
        // A day later the old one goes, and only it.
        assert_eq!(prune(&s, now + 600 + OVER_CONFIRM_SECS).await.unwrap().gone, 1);
        assert_eq!(kept(&s).await, set([1, 2]));
        // The sweep a day later found the expiration of the second past on
        // a right clock and marked it: a jump now is its second reading.
        // The first is only marked again, from scratch.
        assert_eq!(prune(&s, ahead).await.unwrap().gone, 1);
        assert_eq!(over_at(&s, 1).await, Some(ahead));
        assert_eq!(prune(&s, now + 2 * 86_400).await.unwrap().gone, 0);
        assert_eq!(over_at(&s, 1).await, None);
        assert_eq!(kept(&s).await, set([1]));
    }

    /// The clock was behind when the wrap came: its own date keeps it its
    /// month once the clock is set right; a date years ahead buys it two
    /// months at most.
    #[tokio::test]
    async fn a_wrap_that_came_while_the_clock_was_behind_keeps_its_month() {
        let s = Store::open_in_memory().await.unwrap();
        let now = 1_800_000_000;
        let day = 86_400;
        // Came while the clock read 20 days behind; dated by its sender now.
        put(&s, &dated(1, now - 3_600), None, None, now - 20 * day).await.unwrap();
        // Came on a right clock 40 days ago; dated then.
        put(&s, &dated(2, now - 40 * day), None, None, now - 40 * day).await.unwrap();
        // Dated ten years ahead: one came 61 days ago, one 10 days ago.
        put(&s, &dated(3, now + 3_650 * day), None, None, now - 61 * day).await.unwrap();
        put(&s, &dated(4, now + 3_650 * day), None, None, now - 10 * day).await.unwrap();
        // 25 days on, 45 since the first came by the clock of then: its own
        // date keeps it; the second and the third are past their term.
        let later = now + 25 * day;
        assert_eq!(prune(&s, later).await.unwrap().gone, 0);
        assert_eq!(prune(&s, later + OVER_CONFIRM_SECS).await.unwrap().gone, 2);
        assert_eq!(kept(&s).await, set([1, 4]));
    }

    /// A wrap of this device named before its event came (`put_mine`)
    /// keeps the same rule.
    #[tokio::test]
    async fn a_named_wrap_of_this_device_goes_on_two_readings_too() {
        let s = Store::open_in_memory().await.unwrap();
        let now = 1_800_000_000;
        put_mine(&s, &raw(5, 4).id, now - MAX_AGE_SECS - 100, None, now - MAX_AGE_SECS - 100).await.unwrap();
        assert_eq!(prune(&s, now).await.unwrap().gone, 0);
        assert!(waits(&s, &raw(5, 4).id).await.unwrap().is_some());
        assert_eq!(prune(&s, now + OVER_CONFIRM_SECS).await.unwrap().gone, 1);
        assert!(waits(&s, &raw(5, 4).id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_wrap_of_this_device_is_named_first_kept_when_it_comes_back_and_never_counted() {
        let s = Store::open_in_memory().await.unwrap();
        let w = raw(7, 10);
        put_mine(&s, &w.id, 1_007, None, 100).await.unwrap();
        put_mine(&s, &w.id, 1_007, None, 150).await.unwrap();
        assert_eq!(waits(&s, &w.id).await.unwrap(), Some(Waits { tried: None, kept: false, mine: true }));
        assert_eq!(count(&s, None).await.unwrap(), 0);
        assert!(ids(&s, "1:aa").await.is_empty(), "nothing to try before the event is here");
        assert!(items_since_with_source(&s, 0).await.unwrap().is_empty(), "the relay is still asked for it");
        // The relay brings it back.
        assert_eq!(put(&s, &w, None, None, 200).await.unwrap(), Put { new: true, dropped: 0 });
        assert_eq!(waits(&s, &w.id).await.unwrap(), Some(Waits { tried: None, kept: true, mine: true }));
        assert_eq!(count(&s, None).await.unwrap(), 0, "still not one of what others sent");
        assert_eq!(ids(&s, "1:aa").await, vec![w.id.as_hex().to_string()]);
        assert_eq!(items_since_with_source(&s, 0).await.unwrap().len(), 1);
        // A wrap of somebody else that was kept first is not made mine.
        let other = raw(8, 10);
        put(&s, &other, None, None, 200).await.unwrap();
        put_mine(&s, &other.id, 1_008, None, 210).await.unwrap();
        assert_eq!(waits(&s, &other.id).await.unwrap().map(|w| w.mine), Some(false));
        assert_eq!(count(&s, None).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn the_wraps_of_this_device_never_push_out_those_of_others() {
        let s = Store::open_in_memory().await.unwrap();
        let theirs = raw(1, 4);
        put(&s, &theirs, None, None, 100).await.unwrap();
        for n in 0..(MAX_MINE_ROWS as u64 + 10) {
            let mine = raw(1_000 + n, 4);
            put_mine(&s, &mine.id, 1, None, 100).await.unwrap();
            put(&s, &mine, None, None, 100).await.unwrap();
        }
        let mine: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM msg_pq_pending WHERE mine = 1").fetch_one(s.pool()).await.unwrap();
        assert_eq!(mine, MAX_MINE_ROWS);
        assert_eq!(count(&s, None).await.unwrap(), 1);
        assert!(waits(&s, &theirs.id).await.unwrap().is_some());
        assert!(waits(&s, &raw(1_000, 4).id).await.unwrap().is_none(), "the oldest of mine went");
    }

    /// `s` seconds past noon of the UTC day `d` (days since 1970-01-01, as
    /// `trim` counts them).
    fn day(d: i64, s: i64) -> i64 {
        d * 86_400 + 43_200 + s
    }

    /// The numbers `n` of the wraps `raw(n, _)` the table holds, of both
    /// classes.
    async fn kept(s: &Store) -> BTreeSet<u64> {
        let rows: Vec<String> = sqlx::query_scalar("SELECT event_id FROM msg_pq_pending").fetch_all(s.pool()).await.unwrap();
        rows.iter().map(|id| u64::from_str_radix(&id[48..], 16).unwrap()).collect()
    }

    fn set(n: impl IntoIterator<Item = u64>) -> BTreeSet<u64> {
        n.into_iter().collect()
    }

    #[tokio::test]
    async fn a_flood_of_one_day_pushes_out_its_own_oldest_not_the_days_before_it() {
        let s = Store::open_in_memory().await.unwrap();
        // Five days of 200 wraps each: what waits longest, and what the
        // relays may no longer have.
        let mut n = 0u64;
        for d in 0..5 {
            for _ in 0..200 {
                put(&s, &raw(n, 4), None, None, day(20_000 + d, n as i64)).await.unwrap();
                n += 1;
            }
        }
        let before = n;
        // Then, in one day, a flood 300 past the bound.
        let over = 300u64;
        let mut dropped = 0;
        for _ in 0..(MAX_ROWS as u64 - before + over) {
            dropped += put(&s, &raw(n, 4), None, None, day(20_010, 0)).await.unwrap().dropped;
            n += 1;
        }
        assert_eq!(count(&s, None).await.unwrap(), MAX_ROWS);
        assert_eq!(dropped, over);
        assert_eq!(kept(&s).await, set((0..before).chain(before + over..n)), "the days before keep everything, the flood loses its own oldest");
        // The flood goes on the next day: the fullest day is still the
        // flood's first, and it pays.
        for _ in 0..10 {
            assert_eq!(put(&s, &raw(n, 4), None, None, day(20_011, 0)).await.unwrap().dropped, 1);
            n += 1;
        }
        assert_eq!(kept(&s).await, set((0..before).chain(before + over + 10..n)));
    }

    #[tokio::test]
    async fn of_two_days_as_full_the_later_goes_first() {
        let s = Store::open_in_memory().await.unwrap();
        let half = MAX_ROWS as u64 / 2;
        for n in 0..MAX_ROWS as u64 {
            let d = if n < half { 20_000 } else { 20_001 };
            put(&s, &raw(n, 4), None, None, day(d, 0)).await.unwrap();
        }
        // Over by one, on a third day: the first two hold as many each.
        assert_eq!(put(&s, &raw(9_000, 4), None, None, day(20_002, 0)).await.unwrap().dropped, 1);
        assert_eq!(tried_of(&s, &raw(half, 4).id).await.unwrap(), None, "the later of the two, its oldest");
        assert_eq!(tried_of(&s, &raw(0, 4).id).await.unwrap(), Some(None), "the earlier day keeps all");
        // Now the earlier day is the fuller: it pays the next one.
        assert_eq!(put(&s, &raw(9_001, 4), None, None, day(20_002, 1)).await.unwrap().dropped, 1);
        assert_eq!(tried_of(&s, &raw(0, 4).id).await.unwrap(), None);
        assert_eq!(tried_of(&s, &raw(half + 1, 4).id).await.unwrap(), Some(None));
        assert_eq!(count(&s, None).await.unwrap(), MAX_ROWS);
    }

    /// A table over its count by more than one (as a later build with
    /// lower bounds would find it) loses what one row at a time would lose.
    #[tokio::test]
    async fn a_surplus_taken_at_once_goes_as_one_row_at_a_time_would() {
        async fn fill(s: &Store, days: &[(i64, u64)]) {
            let mut tx = s.pool().begin().await.unwrap();
            let mut n = 0u64;
            for &(d, rows) in days {
                for _ in 0..rows {
                    sqlx::query(
                        "INSERT INTO msg_pq_pending (event_id, created_at, received_at, bytes, source_json, raw_json) VALUES (?, 1, ?, 4, 'null', '{}')",
                    )
                    .bind(format!("{n:064x}"))
                    .bind(day(d, 0))
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                    n += 1;
                }
            }
            tx.commit().await.unwrap();
        }
        async fn per_day(s: &Store) -> Vec<(i64, i64)> {
            sqlx::query_as("SELECT received_at / 86400, COUNT(*) FROM msg_pq_pending GROUP BY 1 ORDER BY 1").fetch_all(s.pool()).await.unwrap()
        }
        // Two days as full, 101 over with the one put: they take turns,
        // the later first.
        let s = Store::open_in_memory().await.unwrap();
        fill(&s, &[(20_000, 2_550), (20_001, 2_550)]).await;
        assert_eq!(put(&s, &raw(9_000, 4), None, None, day(20_002, 0)).await.unwrap().dropped, 101);
        assert_eq!(per_day(&s).await, vec![(20_000, 2_500), (20_001, 2_499), (20_002, 1)]);
        assert_eq!(kept(&s).await.first(), Some(&50), "the earlier day lost its 50 oldest");
        // One day fuller by 100: it pays down to the other, then the later
        // of the two pays the last.
        let s = Store::open_in_memory().await.unwrap();
        fill(&s, &[(20_000, 2_600), (20_001, 2_500)]).await;
        assert_eq!(put(&s, &raw(9_000, 4), None, None, day(20_002, 0)).await.unwrap().dropped, 101);
        assert_eq!(per_day(&s).await, vec![(20_000, 2_500), (20_001, 2_499), (20_002, 1)]);
        assert!(!kept(&s).await.contains(&2_600), "the oldest of the later day");
    }

    #[tokio::test]
    async fn what_went_through_every_key_goes_before_the_fullest_day() {
        let s = Store::open_in_memory().await.unwrap();
        let tag = "2:bb+1:aa";
        // An early day: one never tried, one tried with a key of before,
        // one with the keys of now. A later day fills the rest.
        put(&s, &raw(0, 4), None, None, day(20_000, 0)).await.unwrap();
        put(&s, &raw(1, 4), None, Some("1:aa"), day(20_000, 1)).await.unwrap();
        put(&s, &raw(2, 4), None, Some(tag), day(20_000, 2)).await.unwrap();
        for n in 3..MAX_ROWS as u64 {
            put(&s, &raw(n, 4), None, None, day(20_005, 0)).await.unwrap();
        }
        // Over, by one these keys do not open: the one tried with them
        // goes, though its day is not the fullest.
        assert_eq!(put(&s, &raw(9_000, 4), None, Some(tag), day(20_005, 1)).await.unwrap().dropped, 1);
        assert_eq!(tried_of(&s, &raw(2, 4).id).await.unwrap(), None);
        assert_eq!(tried_of(&s, &raw(3, 4).id).await.unwrap(), Some(None), "the fullest day waits its turn");
        // Again: the one just put stays, the other tried with them goes.
        put(&s, &raw(9_001, 4), None, Some(tag), day(20_005, 2)).await.unwrap();
        assert_eq!(tried_of(&s, &raw(9_000, 4).id).await.unwrap(), None);
        assert_eq!(tried_of(&s, &raw(9_001, 4).id).await.unwrap(), Some(Some(tag.into())));
        // Nothing tried with the keys of now: the fullest day, its oldest.
        put(&s, &raw(9_002, 4), None, None, day(20_005, 3)).await.unwrap();
        assert_eq!(tried_of(&s, &raw(3, 4).id).await.unwrap(), None);
        assert_eq!(tried_of(&s, &raw(0, 4).id).await.unwrap(), Some(None), "the early day keeps the rest");
        assert_eq!(tried_of(&s, &raw(1, 4).id).await.unwrap(), Some(Some("1:aa".into())));
        assert_eq!(count(&s, None).await.unwrap(), MAX_ROWS);
    }

    #[tokio::test]
    async fn the_wraps_of_this_device_go_by_the_fullest_day_within_their_own_bounds() {
        let s = Store::open_in_memory().await.unwrap();
        let theirs = raw(1, 4);
        put(&s, &theirs, None, None, day(20_000, 0)).await.unwrap();
        // Mine of an early day, then a day of many more, past their bound.
        let early = 500u64;
        for n in 0..early {
            put_mine(&s, &raw(1_000 + n, 4).id, 1, None, day(20_000, n as i64)).await.unwrap();
        }
        let over = 50u64;
        let last = 1_000 + MAX_MINE_ROWS as u64 + over;
        for n in 1_000 + early..last {
            put_mine(&s, &raw(n, 4).id, 1, None, day(20_003, 0)).await.unwrap();
        }
        let mine: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM msg_pq_pending WHERE mine = 1").fetch_one(s.pool()).await.unwrap();
        assert_eq!(mine, MAX_MINE_ROWS);
        let want = set([1].into_iter().chain(1_000..1_000 + early).chain(1_000 + early + over..last));
        assert_eq!(kept(&s).await, want, "the early day of mine and the wrap of others stay");
        assert_eq!(count(&s, None).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn the_row_just_put_never_goes_even_when_it_is_the_oldest_of_the_fullest_day() {
        let s = Store::open_in_memory().await.unwrap();
        let mib = 1024 * 1024;
        // Mine: one of an early day, three of a later one; the relay brings
        // back the early one and two of the later.
        put_mine(&s, &raw(10, 0).id, 1, None, day(20_000, 0)).await.unwrap();
        for n in 11..14 {
            put_mine(&s, &raw(n, 0).id, 1, None, day(20_003, n as i64)).await.unwrap();
        }
        put(&s, &raw(10, mib), None, None, day(20_004, 0)).await.unwrap();
        put(&s, &raw(12, 2 * mib), None, None, day(20_004, 0)).await.unwrap();
        put(&s, &raw(13, 2 * mib), None, None, day(20_004, 0)).await.unwrap();
        // The first of the later day comes last and puts the class over its
        // bytes: its day is the fullest and it is that day's oldest row.
        let p = put(&s, &raw(11, 7 * mib / 2), None, None, day(20_004, 0)).await.unwrap();
        assert_eq!(p, Put { new: true, dropped: 1 });
        assert_eq!(kept(&s).await, set([10, 11, 13]), "the next of the fullest day went, the early day stayed");
        // Alone in the fullest day, the row just put stays and the others
        // go, one day after another, until it is all there is.
        for n in 0..3 {
            put(&s, &raw(n, mib), None, None, day(20_000 + n as i64, 0)).await.unwrap();
        }
        let huge = raw(99, MAX_BYTES as usize + 1);
        assert_eq!(put(&s, &huge, None, None, day(20_010, 0)).await.unwrap(), Put { new: true, dropped: 3 });
        assert_eq!(count(&s, None).await.unwrap(), 1);
        assert!(waits(&s, &huge.id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn large_wraps_of_one_day_over_the_bytes_push_out_that_day() {
        let s = Store::open_in_memory().await.unwrap();
        let mib = 1024 * 1024;
        // Four days of five wraps of 1 MiB: 20 MiB that wait.
        for n in 0..20u64 {
            put(&s, &raw(n, mib), None, None, day(20_000 + (n / 5) as i64, n as i64)).await.unwrap();
        }
        // Then a day of 4 MiB wraps: three of them pass the bound. That
        // day holds fewer rows than any before it, but the most bytes.
        let mut dropped = 0;
        for n in 100..104u64 {
            dropped += put(&s, &raw(n, 4 * mib), None, None, day(20_010, n as i64)).await.unwrap().dropped;
        }
        assert_eq!(dropped, 2);
        assert_eq!(kept(&s).await, set((0..20).chain([102, 103])), "the days before keep all, that day loses its oldest");
        let bytes: i64 = sqlx::query_scalar("SELECT SUM(bytes) FROM msg_pq_pending").fetch_one(s.pool()).await.unwrap();
        assert!(bytes <= MAX_BYTES, "{bytes}");
    }

    /// Migration 053 on a database that holds what the version before it
    /// wrote: the table comes, nothing else moves, and running it again
    /// changes nothing.
    #[tokio::test]
    async fn migration_053_applies_on_an_existing_database() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = messenger_core::MessengerConfig::new(dir.path().join("msg"));
        tokio::fs::create_dir_all(cfg.data_dir()).await.unwrap();
        let url = format!("sqlite://{}?mode=rwc", cfg.db_path().to_string_lossy());
        let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
        let mut before = sqlx::migrate!("./migrations");
        before.migrations = std::borrow::Cow::Owned(before.migrations.iter().filter(|m| m.version < 53).cloned().collect());
        before.run(&pool).await.unwrap();
        sqlx::query("INSERT INTO msg_settings (key, value) VALUES ('dm.relays_published', 'x')").execute(&pool).await.unwrap();
        let tables: Vec<String> =
            sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'msg_pq_pending'").fetch_all(&pool).await.unwrap();
        assert!(tables.is_empty(), "{tables:?}");
        pool.close().await;

        let s = Store::open(&cfg).await.unwrap();
        assert!(s.schema_version().await.unwrap() >= 53);
        assert_eq!(crate::settings::get(&s, "dm.relays_published").await.unwrap().as_deref(), Some("x"));
        let w = raw(1, 10);
        assert!(put(&s, &w, None, None, 100).await.unwrap().new);
        sqlx::raw_sql(include_str!("../migrations/053_pq_pending.sql")).execute(s.pool()).await.unwrap();
        assert_eq!(count(&s, None).await.unwrap(), 1);
        // The table of an account: gone with it.
        assert!(crate::account::ACCOUNT_TABLES.contains(&"msg_pq_pending"));
    }
}
