// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Wrong secrets in a row and the wait they cost: counted in `lock_state`,
//! so a restart forgives nothing, and by the wall clock, so the wait runs
//! while the app is closed.
//!
//! Two counts, each forgiven only by its own right secret: the lock's (the
//! PIN or password in force: `unlock`, `verify`, the `current` of `set`)
//! and the one of the replaced keys (`open_replaced_keys`: the PIN this
//! device had before a synced row brought another lock). An unlock says
//! nothing of the secret of a replaced key, so it does not forgive the
//! guesses at it.
//!
//! A count is of what was guessed at. The lock's is kept with a print of
//! the key row and the lock it states ([`Attempts::only_of`]): a lock that
//! sync changed or took off, or one set anew after a wipe, starts clean —
//! the guesses were at another secret. The one of the replaced keys goes
//! when no key waits any more.
//!
//! The limit holds inside the app only: the wraps lie in the data file,
//! and whoever copies the file or moves the clock of the device is not
//! slowed by it (pq-plan §11, row 113).

use crate::error::{Error, Result};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Sqlite};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// The wall clock of the limit: seconds since the Unix epoch.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// The clock of the system.
pub(crate) fn system_clock() -> Clock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    })
}

/// Whose secret was wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    /// The PIN or password of the lock in force.
    Lock,
    /// The secret named for the replaced keys.
    Replaced,
}

impl Scope {
    /// The `lock_state` keys of the count and of the time of the last
    /// wrong secret.
    fn keys(self) -> (&'static str, &'static str) {
        match self {
            Self::Lock => ("attempts_failed", "attempts_failed_at"),
            Self::Replaced => ("replaced_attempts_failed", "replaced_attempts_failed_at"),
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Lock => 0,
            Self::Replaced => 1,
        }
    }
}

/// The `lock_state` key of the print of the lock the count of
/// [`Scope::Lock`] is of.
const LOCK_PRINT: &str = "attempts_failed_of";

/// The print of a lock for [`Attempts::only_of`]: of the vault id of the
/// key row and the hash of the PIN or password it states (none: empty).
/// Never negative; it tells one lock from another and guards nothing.
pub(crate) fn lock_print(vault_id: &str, lock_hash: Option<&str>) -> i64 {
    let mut hasher = Sha256::new();
    hasher.update(b"veydan/lock-attempts/v1\0");
    hasher.update(vault_id.as_bytes());
    hasher.update([0]);
    hasher.update(lock_hash.unwrap_or_default().as_bytes());
    let digest = hasher.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(first) & i64::MAX
}

/// Seconds to wait after `failed` wrong secrets in a row: none for the
/// first two, then a wait that grows with every further one, up to a
/// quarter of an hour.
pub(crate) fn wait_after(failed: u32) -> u64 {
    match failed {
        0..=2 => 0,
        3 => 1,
        4 => 5,
        5 => 30,
        6 => 60,
        7 => 300,
        _ => 900,
    }
}

/// Wrong secrets in a row and when the last one came.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Count {
    failed: u32,
    at: u64,
}

pub(crate) struct Attempts {
    clock: Clock,
    /// The counts of a data file without `lock_state` (one the app has not
    /// moved to step 4 of the schema: the share extension never migrates):
    /// kept for the run.
    memory: Mutex<[Count; 2]>,
    /// The print of the lock of such a data file, as [`LOCK_PRINT`].
    memory_print: Mutex<Option<i64>>,
}

impl Default for Attempts {
    fn default() -> Self {
        Self::with_clock(system_clock())
    }
}

/// `lock_state` is not there: a data file before step 4 of the schema.
fn no_table(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(e) if e.message().contains("no such table"))
}

impl Attempts {
    pub(crate) fn with_clock(clock: Clock) -> Self {
        Self {
            clock,
            memory: Mutex::new([Count::default(); 2]),
            memory_print: Mutex::new(None),
        }
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    async fn read(&self, db: &Pool<Sqlite>, scope: Scope) -> Result<Count> {
        let (failed_key, at_key) = scope.keys();
        let rows: Vec<(String, i64)> =
            match sqlx::query_as("SELECT key, value FROM lock_state WHERE key IN (?, ?)")
                .bind(failed_key)
                .bind(at_key)
                .fetch_all(db)
                .await
            {
                Ok(rows) => rows,
                Err(e) if no_table(&e) => {
                    return Ok(self.memory.lock().expect("attempts")[scope.index()])
                }
                Err(e) => return Err(Error::db(e)),
            };
        let value = |key: &str| rows.iter().find(|(k, _)| k == key).map_or(0, |(_, v)| *v);
        Ok(Count {
            failed: u32::try_from(value(failed_key)).unwrap_or(u32::MAX),
            at: u64::try_from(value(at_key)).unwrap_or(0),
        })
    }

    async fn write(&self, db: &Pool<Sqlite>, scope: Scope, count: Count) -> Result<()> {
        self.memory.lock().expect("attempts")[scope.index()] = count;
        let (failed_key, at_key) = scope.keys();
        let written = sqlx::query(
            "INSERT INTO lock_state (key, value) VALUES (?, ?), (?, ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(failed_key)
        .bind(i64::from(count.failed))
        .bind(at_key)
        .bind(i64::try_from(count.at).unwrap_or(i64::MAX))
        .execute(db)
        .await;
        match written {
            Ok(_) => Ok(()),
            Err(e) if no_table(&e) => Ok(()),
            Err(e) => Err(Error::db(e)),
        }
    }

    /// Whether a secret of `scope` is looked at now: [`Error::Wait`] with
    /// the seconds left while the wait of the wrong ones before it runs.
    ///
    /// A clock that stands before the last wrong secret was moved back
    /// since: the wait starts again from now, once, instead of lasting for
    /// as long as the clock was ahead.
    pub(crate) async fn admit(&self, db: &Pool<Sqlite>, scope: Scope) -> Result<()> {
        let mut count = self.read(db, scope).await?;
        let wait = wait_after(count.failed);
        if wait == 0 {
            return Ok(());
        }
        let now = self.now();
        if now < count.at {
            count.at = now;
            self.write(db, scope, count).await?;
        }
        let left = wait.saturating_sub(now - count.at);
        if left == 0 {
            Ok(())
        } else {
            Err(Error::Wait(left))
        }
    }

    /// A wrong secret of `scope` came: one more in a row, counted from now.
    /// The count is added to in the statement that stores it, so two wrong
    /// secrets at once are two.
    pub(crate) async fn failed(&self, db: &Pool<Sqlite>, scope: Scope) -> Result<()> {
        let now = self.now();
        {
            let mut memory = self.memory.lock().expect("attempts");
            let count = &mut memory[scope.index()];
            count.failed = count.failed.saturating_add(1);
            count.at = now;
        }
        let (failed_key, at_key) = scope.keys();
        let written = sqlx::query(
            "INSERT INTO lock_state (key, value) VALUES (?, 1), (?, ?)
             ON CONFLICT(key) DO UPDATE SET value = CASE
                 WHEN lock_state.key = ? THEN lock_state.value + 1
                 ELSE excluded.value
             END",
        )
        .bind(failed_key)
        .bind(at_key)
        .bind(i64::try_from(now).unwrap_or(i64::MAX))
        .bind(failed_key)
        .execute(db)
        .await;
        match written {
            Ok(_) => Ok(()),
            Err(e) if no_table(&e) => Ok(()),
            Err(e) => Err(Error::db(e)),
        }
    }

    /// The right secret of `scope` came: the wrong ones before it are
    /// forgotten. Nothing is written when none was counted.
    pub(crate) async fn forgive(&self, db: &Pool<Sqlite>, scope: Scope) -> Result<()> {
        if self.read(db, scope).await? == Count::default() {
            self.memory.lock().expect("attempts")[scope.index()] = Count::default();
            return Ok(());
        }
        self.write(db, scope, Count::default()).await
    }

    /// The count of [`Scope::Lock`] is kept only while it is of the lock
    /// `print` names ([`lock_print`]): one counted against another lock —
    /// sync changed the lock or took it off, a wipe removed it — is
    /// forgotten. Called before a secret of the lock is admitted.
    pub(crate) async fn only_of(&self, db: &Pool<Sqlite>, print: i64) -> Result<()> {
        let stored: Option<i64> =
            match sqlx::query_scalar("SELECT value FROM lock_state WHERE key = ?")
                .bind(LOCK_PRINT)
                .fetch_optional(db)
                .await
            {
                Ok(stored) => stored,
                Err(e) if no_table(&e) => *self.memory_print.lock().expect("attempts"),
                Err(e) => return Err(Error::db(e)),
            };
        match stored {
            Some(stored) if stored != print => self.forgive(db, Scope::Lock).await,
            _ => Ok(()),
        }
    }

    /// The count of [`Scope::Lock`] is of the lock `print` names from now.
    /// Called with every wrong secret of the lock.
    pub(crate) async fn of_lock(&self, db: &Pool<Sqlite>, print: i64) -> Result<()> {
        *self.memory_print.lock().expect("attempts") = Some(print);
        let written = sqlx::query(
            "INSERT INTO lock_state (key, value) VALUES (?, ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(LOCK_PRINT)
        .bind(print)
        .execute(db)
        .await;
        match written {
            Ok(_) => Ok(()),
            Err(e) if no_table(&e) => Ok(()),
            Err(e) => Err(Error::db(e)),
        }
    }

    /// Wrong secrets of `scope` in a row.
    #[cfg(test)]
    pub(crate) async fn failures(&self, db: &Pool<Sqlite>, scope: Scope) -> u32 {
        self.read(db, scope).await.expect("attempts").failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{clock, pool};
    use std::sync::atomic::Ordering;

    #[test]
    fn the_wait_grows_with_the_wrong_secrets_and_stops_growing() {
        let waits: Vec<u64> = (0..=10).map(wait_after).collect();
        assert_eq!(waits, [0, 0, 0, 1, 5, 30, 60, 300, 900, 900, 900]);
        assert_eq!(wait_after(u32::MAX), 900);
    }

    /// The count lives in the data file: another limiter over the file (a
    /// restart, the share extension) sees it, and each scope keeps its own.
    #[tokio::test]
    async fn the_count_is_in_the_data_file_and_each_scope_has_its_own() {
        let (db, _dir) = pool().await;
        let (now, time) = clock(1_000);
        let attempts = Attempts::with_clock(time.clone());
        for _ in 0..3 {
            attempts.admit(&db, Scope::Replaced).await.unwrap();
            attempts.failed(&db, Scope::Replaced).await.unwrap();
        }
        assert_eq!(
            attempts.admit(&db, Scope::Replaced).await.unwrap_err(),
            Error::Wait(1)
        );
        attempts.admit(&db, Scope::Lock).await.unwrap();

        let restarted = Attempts::with_clock(time);
        assert_eq!(restarted.failures(&db, Scope::Replaced).await, 3);
        assert_eq!(
            restarted.admit(&db, Scope::Replaced).await.unwrap_err(),
            Error::Wait(1)
        );
        now.store(1_001, Ordering::SeqCst);
        restarted.admit(&db, Scope::Replaced).await.unwrap();

        // The right secret of the lock forgives the lock's count alone.
        restarted.forgive(&db, Scope::Lock).await.unwrap();
        assert_eq!(restarted.failures(&db, Scope::Replaced).await, 3);
        restarted.forgive(&db, Scope::Replaced).await.unwrap();
        assert_eq!(restarted.failures(&db, Scope::Replaced).await, 0);
        db.close().await;
    }

    /// A clock moved back does not stretch the wait past its length, and
    /// does not end it.
    #[tokio::test]
    async fn a_clock_moved_back_starts_the_wait_again_once() {
        let (db, _dir) = pool().await;
        let (now, time) = clock(50_000);
        let attempts = Attempts::with_clock(time);
        for _ in 0..5 {
            attempts.failed(&db, Scope::Lock).await.unwrap();
        }
        assert_eq!(
            attempts.admit(&db, Scope::Lock).await.unwrap_err(),
            Error::Wait(30)
        );

        now.store(10_000, Ordering::SeqCst);
        assert_eq!(
            attempts.admit(&db, Scope::Lock).await.unwrap_err(),
            Error::Wait(30)
        );
        now.store(10_029, Ordering::SeqCst);
        assert_eq!(
            attempts.admit(&db, Scope::Lock).await.unwrap_err(),
            Error::Wait(1)
        );
        now.store(10_030, Ordering::SeqCst);
        attempts.admit(&db, Scope::Lock).await.unwrap();
        db.close().await;
    }

    /// The count of the lock is of one lock: under the print of another
    /// it is forgotten, under its own it stays. The count of the replaced
    /// keys is not touched.
    #[tokio::test]
    async fn the_count_of_the_lock_does_not_outlive_the_lock_it_was_of() {
        let (db, _dir) = pool().await;
        let (_now, time) = clock(100);
        let attempts = Attempts::with_clock(time);
        let ours = lock_print("a", Some("hash of 1111"));
        assert_ne!(ours, lock_print("a", Some("hash of 2222")));
        assert_ne!(ours, lock_print("b", Some("hash of 1111")));
        assert!(ours >= 0);
        attempts.only_of(&db, ours).await.unwrap();
        for scope in [Scope::Lock, Scope::Replaced] {
            for _ in 0..4 {
                attempts.failed(&db, scope).await.unwrap();
            }
        }
        attempts.of_lock(&db, ours).await.unwrap();
        attempts.only_of(&db, ours).await.unwrap();
        assert_eq!(attempts.failures(&db, Scope::Lock).await, 4);
        assert_eq!(
            attempts.admit(&db, Scope::Lock).await.unwrap_err(),
            Error::Wait(5)
        );

        attempts
            .only_of(&db, lock_print("a", Some("hash of 2222")))
            .await
            .unwrap();
        assert_eq!(attempts.failures(&db, Scope::Lock).await, 0);
        attempts.admit(&db, Scope::Lock).await.unwrap();
        assert_eq!(attempts.failures(&db, Scope::Replaced).await, 4);
        db.close().await;
    }

    /// A data file the app has not moved to step 4 of the schema has no
    /// `lock_state`: the count is kept for the run.
    #[tokio::test]
    async fn a_data_file_without_the_table_counts_in_memory() {
        let (db, _dir) = pool().await;
        sqlx::query("DROP TABLE lock_state")
            .execute(&db)
            .await
            .unwrap();
        let (now, time) = clock(7);
        let attempts = Attempts::with_clock(time);
        for _ in 0..4 {
            attempts.failed(&db, Scope::Lock).await.unwrap();
        }
        assert_eq!(
            attempts.admit(&db, Scope::Lock).await.unwrap_err(),
            Error::Wait(5)
        );
        now.store(12, Ordering::SeqCst);
        attempts.admit(&db, Scope::Lock).await.unwrap();
        attempts.forgive(&db, Scope::Lock).await.unwrap();
        assert_eq!(attempts.failures(&db, Scope::Lock).await, 0);
        db.close().await;
    }
}
