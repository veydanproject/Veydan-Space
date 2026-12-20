// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! `msg_events_raw`: every wire event seen once. Primary dedup for the
//! ingress loop and the local id set for reconciliation.

use crate::{storage, Store};
use messenger_core::{EventId, EventSource, PubKey, RawEvent, Result, Timestamp};

/// Insert the event; returns `false` when it was already known.
pub async fn insert_if_new(store: &Store, raw: &RawEvent) -> Result<bool> {
    let res = sqlx::query(
        "INSERT OR IGNORE INTO msg_events_raw (event_id, kind, pubkey, created_at, received_at, source_json, raw_json)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(raw.id.as_hex())
    .bind(raw.kind as i64)
    .bind(raw.pubkey.as_hex())
    .bind(raw.created_at.secs())
    .bind(crate::now())
    .bind(serde_json::to_string(&raw.source).unwrap_or_else(|_| "{}".into()))
    .bind(raw.json.to_string())
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(res.rows_affected() == 1)
}

/// How many ids [`held_of`] names in one statement.
pub const HELD_CHUNK: usize = 500;

/// Which of `ids` (hex) are kept: one statement per [`HELD_CHUNK`] of
/// them, not one per id (the wait of «load earlier» for the ingress to
/// keep a page, `messenger_runtime` `dm_history::settle`).
pub async fn held_of(store: &Store, ids: &[&str]) -> Result<Vec<String>> {
    let mut held = Vec::new();
    for chunk in ids.chunks(HELD_CHUNK) {
        let marks = vec!["?"; chunk.len()].join(", ");
        let sql = format!("SELECT event_id FROM msg_events_raw WHERE event_id IN ({marks})");
        let mut q = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql));
        for id in chunk {
            q = q.bind(*id);
        }
        held.extend(q.fetch_all(store.pool()).await.map_err(storage)?);
    }
    Ok(held)
}

pub async fn contains(store: &Store, id: &EventId) -> Result<bool> {
    let n = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM msg_events_raw WHERE event_id = ?")
        .bind(id.as_hex())
        .fetch_one(store.pool())
        .await
        .map_err(storage)?;
    Ok(n > 0)
}

/// Ids of events of `kind` with `created_at` in `[since, until]`, for
/// reconciliation (Negentropy) or gap detection.
pub async fn ids_in_window(store: &Store, kind: u16, since: i64, until: i64, limit: i64) -> Result<Vec<EventId>> {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT event_id FROM msg_events_raw WHERE kind = ? AND created_at BETWEEN ? AND ?
         ORDER BY created_at DESC LIMIT ?",
    )
    .bind(kind as i64)
    .bind(since)
    .bind(until)
    .bind(limit)
    .fetch_all(store.pool())
    .await
    .map_err(storage)?;
    Ok(rows.iter().filter_map(|s| EventId::parse(s)).collect())
}


/// `(id, created_at)` of every known event of `kind` with `created_at` in
/// `[since, until]`: the local set of a reconciliation. Nothing is left
/// out on purpose: Negentropy compares the two sets within the filter, so
/// an id missing here is an event the relay sends again, and a cap would
/// make a device with a long history fetch its oldest events every time.
pub async fn items_in_window(store: &Store, kind: u16, since: i64, until: i64) -> Result<Vec<(EventId, i64)>> {
    let rows = sqlx::query_as::<_, (String, i64)>(
        "SELECT event_id, created_at FROM msg_events_raw WHERE kind = ? AND created_at BETWEEN ? AND ?
         ORDER BY created_at DESC",
    )
    .bind(kind as i64)
    .bind(since)
    .bind(until)
    .fetch_all(store.pool())
    .await
    .map_err(storage)?;
    Ok(rows.into_iter().filter_map(|(id, at)| Some((EventId::parse(&id)?, at))).collect())
}

/// `(id, created_at)` of every known event of `kind` since `since`: the
/// local set of a reconciliation by cursor.
pub async fn items_since(store: &Store, kind: u16, since: i64) -> Result<Vec<(EventId, i64)>> {
    items_in_window(store, kind, since, i64::MAX).await
}

/// `(id, created_at, source)` of every known event of `kind` since
/// `since`, with where it came from (a relay, live or as history; the
/// server of a wrap the archive replayed; `None` when the source cannot be
/// read): the local set of a reconciliation by cursor, which the caller
/// keeps to the events of one server.
pub async fn items_since_with_source(store: &Store, kind: u16, since: i64) -> Result<Vec<(EventId, i64, Option<EventSource>)>> {
    let rows = sqlx::query_as::<_, (String, i64, String)>(
        "SELECT event_id, created_at, source_json FROM msg_events_raw WHERE kind = ? AND created_at >= ?
         ORDER BY created_at DESC",
    )
    .bind(kind as i64)
    .bind(since)
    .fetch_all(store.pool())
    .await
    .map_err(storage)?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, at, source)| Some((EventId::parse(&id)?, at, serde_json::from_str::<EventSource>(&source).ok())))
        .collect())
}

/// One page of the kept events of `kinds` after the row `after` (the
/// rowid of the table; 0 for the start), the oldest rows first:
/// `(rowid, event, received_at)`. How the archive of the conversation
/// walks what this device kept before the archive existed (backfill),
/// a page at a time. A row whose JSON or source cannot be read is left
/// out.
pub async fn page_after(store: &Store, kinds: &[u16], after: i64, limit: i64) -> Result<Vec<(i64, RawEvent, i64)>> {
    if kinds.is_empty() {
        return Ok(Vec::new());
    }
    let marks = kinds.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    let mut q = sqlx::query_as::<_, (i64, String, i64, String, i64, i64, String, String)>(sqlx::AssertSqlSafe(format!(
        "SELECT rowid, event_id, kind, pubkey, created_at, received_at, source_json, raw_json FROM msg_events_raw
         WHERE rowid > ? AND kind IN ({marks}) ORDER BY rowid LIMIT ?"
    )))
    .bind(after);
    for kind in kinds {
        q = q.bind(*kind as i64);
    }
    let rows = q.bind(limit).fetch_all(store.pool()).await.map_err(storage)?;
    Ok(rows
        .into_iter()
        .filter_map(|(rowid, id, kind, pubkey, created_at, received_at, source, json)| {
            let raw = RawEvent {
                id: EventId::parse(&id)?,
                kind: u16::try_from(kind).ok()?,
                pubkey: PubKey::parse(&pubkey)?,
                created_at: Timestamp(created_at),
                json: serde_json::from_str(&json).ok()?,
                source: serde_json::from_str(&source).ok()?,
            };
            Some((rowid, raw, received_at))
        })
        .collect())
}

/// `(id, created_at)` of the known events of `kind` up to `until` that
/// carry this tag value (a group id in its `h` tag): the local set of one
/// window of a group's history. The value is looked for in the stored
/// JSON, as `forget_tagged` does, so it has to be a long plain id.
pub async fn items_tagged_until(store: &Store, kind: u16, value: &str, until: i64) -> Result<Vec<(EventId, i64)>> {
    if value.len() < 32 || !value.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as::<_, (String, i64)>(
        "SELECT event_id, created_at FROM msg_events_raw WHERE kind = ? AND created_at <= ? AND raw_json LIKE ?
         ORDER BY created_at DESC",
    )
    .bind(kind as i64)
    .bind(until)
    .bind(format!("%\"{value}\"%"))
    .fetch_all(store.pool())
    .await
    .map_err(storage)?;
    Ok(rows.into_iter().filter_map(|(id, at)| Some((EventId::parse(&id)?, at))).collect())
}

/// `(id, created_at)` of the known events of `kind` since `since` that
/// carry this tag value, as `items_tagged_until`: the local set of a
/// reconciliation by cursor with one server, which hears of the ids of its
/// own groups and of no others.
pub async fn items_tagged_since(store: &Store, kind: u16, value: &str, since: i64) -> Result<Vec<(EventId, i64)>> {
    if value.len() < 32 || !value.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as::<_, (String, i64)>(
        "SELECT event_id, created_at FROM msg_events_raw WHERE kind = ? AND created_at >= ? AND raw_json LIKE ?
         ORDER BY created_at DESC",
    )
    .bind(kind as i64)
    .bind(since)
    .bind(format!("%\"{value}\"%"))
    .fetch_all(store.pool())
    .await
    .map_err(storage)?;
    Ok(rows.into_iter().filter_map(|(id, at)| Some((EventId::parse(&id)?, at))).collect())
}

/// The event as it came, JSON: what a report proves a message with
/// (messenger-evidence). `None` when it is not kept here.
pub async fn raw_json(store: &Store, id: &str) -> Result<Option<String>> {
    sqlx::query_scalar::<_, String>("SELECT raw_json FROM msg_events_raw WHERE event_id = ?")
        .bind(id)
        .fetch_optional(store.pool())
        .await
        .map_err(storage)
}

/// `(id, raw_json)` of at most `limit` events of `kind` with `created_at`
/// in `[since, until]`, the newest first: where a copy of mine is looked
/// for when no message row names it (a report's own messages, whose row
/// keeps the id of the peer's copy).
pub async fn raw_in_window(store: &Store, kind: u16, since: i64, until: i64, limit: i64) -> Result<Vec<(String, String)>> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT event_id, raw_json FROM msg_events_raw WHERE kind = ? AND created_at BETWEEN ? AND ?
         ORDER BY created_at DESC LIMIT ?",
    )
    .bind(kind as i64)
    .bind(since)
    .bind(until)
    .bind(limit)
    .fetch_all(store.pool())
    .await
    .map_err(storage)
}

pub async fn count(store: &Store) -> Result<i64> {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM msg_events_raw")
        .fetch_one(store.pool())
        .await
        .map_err(storage)
}

/// Forget the wire events that carry this tag value, so that they are
/// taken again when they arrive (a group that was removed and re-joined).
pub async fn forget_tagged(store: &Store, kind: u16, value: &str) -> Result<u64> {
    if value.len() < 32 || !value.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(0);
    }
    let res = sqlx::query("DELETE FROM msg_events_raw WHERE kind = ? AND raw_json LIKE ?")
        .bind(kind as i64)
        .bind(format!("%\"{value}\"%"))
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(res.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_core::RelayUrl;

    fn raw(id: &str, kind: u16, ts: i64) -> RawEvent {
        RawEvent {
            id: EventId::parse(&id.repeat(64)).unwrap(),
            kind,
            pubkey: PubKey::parse(&"ab".repeat(32)).unwrap(),
            created_at: Timestamp(ts),
            json: serde_json::json!({"id": id}),
            source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
        }
    }

    #[tokio::test]
    async fn dedup_and_window() {
        let s = Store::open_in_memory().await.unwrap();
        assert!(insert_if_new(&s, &raw("1", 1059, 100)).await.unwrap());
        assert!(!insert_if_new(&s, &raw("1", 1059, 100)).await.unwrap(), "second insert is a no-op");
        assert!(insert_if_new(&s, &raw("2", 1059, 200)).await.unwrap());
        assert!(insert_if_new(&s, &raw("3", 9, 150)).await.unwrap());
        assert!(contains(&s, &EventId::parse(&"1".repeat(64)).unwrap()).await.unwrap());
        assert_eq!(count(&s).await.unwrap(), 3);
        assert_eq!(items_since(&s, 1059, 150).await.unwrap().len(), 1);
        let ids = ids_in_window(&s, 1059, 0, 150, 10).await.unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].as_hex(), "1".repeat(64));
        assert_eq!(raw_json(&s, &"2".repeat(64)).await.unwrap().as_deref(), Some("{\"id\":\"2\"}"));
        assert_eq!(raw_json(&s, &"4".repeat(64)).await.unwrap(), None);
        let found = raw_in_window(&s, 1059, 100, 200, 10).await.unwrap();
        assert_eq!(found.iter().map(|(id, _)| &id[..1]).collect::<Vec<_>>(), vec!["2", "1"], "newest first, both bounds in");
        assert_eq!(raw_in_window(&s, 1059, 0, 1_000, 1).await.unwrap().len(), 1, "the limit holds");
    }

    /// Which of many ids are kept, across chunks; one unknown is not named.
    #[tokio::test]
    async fn held_of_names_the_kept_across_chunks() {
        let s = Store::open_in_memory().await.unwrap();
        let ids: Vec<String> = (0..HELD_CHUNK * 2 + 7).map(|n| format!("{n:064x}")).collect();
        for (n, id) in ids.iter().enumerate().filter(|(n, _)| n % 3 == 0) {
            let mut r = raw("1", 1059, n as i64);
            r.id = EventId::parse(id).unwrap();
            insert_if_new(&s, &r).await.unwrap();
        }
        let asked: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut held = held_of(&s, &asked).await.unwrap();
        held.sort();
        let want: Vec<String> = ids.iter().enumerate().filter(|(n, _)| n % 3 == 0).map(|(_, id)| id.clone()).collect();
        assert_eq!(held, want);
        assert!(held_of(&s, &[]).await.unwrap().is_empty());
    }

    /// The walk of the archive's backfill: pages by rowid, the oldest
    /// rows first, of the kinds asked, each read back whole; a row of
    /// another kind is left out; the source comes back as it was written.
    #[tokio::test]
    async fn pages_walk_the_kept_events_in_order() {
        let s = Store::open_in_memory().await.unwrap();
        for (id, kind, at) in [("1", 1059, 100), ("2", 9, 200), ("3", 0, 300), ("4", 30078, 400), ("5", 1059, 500)] {
            assert!(insert_if_new(&s, &raw(id, kind, at)).await.unwrap());
        }
        let kinds = [1059, 9, 30078];
        let first = page_after(&s, &kinds, 0, 2).await.unwrap();
        assert_eq!(first.iter().map(|(_, r, _)| r.created_at.secs()).collect::<Vec<_>>(), vec![100, 200]);
        assert_eq!(first[0].1.kind, 1059);
        assert_eq!(first[0].1.json, serde_json::json!({ "id": "1" }));
        assert!(matches!(first[0].1.source, EventSource::Relay { .. }));
        let rest = page_after(&s, &kinds, first[1].0, 10).await.unwrap();
        assert_eq!(rest.iter().map(|(_, r, _)| r.created_at.secs()).collect::<Vec<_>>(), vec![400, 500], "kind 0 is not walked");
        assert!(page_after(&s, &kinds, rest[1].0, 10).await.unwrap().is_empty(), "the end");
        assert!(page_after(&s, &[], 0, 10).await.unwrap().is_empty());
        let with_source = items_since_with_source(&s, 1059, 0).await.unwrap();
        assert_eq!(with_source.len(), 2);
        assert!(with_source.iter().all(|(_, _, src)| matches!(src, Some(EventSource::Relay { .. }))));
    }

    /// `n` events of `kind`, one per second from `from`, with the given
    /// tags, written in batches: the row-by-row insert is too slow for
    /// tens of thousands.
    async fn fill(s: &Store, kind: u16, from: i64, n: i64, tags: &str) {
        for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
            let values = chunk.iter().map(|_| "(?, ?, ?, ?, 0, '{}', ?)").collect::<Vec<_>>().join(", ");
            let mut q = sqlx::query(sqlx::AssertSqlSafe(format!(
                "INSERT INTO msg_events_raw (event_id, kind, pubkey, created_at, received_at, source_json, raw_json) VALUES {values}"
            )));
            for i in chunk {
                let id = format!("{:016x}{:016x}{:016x}{:016x}", kind, from, *i, 0);
                q = q.bind(id).bind(kind as i64).bind("ab".repeat(32)).bind(from + i).bind(format!("{{\"tags\":[{tags}]}}"));
            }
            q.execute(s.pool()).await.unwrap();
        }
    }

    /// The local set of a reconciliation is the whole window: thirty
    /// thousand rows come back, none left out, in one call.
    #[tokio::test]
    async fn the_window_holds_every_row() {
        let s = Store::open_in_memory().await.unwrap();
        fill(&s, 9, 1_000, 30_000, "").await;
        fill(&s, 1059, 1_000, 10, "").await;
        let all = items_in_window(&s, 9, 0, i64::MAX).await.unwrap();
        assert_eq!(all.len(), 30_000);
        assert_eq!(all[0].1, 30_999, "the newest first");
        assert_eq!(all[29_999].1, 1_000);
        assert_eq!(items_since(&s, 9, 20_000).await.unwrap().len(), 11_000);
        let part = items_in_window(&s, 9, 2_000, 2_999).await.unwrap();
        assert_eq!(part.len(), 1_000, "both bounds included");
        assert_eq!(items_in_window(&s, 1059, 0, i64::MAX).await.unwrap().len(), 10, "another kind is another set");
    }

    /// One window of a group: the events that carry its id in a tag, up to
    /// the bound, and nothing of the other groups.
    #[tokio::test]
    async fn the_tagged_window_is_one_group_up_to_the_bound() {
        let s = Store::open_in_memory().await.unwrap();
        let mine = "a".repeat(64);
        let other = "b".repeat(64);
        fill(&s, 9, 1_000, 50, &format!("[\"h\",\"{mine}\"]")).await;
        fill(&s, 9, 2_000, 50, &format!("[\"h\",\"{other}\"]")).await;
        let all = items_tagged_until(&s, 9, &mine, i64::MAX).await.unwrap();
        assert_eq!(all.len(), 50);
        let part = items_tagged_until(&s, 9, &mine, 1_009).await.unwrap();
        assert_eq!(part.len(), 10);
        assert!(part.iter().all(|(_, at)| *at <= 1_009));
        assert_eq!(items_tagged_until(&s, 9, &other, 2_004).await.unwrap().len(), 5);
        assert!(items_tagged_until(&s, 9, "h", i64::MAX).await.unwrap().is_empty(), "a short value matches nothing");
        assert!(items_tagged_until(&s, 1059, &mine, i64::MAX).await.unwrap().is_empty());
    }
}

