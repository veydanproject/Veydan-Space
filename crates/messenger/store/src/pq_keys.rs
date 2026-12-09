// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! `msg_pq_keys`: the post-quantum key of each account as this device last
//! took it from its key record (kind 10390, internal/messenger-wire.md §3,
//! «Запись ключа (kind 10390)»), mine among them; `msg_pq_key_changes`:
//! when the key of another account was replaced — by a greater generation,
//! or by the key that stands under the same one, told.
//!
//! The table is a ratchet (decision D4 of internal/pq-plan.md, «без тихого
//! отката»): [`apply`] stores a key when none is, replaces it with a
//! greater generation, ignores a smaller one. Nothing removes a row but
//! the wipe of the account: a key once seen is never forgotten because a
//! relay hid or lost its record, or its author deleted it. The bytes of
//! the key are not checked here (the runtime parses the record first,
//! `veydan_pq::KeyRecord::parse`).
//!
//! **Two keys under one generation** (two devices of an account that made
//! a secret each at the same moment; internal/messenger-wire.md §3,
//! «Два ключа под одним поколением»): one of them stands for everybody,
//! by a rule that reads the two keys and nothing else ([`outranks`]: the
//! smaller bytes), so whoever saw both keeps the same one in whatever
//! order they came. The key that stands replaces the other; the other
//! coming after it is refused, as before. The replacement is quiet only
//! for the very first key this device took of the account, within
//! [`SETTLE_SECS`] of taking it and with no change of the key recorded for
//! the account — two devices that turned the protection on are settling,
//! and trust on first use has nothing to guard yet. Every other one is
//! recorded as a change of the key, like a greater generation (the page
//! is told «the key changed»): a key that came by a change — a reset
//! after a leak above all — is never swapped without a word, or whoever
//! holds the nsec would publish a smaller key under the new generation
//! and take every peer that had just followed the reset.
//!
//! One record is applied at a time in the process (the runtime's driver);
//! the transaction is `IMMEDIATE`, so another process waits for it.

use crate::{storage, Store};
use messenger_core::Result;

/// A key as kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PqKeyRow {
    pub pubkey: String,
    pub generation: u32,
    /// The ML-KEM-768 public key, 1184 bytes.
    pub kem_key: Vec<u8>,
    /// The record kept: the newest of this generation and key.
    pub event_id: String,
    pub event_created_at: i64,
    /// When this device first took a key of this generation: a key that
    /// outranks the one kept under the same generation leaves it as it
    /// was ([`SETTLE_SECS`] is counted from it).
    pub first_seen_at: i64,
    /// When a relay last brought this very key.
    pub confirmed_at: i64,
    /// Another key under the kept generation was seen (refused, or
    /// replaced by the one kept: [`outranks`]); `None` once a greater
    /// generation is taken. A mark for whoever looks at the row: no rule
    /// reads it.
    pub conflict_generation: Option<u32>,
}

/// One replacement of a key: by a greater generation, or by the key that
/// stands under the same one (`from_generation == to_generation`) when
/// that was not quiet ([`Ratchet::Outranked`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PqKeyChange {
    pub pubkey: String,
    pub from_generation: u32,
    pub to_generation: u32,
    pub changed_at: i64,
}

/// What [`apply`] did with a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ratchet {
    /// Nothing was kept for the account: the key is now.
    Stored,
    /// A greater generation replaced the key kept (`from`); a change is
    /// recorded.
    Changed { from: u32 },
    /// The very key kept: its timestamps moved.
    Confirmed,
    /// Another key under the generation kept that the kept one outranks
    /// ([`outranks`]): refused, the kept one stays, and the conflict is
    /// marked.
    Conflict,
    /// Another key under the generation kept that outranks the kept one:
    /// it replaced it. `quiet`: the kept one was the first key this device
    /// ever took of the account, taken no longer than [`SETTLE_SECS`] ago,
    /// and no change of the key is recorded for the account; otherwise a
    /// change is recorded (from the generation to itself).
    Outranked { quiet: bool },
    /// A generation below the one kept: nothing done.
    Older,
}

/// How long after this device took the first key of an account another
/// key of the same generation that outranks it takes its place without a
/// word: the time two devices of one account that made a secret each at
/// the same moment need to settle on one — seconds, since the device
/// whose key stands writes its record over the other at once; ten
/// minutes leave room for a relay that is slow. After it, and for any key
/// that came by a change, the replacement is told like any change of the
/// key. Counted on the clock of this device alone (`first_seen_at`); a
/// clock set back is «after it».
pub const SETTLE_SECS: i64 = 600;

/// The length of an ML-KEM-768 public key, the only length [`outranks`]
/// compares.
pub const KEM_KEY_LEN: usize = 1184;

/// Which of two keys under one generation stands for the account: `key`
/// over `other` when its bytes are the smaller. A rule of the two keys
/// alone — not of the dates or the ids of their records, which change
/// when a record is signed again, nor of the order they came in — so
/// every device and every peer that saw both keeps the same one. Two
/// keys of the one length a key has ([`KEM_KEY_LEN`]): anything else
/// outranks nothing and is outranked by nothing, so a prefix is never
/// «the smaller».
pub fn outranks(key: &[u8], other: &[u8]) -> bool {
    key.len() == KEM_KEY_LEN && other.len() == KEM_KEY_LEN && key < other
}

const COLUMNS: &str =
    "pubkey, generation, kem_key, event_id, event_created_at, first_seen_at, confirmed_at, conflict_generation";

type Row = (String, i64, Vec<u8>, String, i64, i64, i64, Option<i64>);

fn read(r: Row) -> PqKeyRow {
    PqKeyRow {
        pubkey: r.0,
        generation: gen_of(r.1),
        kem_key: r.2,
        event_id: r.3,
        event_created_at: r.4,
        first_seen_at: r.5,
        confirmed_at: r.6,
        conflict_generation: r.7.map(gen_of),
    }
}

/// A generation as stored: always written from a `u32`.
fn gen_of(v: i64) -> u32 {
    u32::try_from(v).unwrap_or(0)
}

/// The key kept for `pubkey` (hex).
pub async fn get(store: &Store, pubkey: &str) -> Result<Option<PqKeyRow>> {
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM msg_pq_keys WHERE pubkey = ?")))
        .bind(pubkey)
        .fetch_optional(store.pool())
        .await
        .map_err(storage)?;
    Ok(row.map(read))
}

/// Takes the record (`generation`, `kem_key`) of `pubkey` that came as
/// event `event_id` of `event_created_at`, at `now`, by the ratchet.
pub async fn apply(
    store: &Store,
    pubkey: &str,
    generation: u32,
    kem_key: &[u8],
    event_id: &str,
    event_created_at: i64,
    now: i64,
) -> Result<Ratchet> {
    let mut tx = store.pool().begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    let kept: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM msg_pq_keys WHERE pubkey = ?")))
        .bind(pubkey)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
    let gen = i64::from(generation);
    let outcome = match kept.map(read) {
        None => {
            sqlx::query(
                "INSERT INTO msg_pq_keys (pubkey, generation, kem_key, event_id, event_created_at, first_seen_at, confirmed_at, conflict_generation)
                 VALUES (?, ?, ?, ?, ?, ?, ?, NULL)",
            )
            .bind(pubkey)
            .bind(gen)
            .bind(kem_key)
            .bind(event_id)
            .bind(event_created_at)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
            Ratchet::Stored
        }
        Some(row) if generation > row.generation => {
            sqlx::query(
                "UPDATE msg_pq_keys SET generation = ?, kem_key = ?, event_id = ?, event_created_at = ?, first_seen_at = ?,
                   confirmed_at = ?, conflict_generation = NULL WHERE pubkey = ?",
            )
            .bind(gen)
            .bind(kem_key)
            .bind(event_id)
            .bind(event_created_at)
            .bind(now)
            .bind(now)
            .bind(pubkey)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
            sqlx::query("INSERT INTO msg_pq_key_changes (pubkey, from_generation, to_generation, changed_at) VALUES (?, ?, ?, ?)")
                .bind(pubkey)
                .bind(i64::from(row.generation))
                .bind(gen)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
            Ratchet::Changed { from: row.generation }
        }
        Some(row) if generation < row.generation => Ratchet::Older,
        Some(row) if row.kem_key == kem_key => {
            // The newest record of the same key is the one kept.
            let newer = event_created_at > row.event_created_at;
            sqlx::query(
                "UPDATE msg_pq_keys SET confirmed_at = MAX(confirmed_at, ?),
                   event_id = CASE WHEN ? THEN ? ELSE event_id END,
                   event_created_at = CASE WHEN ? THEN ? ELSE event_created_at END
                 WHERE pubkey = ?",
            )
            .bind(now)
            .bind(newer)
            .bind(event_id)
            .bind(newer)
            .bind(event_created_at)
            .bind(pubkey)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
            Ratchet::Confirmed
        }
        Some(row) if outranks(kem_key, &row.kem_key) => {
            // The key that stands for the generation takes the place of
            // the one kept; when the generation was first seen stays.
            // Quiet only for the first key ever taken of the account: a
            // generation that came by a change stamps `first_seen_at`
            // anew, and its window would open again after every reset.
            let changed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM msg_pq_key_changes WHERE pubkey = ?")
                .bind(pubkey)
                .fetch_one(&mut *tx)
                .await
                .map_err(storage)?;
            let quiet = changed == 0 && (0..=SETTLE_SECS).contains(&now.saturating_sub(row.first_seen_at));
            sqlx::query(
                "UPDATE msg_pq_keys SET kem_key = ?, event_id = ?, event_created_at = ?, confirmed_at = MAX(confirmed_at, ?),
                   conflict_generation = ? WHERE pubkey = ?",
            )
            .bind(kem_key)
            .bind(event_id)
            .bind(event_created_at)
            .bind(now)
            .bind(gen)
            .bind(pubkey)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
            if !quiet {
                sqlx::query("INSERT INTO msg_pq_key_changes (pubkey, from_generation, to_generation, changed_at) VALUES (?, ?, ?, ?)")
                    .bind(pubkey)
                    .bind(gen)
                    .bind(gen)
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(storage)?;
            }
            Ratchet::Outranked { quiet }
        }
        Some(_) => {
            sqlx::query("UPDATE msg_pq_keys SET conflict_generation = ? WHERE pubkey = ?")
                .bind(gen)
                .bind(pubkey)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
            Ratchet::Conflict
        }
    };
    tx.commit().await.map_err(storage)?;
    Ok(outcome)
}

/// The changes of the key of `pubkey`, oldest first.
pub async fn changes(store: &Store, pubkey: &str) -> Result<Vec<PqKeyChange>> {
    let rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT pubkey, from_generation, to_generation, changed_at FROM msg_pq_key_changes WHERE pubkey = ? ORDER BY changed_at, id",
    )
    .bind(pubkey)
    .fetch_all(store.pool())
    .await
    .map_err(storage)?;
    Ok(rows
        .into_iter()
        .map(|(pubkey, from, to, changed_at)| PqKeyChange {
            pubkey,
            from_generation: gen_of(from),
            to_generation: gen_of(to),
            changed_at,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "p";

    async fn kept(s: &Store) -> PqKeyRow {
        get(s, P).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn nothing_kept_stores_the_key() {
        let s = Store::open_in_memory().await.unwrap();
        assert_eq!(get(&s, P).await.unwrap(), None);
        assert_eq!(apply(&s, P, 1, &[1; 4], "e1", 10, 100).await.unwrap(), Ratchet::Stored);
        let r = kept(&s).await;
        assert_eq!((r.generation, r.kem_key.as_slice(), r.event_id.as_str(), r.event_created_at), (1, &[1u8; 4][..], "e1", 10));
        assert_eq!((r.first_seen_at, r.confirmed_at, r.conflict_generation), (100, 100, None));
        assert!(changes(&s, P).await.unwrap().is_empty(), "a first key is no change");
    }

    #[tokio::test]
    async fn a_greater_generation_replaces_the_key_and_is_remembered_as_a_change() {
        let s = Store::open_in_memory().await.unwrap();
        apply(&s, P, 1, &[1; 4], "e1", 10, 100).await.unwrap();
        apply(&s, P, 1, &[2; 4], "x", 11, 101).await.unwrap();
        assert_eq!(apply(&s, P, 3, &[3; 4], "e3", 20, 200).await.unwrap(), Ratchet::Changed { from: 1 });
        let r = kept(&s).await;
        assert_eq!((r.generation, r.kem_key.as_slice(), r.event_id.as_str()), (3, &[3u8; 4][..], "e3"));
        assert_eq!((r.first_seen_at, r.confirmed_at, r.conflict_generation), (200, 200, None), "the conflict of the old one is gone");
        assert_eq!(
            changes(&s, P).await.unwrap(),
            vec![PqKeyChange { pubkey: P.into(), from_generation: 1, to_generation: 3, changed_at: 200 }]
        );
    }

    #[tokio::test]
    async fn the_same_key_again_moves_its_timestamps_only() {
        let s = Store::open_in_memory().await.unwrap();
        apply(&s, P, 2, &[1; 4], "e1", 10, 100).await.unwrap();
        assert_eq!(apply(&s, P, 2, &[1; 4], "e0", 5, 150).await.unwrap(), Ratchet::Confirmed);
        let r = kept(&s).await;
        assert_eq!((r.event_id.as_str(), r.first_seen_at, r.confirmed_at), ("e1", 100, 150), "an older copy keeps the record");
        assert_eq!(apply(&s, P, 2, &[1; 4], "e2", 30, 120).await.unwrap(), Ratchet::Confirmed);
        let r = kept(&s).await;
        assert_eq!((r.event_id.as_str(), r.event_created_at, r.confirmed_at), ("e2", 30, 150), "a newer record of it is kept, time never back");
        assert!(changes(&s, P).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn another_key_under_the_same_generation_is_refused() {
        let s = Store::open_in_memory().await.unwrap();
        apply(&s, P, 2, &[1; 4], "e1", 10, 100).await.unwrap();
        assert_eq!(apply(&s, P, 2, &[9; 4], "evil", 99, 200).await.unwrap(), Ratchet::Conflict);
        let r = kept(&s).await;
        assert_eq!((r.kem_key.as_slice(), r.event_id.as_str(), r.confirmed_at), (&[1u8; 4][..], "e1", 100));
        assert_eq!(r.conflict_generation, Some(2));
        assert!(changes(&s, P).await.unwrap().is_empty());
    }

    /// Two keys under one generation: the smaller stands, in whatever
    /// order they came, and nothing of the row is lost by the order.
    #[tokio::test]
    async fn of_two_keys_under_one_generation_the_same_one_stands_in_either_order() {
        let (small, great) = (key(1), key(9));
        assert!(outranks(&small, &great) && !outranks(&great, &small) && !outranks(&small, &small));
        // Only two whole keys are compared: a prefix is not «the smaller».
        assert!(!outranks(&small[..4], &great) && !outranks(&small, &great[..4]) && !outranks(&[1; 4], &[9; 4]));
        // The one that stands came first: the other is refused.
        let first = Store::open_in_memory().await.unwrap();
        apply(&first, P, 1, &small, "s", 10, 100).await.unwrap();
        assert_eq!(apply(&first, P, 1, &great, "g", 11, 101).await.unwrap(), Ratchet::Conflict);
        // The other came first: the one that stands takes its place.
        let second = Store::open_in_memory().await.unwrap();
        apply(&second, P, 1, &great, "g", 11, 100).await.unwrap();
        assert_eq!(apply(&second, P, 1, &small, "s", 10, 101).await.unwrap(), Ratchet::Outranked { quiet: true });
        for s in [&first, &second] {
            let r = kept(s).await;
            assert_eq!((r.generation, r.kem_key.as_slice(), r.event_id.as_str(), r.event_created_at), (1, &small[..], "s", 10));
            assert_eq!((r.first_seen_at, r.conflict_generation), (100, Some(1)), "the generation was first seen then");
            assert!(changes(s, P).await.unwrap().is_empty(), "settled without a word");
        }
        // And the other again changes nothing.
        assert_eq!(apply(&second, P, 1, &great, "g2", 50, 300).await.unwrap(), Ratchet::Conflict);
        assert_eq!(kept(&second).await.kem_key, small);
        // A greater generation still replaces whatever stands.
        assert_eq!(apply(&second, P, 2, &great, "g3", 60, 400).await.unwrap(), Ratchet::Changed { from: 1 });
        assert_eq!(kept(&second).await.conflict_generation, None);
    }

    /// A key that outranks the kept one long after the generation was first
    /// seen takes its place too, and that is a change of the key the page
    /// is told of; so it is when the clock went back.
    #[tokio::test]
    async fn a_key_that_outranks_the_kept_one_after_the_settling_is_a_change() {
        for (seen, now) in [(100, 100 + SETTLE_SECS + 1), (5_000, 4_999)] {
            let s = Store::open_in_memory().await.unwrap();
            apply(&s, P, 2, &key(9), "g", 11, seen).await.unwrap();
            assert_eq!(apply(&s, P, 2, &key(1), "s", 10, now).await.unwrap(), Ratchet::Outranked { quiet: false });
            assert_eq!(kept(&s).await.kem_key, key(1));
            assert_eq!(
                changes(&s, P).await.unwrap(),
                vec![PqKeyChange { pubkey: P.into(), from_generation: 2, to_generation: 2, changed_at: now }]
            );
        }
        // At the very end of the settling: still quiet.
        let s = Store::open_in_memory().await.unwrap();
        apply(&s, P, 2, &key(9), "g", 11, 100).await.unwrap();
        assert_eq!(apply(&s, P, 2, &key(1), "s", 10, 100 + SETTLE_SECS).await.unwrap(), Ratchet::Outranked { quiet: true });
    }

    /// The quiet settling is of the first key of an account alone. After
    /// a reset (a greater generation, a change) a smaller key under the
    /// new generation is never taken without a word, however soon it
    /// comes: or whoever holds the nsec would follow every reset with a
    /// smaller key and take the peers that had just followed it.
    #[tokio::test]
    async fn a_key_that_outranks_one_that_came_by_a_change_is_never_quiet() {
        let s = Store::open_in_memory().await.unwrap();
        apply(&s, P, 1, &key(5), "e1", 10, 100).await.unwrap();
        // The owner makes the secret anew after a leak.
        assert_eq!(apply(&s, P, 2, &key(7), "e2", 20, 5_000).await.unwrap(), Ratchet::Changed { from: 1 });
        // A second later, a smaller key under the new generation.
        assert_eq!(apply(&s, P, 2, &key(3), "thief", 21, 5_001).await.unwrap(), Ratchet::Outranked { quiet: false });
        assert_eq!(
            changes(&s, P).await.unwrap().iter().map(|c| (c.from_generation, c.to_generation, c.changed_at)).collect::<Vec<_>>(),
            vec![(1, 2, 5_000), (2, 2, 5_001)],
            "told as a change of the key"
        );
    }

    /// A smallest key put under the current generation long after it was
    /// taken is a change (told); and so is every later swap under any
    /// generation of that account, a reset in between or not.
    #[tokio::test]
    async fn after_a_change_was_recorded_no_swap_under_a_generation_is_quiet_again() {
        let s = Store::open_in_memory().await.unwrap();
        apply(&s, P, 1, &key(5), "e1", 10, 100).await.unwrap();
        let late = 100 + SETTLE_SECS + 1;
        assert_eq!(apply(&s, P, 1, &key(0), "thief", 11, late).await.unwrap(), Ratchet::Outranked { quiet: false });
        // The owner resets; the same hand follows at once.
        assert_eq!(apply(&s, P, 2, &key(7), "e2", 20, late + 10).await.unwrap(), Ratchet::Changed { from: 1 });
        assert_eq!(apply(&s, P, 2, &key(0), "thief2", 21, late + 11).await.unwrap(), Ratchet::Outranked { quiet: false });
        assert_eq!(changes(&s, P).await.unwrap().len(), 3);
        // And within the settling of the very first key, one quiet swap
        // leaves the next one quiet too (three devices at once), since no
        // change was recorded.
        let s = Store::open_in_memory().await.unwrap();
        apply(&s, P, 1, &key(9), "a", 10, 100).await.unwrap();
        assert_eq!(apply(&s, P, 1, &key(5), "b", 10, 101).await.unwrap(), Ratchet::Outranked { quiet: true });
        assert_eq!(apply(&s, P, 1, &key(2), "c", 10, 102).await.unwrap(), Ratchet::Outranked { quiet: true });
        assert!(changes(&s, P).await.unwrap().is_empty());
    }

    /// A whole key of one byte.
    fn key(b: u8) -> Vec<u8> {
        vec![b; KEM_KEY_LEN]
    }

    #[tokio::test]
    async fn a_smaller_generation_is_ignored() {
        let s = Store::open_in_memory().await.unwrap();
        apply(&s, P, 4, &[1; 4], "e1", 10, 100).await.unwrap();
        assert_eq!(apply(&s, P, 3, &[2; 4], "old", 500, 200).await.unwrap(), Ratchet::Older);
        assert_eq!(kept(&s).await.generation, 4);
        assert_eq!(kept(&s).await.confirmed_at, 100);
    }

    /// Migration 051 on a database that holds what the version before it
    /// wrote: the tables come, nothing else moves, and running it again
    /// changes nothing.
    #[tokio::test]
    async fn migration_051_applies_on_an_existing_database() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = messenger_core::MessengerConfig::new(dir.path().join("msg"));
        tokio::fs::create_dir_all(cfg.data_dir()).await.unwrap();
        let url = format!("sqlite://{}?mode=rwc", cfg.db_path().to_string_lossy());
        let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
        let mut before = sqlx::migrate!("./migrations");
        before.migrations = std::borrow::Cow::Owned(before.migrations.iter().filter(|m| m.version < 51).cloned().collect());
        before.run(&pool).await.unwrap();
        sqlx::query("INSERT INTO msg_settings (key, value) VALUES ('dm.relays_published', 'x')").execute(&pool).await.unwrap();
        let tables: Vec<String> = sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'msg_pq%'")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(tables.is_empty(), "{tables:?}");
        pool.close().await;

        let s = Store::open(&cfg).await.unwrap();
        assert!(s.schema_version().await.unwrap() >= 51);
        assert_eq!(crate::settings::get(&s, "dm.relays_published").await.unwrap().as_deref(), Some("x"));
        assert_eq!(apply(&s, P, 1, &[1; 4], "e1", 10, 100).await.unwrap(), Ratchet::Stored);
        sqlx::raw_sql(include_str!("../migrations/051_pq_keys.sql")).execute(s.pool()).await.unwrap();
        assert_eq!(kept(&s).await.event_id, "e1");
    }
}
