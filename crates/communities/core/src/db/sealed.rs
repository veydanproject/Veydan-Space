// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The notes of the channels that wait for the post-quantum secret of the
//! account (`cm_sealed_wraps`, migration 041; internal/pq-plan.md, task 6;
//! internal/communities-wire.md §7 «Две формы обёртки»).
//!
//! A hybrid wrap to my account that this device cannot open — it holds no
//! secret, or not the one the wrap was sealed to — is no foreign wrap: it
//! is kept as it came and handed to the loop again once the keys of the
//! device change. Only what carries the mark of the channels outside
//! (`notes::PUSH_MARK`) is kept: the messenger keeps its own wraps
//! (`msg_pq_pending`).
//!
//! Bounded, since anybody may address a marked wrap to anybody and no key
//! tells a real one from rubbish: [`MAX_ROWS`] wraps and [`MAX_BYTES`] of
//! events, the oldest leaving first, and no longer than [`KEEP_SECS`]
//! after they came — a note is taken within a week of its date
//! (`wire::NOTE_MAX_AGE_SECS`) and its wrap is dated up to two days back.

use super::{storage, Db};
use messenger_core::Result;

/// The most wraps kept.
pub const MAX_ROWS: i64 = 1000;
/// The most bytes of their events kept: a note of the largest page of
/// missed keys is ~110 KB, a join ~3 KB.
pub const MAX_BYTES: i64 = 16 * 1024 * 1024;
/// How long a wrap is kept after it came.
pub const KEEP_SECS: i64 = crate::wire::NOTE_MAX_AGE_SECS + crate::transport::WRAP_MARGIN_SECS;

/// Keeps `json` (a wrap, its id `wrap_id`) as tried with the keys named
/// `tried` (`""`: none), heard at `now`; a wrap kept already only takes
/// the new mark. Then the bounds.
pub async fn keep(db: &Db, wrap_id: &str, json: &str, tried: &str, now: i64) -> Result<()> {
    sqlx::query("INSERT INTO cm_sealed_wraps (wrap_id, json, heard_at, tried) VALUES (?, ?, ?, ?) ON CONFLICT (wrap_id) DO UPDATE SET tried = excluded.tried")
        .bind(wrap_id)
        .bind(json)
        .bind(now)
        .bind(tried)
        .execute(db.pool())
        .await
        .map_err(storage)?;
    trim(db, now).await
}

/// The bounds: what is older than [`KEEP_SECS`], then the oldest past
/// [`MAX_ROWS`] or [`MAX_BYTES`].
pub async fn trim(db: &Db, now: i64) -> Result<()> {
    sqlx::query("DELETE FROM cm_sealed_wraps WHERE heard_at < ?").bind(now - KEEP_SECS).execute(db.pool()).await.map_err(storage)?;
    sqlx::query(
        "DELETE FROM cm_sealed_wraps WHERE wrap_id IN (
            SELECT wrap_id FROM (
                SELECT wrap_id,
                       ROW_NUMBER() OVER (ORDER BY heard_at DESC, wrap_id DESC) AS n,
                       SUM(length(json)) OVER (ORDER BY heard_at DESC, wrap_id DESC) AS bytes
                FROM cm_sealed_wraps)
            WHERE n > ? OR bytes > ?)",
    )
    .bind(MAX_ROWS)
    .bind(MAX_BYTES)
    .execute(db.pool())
    .await
    .map_err(storage)?;
    Ok(())
}

/// The wraps not tried with the keys named `tag` yet, oldest first.
pub async fn due(db: &Db, tag: &str) -> Result<Vec<serde_json::Value>> {
    let rows: Vec<String> = sqlx::query_scalar("SELECT json FROM cm_sealed_wraps WHERE tried != ? ORDER BY heard_at, wrap_id").bind(tag).fetch_all(db.pool()).await.map_err(storage)?;
    Ok(rows.iter().filter_map(|j| serde_json::from_str(j).ok()).collect())
}

/// The wrap no longer waits: it opened, or will never.
pub async fn forget(db: &Db, wrap_id: &str) -> Result<()> {
    sqlx::query("DELETE FROM cm_sealed_wraps WHERE wrap_id = ?").bind(wrap_id).execute(db.pool()).await.map_err(storage)?;
    Ok(())
}

/// How many wraps wait.
pub async fn count(db: &Db) -> Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM cm_sealed_wraps").fetch_one(db.pool()).await.map_err(storage)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wrap is kept once, takes the mark of the keys it was tried with,
    /// is due for any other, and the bounds take the oldest first.
    #[tokio::test]
    async fn the_waiting_wraps_are_kept_once_and_bounded() {
        let db = Db::open_in_memory().await.unwrap();
        keep(&db, "a", "{\"id\":\"a\"}", "", 100).await.unwrap();
        keep(&db, "a", "{\"id\":\"a\"}", "1:ab", 200).await.unwrap();
        assert_eq!(count(&db).await.unwrap(), 1);
        assert!(due(&db, "1:ab").await.unwrap().is_empty(), "tried with these keys");
        assert_eq!(due(&db, "2:cd").await.unwrap().len(), 1);
        // Too old: gone at the next keep.
        keep(&db, "b", "{\"id\":\"b\"}", "", 100 + KEEP_SECS + 1).await.unwrap();
        assert_eq!(due(&db, "x").await.unwrap(), vec![serde_json::json!({"id": "b"})]);
        // Past the count, the oldest leave.
        for i in 0..MAX_ROWS + 5 {
            keep(&db, &format!("n{i:05}"), "{}", "", 200 + KEEP_SECS + i).await.unwrap();
        }
        assert_eq!(count(&db).await.unwrap(), MAX_ROWS);
        let first: String = sqlx::query_scalar("SELECT wrap_id FROM cm_sealed_wraps ORDER BY heard_at LIMIT 1").fetch_one(db.pool()).await.unwrap();
        assert_eq!(first, "n00005");
        // Past the bytes, too.
        let big = format!("{{\"pad\":\"{}\"}}", "x".repeat(4 * 1024 * 1024));
        for i in 0..5 {
            keep(&db, &format!("z{i}"), &big, "", 10_000 + KEEP_SECS + i).await.unwrap();
        }
        let ids: Vec<String> = sqlx::query_scalar("SELECT wrap_id FROM cm_sealed_wraps WHERE wrap_id LIKE 'z%' ORDER BY wrap_id").fetch_all(db.pool()).await.unwrap();
        assert_eq!(ids, vec!["z2", "z3", "z4"], "three wraps of 4 MiB fit in 16, the fourth does not");
        assert_eq!(count(&db).await.unwrap(), 3, "and everything older than the one that did not fit left with it");
        forget(&db, "z4").await.unwrap();
        assert_eq!(count(&db).await.unwrap(), 2);
    }
}
