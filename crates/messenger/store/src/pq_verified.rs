// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! `msg_pq_verified`: my checks of the safety code of a pair
//! (internal/messenger-wire.md §3, «Код безопасности»; migration 055).
//!
//! One row per person: the mark of the code I checked with them (hex
//! SHA-256 of its `d`, `veydan_pq::SafetyCode::mark`), or an empty mark
//! for a check taken back, and when. The row says nothing of whether the
//! check still stands: that is the mark against the code of now, which the
//! runtime reads from the keys kept (`msg_pq_keys`).
//!
//! Two writers: this device ([`put`], dated after whatever the row held,
//! so it wins on my other devices) and the snapshot of my relations
//! ([`merge`]: the greater `at` stands, of one `at` the greater mark).

use crate::{storage, Store};
use messenger_core::Result;

/// A check as kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PqVerifiedRow {
    /// Hex of the person.
    pub peer: String,
    /// The mark of the code checked; empty: the check was taken back.
    pub mark: String,
    /// When (my clock, or the clock of the device that made it).
    pub at: i64,
}

/// The check of `peer`, as kept (an empty mark among them).
pub async fn get(store: &Store, peer: &str) -> Result<Option<PqVerifiedRow>> {
    let row: Option<(String, String, i64)> = sqlx::query_as("SELECT peer, mark, at FROM msg_pq_verified WHERE peer = ?")
        .bind(peer)
        .fetch_optional(store.pool())
        .await
        .map_err(storage)?;
    Ok(row.map(|(peer, mark, at)| PqVerifiedRow { peer, mark, at }))
}

/// My word on this device: `mark` for `peer` (empty: taken back), dated
/// `now`, or one second after the row kept when that is not before it —
/// a clock set back still makes a word that stands over the one before,
/// here and on my other devices. Returns the `at` written.
pub async fn put(store: &Store, peer: &str, mark: &str, now: i64) -> Result<i64> {
    let mut tx = store.pool().begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    let kept: Option<i64> = sqlx::query_scalar("SELECT at FROM msg_pq_verified WHERE peer = ?")
        .bind(peer)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
    let at = kept.map_or(now, |kept| now.max(kept.saturating_add(1)));
    sqlx::query(
        "INSERT INTO msg_pq_verified (peer, mark, at) VALUES (?, ?, ?)
         ON CONFLICT(peer) DO UPDATE SET mark = excluded.mark, at = excluded.at",
    )
    .bind(peer)
    .bind(mark)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(storage)?;
    tx.commit().await.map_err(storage)?;
    Ok(at)
}

/// A check another device of mine made (the snapshot of my relations):
/// taken when nothing is kept for `peer`, when its `at` is greater than
/// the one kept, or when it is as great and its mark the greater string —
/// so two devices that took both end on the same row, in whatever order.
/// Whether the row changed.
pub async fn merge(store: &Store, peer: &str, mark: &str, at: i64) -> Result<bool> {
    let done = sqlx::query(
        "INSERT INTO msg_pq_verified (peer, mark, at) VALUES (?, ?, ?)
         ON CONFLICT(peer) DO UPDATE SET mark = excluded.mark, at = excluded.at
         WHERE excluded.at > msg_pq_verified.at
            OR (excluded.at = msg_pq_verified.at AND excluded.mark > msg_pq_verified.mark)",
    )
    .bind(peer)
    .bind(mark)
    .bind(at)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(done.rows_affected() > 0)
}

/// The newest `limit` rows, the newest first (of one `at`, by the person):
/// what the header of the snapshot carries.
pub async fn newest(store: &Store, limit: usize) -> Result<Vec<PqVerifiedRow>> {
    let rows: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT peer, mark, at FROM msg_pq_verified ORDER BY at DESC, peer LIMIT ?")
            .bind(i64::try_from(limit).unwrap_or(i64::MAX))
            .fetch_all(store.pool())
            .await
            .map_err(storage)?;
    Ok(rows.into_iter().map(|(peer, mark, at)| PqVerifiedRow { peer, mark, at }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "p";

    async fn kept(s: &Store) -> (String, i64) {
        let r = get(s, P).await.unwrap().unwrap();
        (r.mark, r.at)
    }

    #[tokio::test]
    async fn my_word_is_dated_after_the_one_kept() {
        let s = Store::open_in_memory().await.unwrap();
        assert_eq!(get(&s, P).await.unwrap(), None);
        assert_eq!(put(&s, P, "m1", 100).await.unwrap(), 100);
        assert_eq!(kept(&s).await, ("m1".into(), 100));
        assert_eq!(put(&s, P, "", 100).await.unwrap(), 101, "the same second: one after");
        assert_eq!(kept(&s).await, ("".into(), 101));
        assert_eq!(put(&s, P, "m2", 50).await.unwrap(), 102, "a clock set back: still after");
        assert_eq!(put(&s, P, "m3", 500).await.unwrap(), 500);
    }

    #[tokio::test]
    async fn a_copy_stands_by_its_time_and_of_one_time_by_the_greater_mark() {
        let s = Store::open_in_memory().await.unwrap();
        assert!(merge(&s, P, "b", 100).await.unwrap(), "nothing kept: taken");
        assert!(!merge(&s, P, "z", 99).await.unwrap(), "older: left");
        assert!(!merge(&s, P, "a", 100).await.unwrap(), "as old, the smaller mark: left");
        assert!(!merge(&s, P, "b", 100).await.unwrap(), "the very row: nothing changes");
        assert_eq!(kept(&s).await, ("b".into(), 100));
        assert!(merge(&s, P, "c", 100).await.unwrap(), "as old, the greater mark: taken");
        assert!(merge(&s, P, "", 101).await.unwrap(), "a taking back that is newer: taken");
        assert_eq!(kept(&s).await, ("".into(), 101));
        // Of one `at`, any mark is greater than the taking back.
        assert!(merge(&s, P, "a", 101).await.unwrap());
        assert_eq!(kept(&s).await, ("a".into(), 101));
    }

    /// Row 24 of the review of 2026-12-12: a device whose clock is a year
    /// ahead made a check. Its `at` is taken as it is, not as now: my word
    /// after it is dated past it and stands on both devices. Were it taken
    /// as now here, the taking back would be dated before the row the
    /// other device keeps, left there, and undone here by its next copy.
    #[tokio::test]
    async fn a_word_after_a_row_dated_ahead_stands_on_every_device() {
        let right = Store::open_in_memory().await.unwrap();
        let fast = Store::open_in_memory().await.unwrap();
        let now = 1_800_000_000;
        let year = 365 * 86_400;
        let at = put(&fast, P, "m", now + year).await.unwrap();
        assert!(merge(&right, P, "m", at).await.unwrap());
        assert_eq!(kept(&right).await, ("m".into(), now + year), "a time ahead is kept as it came");
        // Taken back here on a right clock: dated after the row kept.
        let back = put(&right, P, "", now + 10).await.unwrap();
        assert_eq!(back, now + year + 1);
        assert!(merge(&fast, P, "", back).await.unwrap(), "the device ahead takes it");
        assert_eq!(kept(&fast).await, kept(&right).await);
        // Its next copy changes nothing here.
        assert!(!merge(&right, P, "m", at).await.unwrap());
        assert_eq!(kept(&right).await, ("".into(), now + year + 1));
    }

    #[tokio::test]
    async fn the_newest_come_first_and_no_more_than_asked() {
        let s = Store::open_in_memory().await.unwrap();
        for n in 0..5 {
            put(&s, &format!("p{n}"), "m", 100 + n).await.unwrap();
        }
        let rows = newest(&s, 3).await.unwrap();
        assert_eq!(rows.iter().map(|r| (r.peer.as_str(), r.at)).collect::<Vec<_>>(), [("p4", 104), ("p3", 103), ("p2", 102)]);
    }
}
