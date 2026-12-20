// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! `msg_outbox`: outgoing requests persisted until a relay accepts them.
//! The stored `Outbound` already contains the signed event, so a retry
//! republishes the same event id — unless the event was put anew in its
//! place ([`replace`]: a gift wrap of a message sealed under NIP-44 to a
//! receiver whose post-quantum key came since).
//!
//! A row may have a deadline (`expires_at`): a message the user wrote is
//! tried until then and is `abandoned` after. A row without one is tried
//! until it leaves.

use crate::{storage, Store};
use messenger_core::{Outbound, Result};

pub const STATE_QUEUED: &str = "queued";
pub const STATE_PUBLISHING: &str = "publishing";
pub const STATE_PUBLISHED: &str = "published";
pub const STATE_FAILED: &str = "failed";
/// Given up: past its deadline, or refused by the relays. Never retried
/// unless the user asks.
pub const STATE_ABANDONED: &str = "abandoned";

const COLUMNS: &str =
    "local_id, outbound_json, state, attempts, next_retry_at, last_error, created_at, updated_at, expires_at, rejections";

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct OutboxRow {
    pub local_id: String,
    pub outbound_json: String,
    pub state: String,
    pub attempts: i64,
    pub next_retry_at: i64,
    pub last_error: Option<String>,
    /// When it was queued (or queued again by a retry).
    pub created_at: i64,
    pub updated_at: i64,
    /// Until when it is tried; `None`: until it leaves.
    pub expires_at: Option<i64>,
    /// How many times relays refused it outright.
    pub rejections: i64,
}

impl OutboxRow {
    pub fn outbound(&self) -> Result<Outbound> {
        Ok(serde_json::from_str(&self.outbound_json)?)
    }
}

/// Queues a request, due at once.
pub async fn enqueue(store: &Store, local_id: &str, out: &Outbound, now: i64, expires_at: Option<i64>) -> Result<()> {
    sqlx::query(
        "INSERT INTO msg_outbox (local_id, outbound_json, state, attempts, next_retry_at, last_error, created_at, updated_at, expires_at, rejections)
         VALUES (?, ?, ?, 0, ?, NULL, ?, ?, ?, 0)",
    )
    .bind(local_id)
    .bind(serde_json::to_string(out)?)
    .bind(STATE_QUEUED)
    .bind(now)
    .bind(now)
    .bind(now)
    .bind(expires_at)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(())
}

/// Several rows at once, in the order given, all of them or none: what
/// belongs together (the pages of key envelopes of a group operation and
/// the operation that names them) is never half queued by a crash between
/// two of them.
pub async fn enqueue_all(store: &Store, rows: &[(String, &Outbound)], now: i64, expires_at: Option<i64>) -> Result<()> {
    let mut tx = store.pool().begin().await.map_err(storage)?;
    for (local_id, out) in rows {
        sqlx::query(
            "INSERT INTO msg_outbox (local_id, outbound_json, state, attempts, next_retry_at, last_error, created_at, updated_at, expires_at, rejections)
             VALUES (?, ?, ?, 0, ?, NULL, ?, ?, ?, 0)",
        )
        .bind(local_id)
        .bind(serde_json::to_string(out)?)
        .bind(STATE_QUEUED)
        .bind(now)
        .bind(now)
        .bind(now)
        .bind(expires_at)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
    }
    tx.commit().await.map_err(storage)
}

/// How `last_error` starts when a relay refused the row outright on its
/// last try (`messenger_ingress::Outbox`): such a row keeps its backoff
/// when the link comes back ([`due_now_unrefused`]).
pub const REFUSED_PREFIX: &str = "rejected by ";

/// Rows that should be (re)tried now: queued or failed with a due retry
/// time, plus `publishing` rows older than `stale_after` (crashed mid-send).
/// Oldest first, and those of one second in the order they were queued:
/// what was queued together (`enqueue_all`) is tried in its order.
pub async fn due(store: &Store, now: i64, stale_after: i64) -> Result<Vec<OutboxRow>> {
    sqlx::query_as::<_, OutboxRow>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM msg_outbox
         WHERE (state IN ('queued', 'failed') AND next_retry_at <= ?)
            OR (state = 'publishing' AND updated_at <= ?)
         ORDER BY created_at ASC, rowid ASC LIMIT 100"
    )))
    .bind(now)
    .bind(now - stale_after)
    .fetch_all(store.pool())
    .await
    .map_err(storage)
}

pub async fn mark_publishing(store: &Store, local_id: &str) -> Result<()> {
    set_state(store, local_id, STATE_PUBLISHING, None, None, true).await
}

pub async fn mark_published(store: &Store, local_id: &str) -> Result<()> {
    set_state(store, local_id, STATE_PUBLISHED, None, None, false).await
}

/// Not out this time; tried again at `next_retry_at`. `refused`: a relay
/// said no to it, which counts toward giving up; a network that is down
/// does not.
pub async fn mark_failed(store: &Store, local_id: &str, error: &str, next_retry_at: i64, refused: bool) -> Result<()> {
    set_state(store, local_id, STATE_FAILED, Some(error), Some(next_retry_at), false).await?;
    if refused {
        sqlx::query("UPDATE msg_outbox SET rejections = rejections + 1 WHERE local_id = ?")
            .bind(local_id)
            .execute(store.pool())
            .await
            .map_err(storage)?;
    }
    Ok(())
}

/// Every row waiting for its next try (`failed`) is due now: a server
/// that refused them let this device in (a join). Its tries and refusals
/// so far stay. How many.
pub async fn due_now(store: &Store, now: i64) -> Result<u64> {
    let done = sqlx::query("UPDATE msg_outbox SET next_retry_at = ?1 WHERE state = 'failed' AND next_retry_at > ?1")
        .bind(now)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(done.rows_affected())
}

/// Every row waiting for its next try (`failed`) whose last try no relay
/// refused (no relay was connected, none answered in time, the link fell)
/// is due now: the link came back. One a relay refused outright on its
/// last try ([`REFUSED_PREFIX`]) keeps its backoff. Its tries and
/// refusals so far stay. How many.
pub async fn due_now_unrefused(store: &Store, now: i64) -> Result<u64> {
    let done = sqlx::query(
        "UPDATE msg_outbox SET next_retry_at = ?1
         WHERE state = 'failed' AND next_retry_at > ?1 AND substr(COALESCE(last_error, ''), 1, ?2) <> ?3",
    )
    .bind(now)
    .bind(REFUSED_PREFIX.len() as i64)
    .bind(REFUSED_PREFIX)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(done.rows_affected())
}

/// Given up on: not tried again unless the user asks.
pub async fn mark_abandoned(store: &Store, local_id: &str, error: &str) -> Result<()> {
    set_state(store, local_id, STATE_ABANDONED, Some(error), None, false).await
}

/// Manual retry: due now, counters reset, and a row with a deadline gets
/// `ttl` seconds from now; one without stays without.
pub async fn retry_now(store: &Store, local_id: &str, now: i64, ttl: i64) -> Result<()> {
    sqlx::query(
        "UPDATE msg_outbox SET state = 'queued', attempts = 0, rejections = 0, created_at = ?, next_retry_at = ?,
                expires_at = CASE WHEN expires_at IS NULL THEN NULL ELSE ? END, updated_at = ?
         WHERE local_id = ?",
    )
    .bind(now)
    .bind(now)
    .bind(now + ttl)
    .bind(now)
    .bind(local_id)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(())
}

/// What the row `local_id` sends is `out` from now on, in the place of
/// what it held (a gift wrap of a message sealed anew, hybrid, before it
/// leaves: `messenger_ingress::Reseal`). Its state, tries and deadline
/// stay. Nothing for a row that is out already.
pub async fn replace(store: &Store, local_id: &str, out: &Outbound) -> Result<()> {
    sqlx::query("UPDATE msg_outbox SET outbound_json = ? WHERE local_id = ? AND state <> 'published'")
        .bind(serde_json::to_string(out)?)
        .bind(local_id)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(())
}

pub async fn get(store: &Store, local_id: &str) -> Result<Option<OutboxRow>> {
    sqlx::query_as::<_, OutboxRow>(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM msg_outbox WHERE local_id = ?")))
        .bind(local_id)
        .fetch_optional(store.pool())
        .await
        .map_err(storage)
}

/// What is still on its way: neither out nor given up. Named by the states
/// that are (the index of states reads them alone), not by those that are
/// not, which read every row.
pub async fn count_pending(store: &Store) -> Result<i64> {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM msg_outbox WHERE state IN ('queued', 'publishing', 'failed')")
        .fetch_one(store.pool())
        .await
        .map_err(storage)
}

/// How long a row that went out is kept: its message's status is written
/// from it after the batch that sent it (`messages::sync_outbox_status`),
/// seconds later; a day leaves room for a pass that failed, a device that
/// slept, a clock that moved.
pub const KEEP_PUBLISHED_SECS: i64 = 24 * 60 * 60;
/// How long a row given up that nothing names any more is kept. A message
/// shown as not sent names its row (`outbox_local_id`, its own copy's
/// `outbox_self_id`) and keeps it as long as it is there: «Повторить»
/// sends that row again. A setting may name one too (`… | <local id>`:
/// the copies of the post-quantum key record, tried again when given
/// up): kept while named.
pub const KEEP_ABANDONED_SECS: i64 = 7 * 24 * 60 * 60;
/// Rows deleted by one statement: a long backlog goes in short writes, so
/// the ingress and the page wait for none of them long.
const PRUNE_CHUNK: i64 = 2_000;
/// Statements one call of [`prune`] runs of each kind at the most: the
/// pump waits for the call, so a device that never pruned (every event it
/// ever sent has a row) is cleaned over several calls, a short while each,
/// with a pass of the pump between them ([`Pruned::cut_short`]).
const PRUNE_CHUNKS_A_CALL: u64 = 5;

/// What [`prune`] deleted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    pub published: u64,
    pub abandoned: u64,
}

impl Pruned {
    /// The call stopped at its bound of one kind: more may be left, and the
    /// next call is due soon, not after the usual pause.
    pub fn cut_short(&self) -> bool {
        let most = PRUNE_CHUNKS_A_CALL * PRUNE_CHUNK as u64;
        self.published >= most || self.abandoned >= most
    }
}

/// The rows nothing needs any more, so that the table and every read of it
/// stay the size of what is on its way. Nothing deleted them before: every event ever sent kept its
/// row. Deleted:
/// - a row that went out ([`STATE_PUBLISHED`]) more than
///   [`KEEP_PUBLISHED_SECS`] ago (`updated_at`, when it went), whatever it
///   sent: its message's status says `sent` for good by then, and a row
///   that went out is read by nothing else (a receipt, a reaction, presence,
///   typing, a group's operation, a copy of mine: none is looked at again);
/// - a row given up ([`STATE_ABANDONED`]) more than [`KEEP_ABANDONED_SECS`]
///   ago that no message names and no setting names: a receipt, a reaction
///   or a press too late to matter, and what a message that is gone sent.
///
/// Rows queued, being sent or waiting for a try are never touched. At most
/// [`PRUNE_CHUNKS_A_CALL`] statements of each kind a call.
pub async fn prune(store: &Store, now: i64) -> Result<Pruned> {
    let published = delete_in_chunks(
        store,
        "DELETE FROM msg_outbox WHERE rowid IN (
             SELECT rowid FROM msg_outbox WHERE state = 'published' AND updated_at < ?1 LIMIT ?2)",
        now - KEEP_PUBLISHED_SECS,
    )
    .await?;
    let abandoned = delete_in_chunks(
        store,
        "DELETE FROM msg_outbox WHERE rowid IN (
             SELECT o.rowid FROM msg_outbox o
              WHERE o.state = 'abandoned' AND o.updated_at < ?1
                AND NOT EXISTS (SELECT 1 FROM msg_messages m WHERE m.outbox_local_id = o.local_id)
                AND NOT EXISTS (SELECT 1 FROM msg_messages m WHERE m.outbox_self_id = o.local_id)
                AND NOT EXISTS (SELECT 1 FROM msg_settings s WHERE substr(s.value, -length(o.local_id) - 1) = '|' || o.local_id)
              LIMIT ?2)",
        now - KEEP_ABANDONED_SECS,
    )
    .await?;
    Ok(Pruned { published, abandoned })
}

async fn delete_in_chunks(store: &Store, sql: &'static str, before: i64) -> Result<u64> {
    let mut total = 0;
    for _ in 0..PRUNE_CHUNKS_A_CALL {
        let done = sqlx::query(sql).bind(before).bind(PRUNE_CHUNK).execute(store.pool()).await.map_err(storage)?.rows_affected();
        total += done;
        if done < PRUNE_CHUNK as u64 {
            break;
        }
    }
    Ok(total)
}

async fn set_state(
    store: &Store,
    local_id: &str,
    state: &str,
    error: Option<&str>,
    next_retry_at: Option<i64>,
    bump_attempts: bool,
) -> Result<()> {
    let now = crate::now();
    let sql = if bump_attempts {
        "UPDATE msg_outbox SET state = ?, last_error = ?, next_retry_at = COALESCE(?, next_retry_at), attempts = attempts + 1, updated_at = ? WHERE local_id = ?"
    } else {
        "UPDATE msg_outbox SET state = ?, last_error = ?, next_retry_at = COALESCE(?, next_retry_at), updated_at = ? WHERE local_id = ?"
    };
    sqlx::query(sql)
        .bind(state)
        .bind(error)
        .bind(next_retry_at)
        .bind(now)
        .bind(local_id)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(())
}

#[cfg(test)]
mod prune_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_core::SubId;

    #[tokio::test]
    async fn lifecycle() {
        let s = Store::open_in_memory().await.unwrap();
        let out = Outbound::Unsubscribe { id: SubId("x".into()) };
        let now = crate::now();
        enqueue(&s, "a", &out, now, Some(now + 3600)).await.unwrap();
        enqueue(&s, "b", &out, now + 3600, None).await.unwrap();

        let d = due(&s, now, 60).await.unwrap();
        assert_eq!(d.iter().map(|r| r.local_id.as_str()).collect::<Vec<_>>(), vec!["a"], "b is not due yet");
        assert!(matches!(d[0].outbound().unwrap(), Outbound::Unsubscribe { .. }));
        assert_eq!(d[0].expires_at, Some(now + 3600));
        assert_eq!(get(&s, "b").await.unwrap().unwrap().expires_at, None);

        mark_publishing(&s, "a").await.unwrap();
        assert_eq!(get(&s, "a").await.unwrap().unwrap().attempts, 1);
        assert!(due(&s, now, 60).await.unwrap().is_empty(), "publishing rows are not due while fresh");
        assert_eq!(due(&s, now + 120, 60).await.unwrap().len(), 1, "stale publishing rows come back");

        mark_failed(&s, "a", "no relay", now + 5, false).await.unwrap();
        assert!(due(&s, now, 60).await.unwrap().is_empty());
        assert_eq!(due(&s, now + 5, 60).await.unwrap().len(), 1);
        let a = get(&s, "a").await.unwrap().unwrap();
        assert_eq!(a.last_error.as_deref(), Some("no relay"));
        assert_eq!(a.rejections, 0, "a network that is down is not a refusal");
        mark_failed(&s, "a", "blocked: no", now + 5, true).await.unwrap();
        assert_eq!(get(&s, "a").await.unwrap().unwrap().rejections, 1);

        // Given up: not due, not pending.
        mark_abandoned(&s, "a", "expired: no relay").await.unwrap();
        assert!(due(&s, now + 10_000, 60).await.unwrap().iter().all(|r| r.local_id != "a"));
        assert_eq!(count_pending(&s).await.unwrap(), 1, "b alone");

        // A retry is a new start: due now, counters reset, a fresh deadline.
        let later = now + 7200;
        retry_now(&s, "a", later, 3600).await.unwrap();
        let a = get(&s, "a").await.unwrap().unwrap();
        assert_eq!((a.state.as_str(), a.attempts, a.rejections), (STATE_QUEUED, 0, 0));
        assert_eq!((a.created_at, a.next_retry_at, a.expires_at), (later, later, Some(later + 3600)));
        retry_now(&s, "b", later, 3600).await.unwrap();
        assert_eq!(get(&s, "b").await.unwrap().unwrap().expires_at, None, "no deadline stays none");

        mark_published(&s, "a").await.unwrap();
        assert_eq!(count_pending(&s).await.unwrap(), 1);
        let pruned = prune(&s, crate::now() + KEEP_PUBLISHED_SECS + 1).await.unwrap();
        assert_eq!(pruned, Pruned { published: 1, abandoned: 0 });
        assert!(get(&s, "a").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rows_waiting_for_a_try_are_made_due() {
        let s = Store::open_in_memory().await.unwrap();
        let out = Outbound::Unsubscribe { id: SubId("x".into()) };
        let now = crate::now();
        enqueue(&s, "a", &out, now, None).await.unwrap();
        enqueue(&s, "b", &out, now, None).await.unwrap();
        mark_failed(&s, "a", "restricted: not a member of this server", now + 300, true).await.unwrap();
        mark_abandoned(&s, "b", "given up").await.unwrap();
        assert!(due(&s, now, 60).await.unwrap().is_empty());
        assert_eq!(due_now(&s, now).await.unwrap(), 1, "the failed one, not the abandoned");
        let d = due(&s, now, 60).await.unwrap();
        assert_eq!(d.iter().map(|r| r.local_id.as_str()).collect::<Vec<_>>(), vec!["a"]);
        assert_eq!(d[0].rejections, 1, "its count stays");
    }

    /// The link came back: what failed for want of it is due now, what a
    /// relay refused keeps its backoff, the rest is left as it is.
    #[tokio::test]
    async fn the_link_back_makes_due_what_no_relay_refused() {
        let s = Store::open_in_memory().await.unwrap();
        let out = Outbound::Unsubscribe { id: SubId("x".into()) };
        let now = crate::now();
        for id in ["offline", "silent", "refused", "given_up", "waiting"] {
            enqueue(&s, id, &out, now, None).await.unwrap();
        }
        let later = now + 120;
        mark_failed(&s, "offline", "transport error: no relay connected", later, false).await.unwrap();
        mark_failed(&s, "silent", "no relay accepted (2 failed)", later, false).await.unwrap();
        mark_failed(&s, "refused", &format!("{REFUSED_PREFIX}wss://r.example: blocked: no"), later, true).await.unwrap();
        mark_abandoned(&s, "given_up", "expired: offline").await.unwrap();
        mark_publishing(&s, "waiting").await.unwrap();
        assert_eq!(due_now_unrefused(&s, now).await.unwrap(), 2);
        let mut d: Vec<String> = due(&s, now, 60).await.unwrap().into_iter().map(|r| r.local_id).collect();
        d.sort();
        assert_eq!(d, vec!["offline", "silent"]);
        assert_eq!(get(&s, "refused").await.unwrap().unwrap().next_retry_at, later, "a refusal keeps its backoff");
    }
}
