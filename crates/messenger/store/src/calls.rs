// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! `msg_calls`: the record of every call, one row by its id (migration
//! 020). The invitation, the answer and the end of a call all name the id,
//! from whichever device they come, so they meet in one row. The chat
//! shows a system row of `msg_messages` beside it (`messages::set_system`).

use crate::{storage, Store};
use messenger_core::Result;

pub const DIR_IN: &str = "in";
pub const DIR_OUT: &str = "out";

pub const MEDIA_AUDIO: &str = "audio";
pub const MEDIA_VIDEO: &str = "video";

/// Nobody took the call.
pub const OUTCOME_MISSED: &str = "missed";
pub const OUTCOME_DECLINED: &str = "declined";
pub const OUTCOME_BUSY: &str = "busy";
/// It was talked, and ended.
pub const OUTCOME_ENDED: &str = "ended";
/// No connection came, or it was lost and not restored.
pub const OUTCOME_FAILED: &str = "failed";

#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CallRow {
    pub call_id: String,
    pub chat_id: String,
    pub peer: String,
    pub direction: String,
    pub media: String,
    pub started_at: i64,
    pub answered_at: Option<i64>,
    pub ended_at: Option<i64>,
    /// `None` while the call is under way.
    pub outcome: Option<String>,
    pub via_relay: bool,
}

impl CallRow {
    /// How long it was talked, when it was.
    pub fn duration_secs(&self) -> Option<i64> {
        match (self.answered_at, self.ended_at) {
            (Some(a), Some(e)) if e >= a => Some(e - a),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct NewCall {
    pub call_id: String,
    pub chat_id: String,
    pub peer: String,
    pub direction: String,
    pub media: String,
    pub started_at: i64,
}

const COLS: &str = "call_id, chat_id, peer, direction, media, started_at, answered_at, ended_at, outcome, via_relay";

/// Insert; `false` when the call is already on record (a copy of its
/// invitation from another device).
pub async fn insert(store: &Store, c: &NewCall) -> Result<bool> {
    let res = sqlx::query(
        "INSERT OR IGNORE INTO msg_calls (call_id, chat_id, peer, direction, media, started_at, answered_at, ended_at, outcome, via_relay)
         VALUES (?, ?, ?, ?, ?, ?, NULL, NULL, NULL, 0)",
    )
    .bind(&c.call_id)
    .bind(&c.chat_id)
    .bind(&c.peer)
    .bind(&c.direction)
    .bind(&c.media)
    .bind(c.started_at)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(res.rows_affected() == 1)
}

pub async fn get(store: &Store, call_id: &str) -> Result<Option<CallRow>> {
    sqlx::query_as::<_, CallRow>(sqlx::AssertSqlSafe(format!("SELECT {COLS} FROM msg_calls WHERE call_id = ?")))
        .bind(call_id)
        .fetch_optional(store.pool())
        .await
        .map_err(storage)
}

/// The calls of a chat, newest first, at most `limit`.
pub async fn list(store: &Store, chat_id: &str, limit: i64) -> Result<Vec<CallRow>> {
    sqlx::query_as::<_, CallRow>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM msg_calls WHERE chat_id = ? ORDER BY started_at DESC, call_id DESC LIMIT ?"
    )))
    .bind(chat_id)
    .bind(limit)
    .fetch_all(store.pool())
    .await
    .map_err(storage)
}

/// The call was taken at `at`. Only the first word of it counts.
pub async fn set_answered(store: &Store, call_id: &str, at: i64) -> Result<()> {
    sqlx::query("UPDATE msg_calls SET answered_at = ? WHERE call_id = ? AND answered_at IS NULL")
        .bind(at)
        .bind(call_id)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(())
}

pub async fn set_via_relay(store: &Store, call_id: &str, via_relay: bool) -> Result<()> {
    sqlx::query("UPDATE msg_calls SET via_relay = ? WHERE call_id = ?")
        .bind(via_relay)
        .bind(call_id)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(())
}

/// The call is over with `outcome`. The first end holds: a copy from
/// another device that comes later changes nothing.
pub async fn finish(store: &Store, call_id: &str, outcome: &str, ended_at: i64) -> Result<bool> {
    let res = sqlx::query("UPDATE msg_calls SET outcome = ?, ended_at = ? WHERE call_id = ? AND outcome IS NULL")
        .bind(outcome)
        .bind(ended_at)
        .bind(call_id)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(res.rows_affected() == 1)
}

/// Another word of the end, whatever was written: a device that never
/// rang wrote "missed", and the device that took the call says otherwise.
pub async fn set_outcome(store: &Store, call_id: &str, outcome: &str, ended_at: i64) -> Result<()> {
    sqlx::query("UPDATE msg_calls SET outcome = ?, ended_at = ? WHERE call_id = ?")
        .bind(outcome)
        .bind(ended_at)
        .bind(call_id)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(())
}

// ─── Group calls (migration 021) ───────────────────────────────────────────

/// A call between two people (the default of every row).
pub const KIND_DM: &str = "dm";
/// A call of a group, on an SFU room.
pub const KIND_GROUP: &str = "group";

/// What a row says of a group call beyond [`CallRow`].
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct GroupCallInfo {
    pub kind: String,
    /// Who made the room, hex.
    pub started_by: Option<String>,
    /// How many people were seen in the room, me included.
    pub participants: i64,
}

/// Insert the record of a group call: `chat_id` the group's chat, `peer`
/// the group id, `direction` `out` when `started_by` is me. `false` when
/// it is on record already (the start came again, or by another device).
pub async fn insert_group(store: &Store, c: &NewCall, started_by: &str) -> Result<bool> {
    let res = sqlx::query(
        "INSERT OR IGNORE INTO msg_calls (call_id, chat_id, peer, direction, media, started_at, answered_at, ended_at, outcome, via_relay, kind, started_by, participants)
         VALUES (?, ?, ?, ?, ?, ?, NULL, NULL, NULL, 1, ?, ?, 0)",
    )
    .bind(&c.call_id)
    .bind(&c.chat_id)
    .bind(&c.peer)
    .bind(&c.direction)
    .bind(&c.media)
    .bind(c.started_at)
    .bind(KIND_GROUP)
    .bind(started_by)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(res.rows_affected() == 1)
}

pub async fn group_info(store: &Store, call_id: &str) -> Result<Option<GroupCallInfo>> {
    sqlx::query_as::<_, GroupCallInfo>("SELECT kind, started_by, participants FROM msg_calls WHERE call_id = ?")
        .bind(call_id)
        .fetch_optional(store.pool())
        .await
        .map_err(storage)
}

/// The count of people seen in the room only ever grows.
pub async fn set_participants(store: &Store, call_id: &str, participants: i64) -> Result<()> {
    sqlx::query("UPDATE msg_calls SET participants = ? WHERE call_id = ? AND participants < ?")
        .bind(participants)
        .bind(call_id)
        .bind(participants)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(())
}

/// The group calls of a chat that have no end on record yet, oldest first.
pub async fn open_group_calls(store: &Store, chat_id: &str) -> Result<Vec<CallRow>> {
    sqlx::query_as::<_, CallRow>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM msg_calls WHERE chat_id = ? AND kind = ? AND outcome IS NULL ORDER BY started_at ASC"
    )))
    .bind(chat_id)
    .bind(KIND_GROUP)
    .fetch_all(store.pool())
    .await
    .map_err(storage)
}

/// The group calls that have no end on record although their room has
/// expired on the node by now (started before `started_before`): a call
/// whose `call.end` never came while this device was off, oldest first.
pub async fn stale_group_calls(store: &Store, started_before: i64) -> Result<Vec<CallRow>> {
    sqlx::query_as::<_, CallRow>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM msg_calls WHERE kind = ? AND outcome IS NULL AND started_at < ? ORDER BY started_at ASC"
    )))
    .bind(KIND_GROUP)
    .bind(started_before)
    .fetch_all(store.pool())
    .await
    .map_err(storage)
}

/// Forget a call that never was (the losing half of a glare).
pub async fn delete(store: &Store, call_id: &str) -> Result<()> {
    sqlx::query("DELETE FROM msg_calls WHERE call_id = ?").bind(call_id).execute(store.pool()).await.map_err(storage)?;
    Ok(())
}

// ─── The journal (migration 032) ───────────────────────────────────────────

/// When the journal was last looked at: a missed call after it is new.
pub const KEY_SEEN_AT: &str = "calls_seen_at";

/// A call of the journal: the record and what a group call adds to it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct LogRow {
    #[sqlx(flatten)]
    pub call: CallRow,
    #[sqlx(flatten)]
    pub group: GroupCallInfo,
}

/// The calls that are over and not taken out of the journal, of every
/// chat, newest first, strictly older than `before` (a `started_at`), at
/// most `limit`. A call under way is not in it yet.
pub async fn history(store: &Store, before: Option<i64>, limit: i64) -> Result<Vec<LogRow>> {
    sqlx::query_as::<_, LogRow>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS}, kind, started_by, participants FROM msg_calls
         WHERE hidden_at IS NULL AND outcome IS NOT NULL AND (? IS NULL OR started_at < ?)
         ORDER BY started_at DESC, call_id DESC LIMIT ?"
    )))
    .bind(before)
    .bind(before)
    .bind(limit)
    .fetch_all(store.pool())
    .await
    .map_err(storage)
}

/// Take calls out of the journal; a call under way stays. Their rows and
/// their lines in the chats stay.
pub async fn hide(store: &Store, call_ids: &[String], at: i64) -> Result<u64> {
    let mut hidden = 0;
    for id in call_ids {
        let res = sqlx::query("UPDATE msg_calls SET hidden_at = ? WHERE call_id = ? AND outcome IS NOT NULL AND hidden_at IS NULL")
            .bind(at)
            .bind(id)
            .execute(store.pool())
            .await
            .map_err(storage)?;
        hidden += res.rows_affected();
    }
    Ok(hidden)
}

/// Take every call that is over out of the journal.
pub async fn hide_all(store: &Store, at: i64) -> Result<u64> {
    let res = sqlx::query("UPDATE msg_calls SET hidden_at = ? WHERE outcome IS NOT NULL AND hidden_at IS NULL")
        .bind(at)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(res.rows_affected())
}

/// The calls between two that rang here and nobody took (missed, or
/// busy with another), started after `since`, still in the journal: the
/// count on the section «Звонки».
pub async fn missed_since(store: &Store, since: i64) -> Result<i64> {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM msg_calls
         WHERE kind = ? AND direction = ? AND outcome IN (?, ?) AND hidden_at IS NULL AND started_at > ?",
    )
    .bind(KIND_DM)
    .bind(DIR_IN)
    .bind(OUTCOME_MISSED)
    .bind(OUTCOME_BUSY)
    .bind(since)
    .fetch_one(store.pool())
    .await
    .map_err(storage)
}

/// The newest start on record, for the mark «looked at»: a peer's clock
/// ahead of mine must not leave its call new after the journal was seen.
pub async fn latest_start(store: &Store) -> Result<Option<i64>> {
    sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(started_at) FROM msg_calls")
        .fetch_one(store.pool())
        .await
        .map_err(storage)
}

// ─── The same journal on every device of mine (migration 042) ──────────────

/// Every call that ended at or before this time (unix seconds) is out of
/// the journal: the journal was cleared here or on another device of
/// mine, and a call this device learns of later stays out too.
pub const KEY_CLEARED_AT: &str = "calls_cleared_at";
/// A word of a call whose record never came is forgotten after this long.
pub const EARLY_KEPT_SECS: i64 = 7 * 86_400;

/// What came of a call before its record did (`msg_call_early`).
#[derive(Clone, Debug, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct EarlyRow {
    pub answered_at: Option<i64>,
    pub outcome: Option<String>,
    pub ended_at: Option<i64>,
    pub hidden_at: Option<i64>,
}

impl EarlyRow {
    /// Whether the call is over, or taken on another device of mine: its
    /// invitation then makes a record and rings for nothing.
    pub fn settled(&self) -> bool {
        self.answered_at.is_some() || self.outcome.is_some()
    }
}

/// The entry of the call, made when its first word comes; words of calls
/// whose record never came go with it after `EARLY_KEPT_SECS`.
async fn early_entry(store: &Store, call_id: &str, now: i64) -> Result<()> {
    sqlx::query("DELETE FROM msg_call_early WHERE noted_at < ?")
        .bind(now - EARLY_KEPT_SECS)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    sqlx::query("INSERT OR IGNORE INTO msg_call_early (call_id, noted_at) VALUES (?, ?)")
        .bind(call_id)
        .bind(now)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(())
}

pub async fn early_get(store: &Store, call_id: &str) -> Result<Option<EarlyRow>> {
    sqlx::query_as::<_, EarlyRow>("SELECT answered_at, outcome, ended_at, hidden_at FROM msg_call_early WHERE call_id = ?")
        .bind(call_id)
        .fetch_optional(store.pool())
        .await
        .map_err(storage)
}

/// The words kept for the call, gone from here: the record takes them.
pub async fn early_take(store: &Store, call_id: &str) -> Result<Option<EarlyRow>> {
    let row = early_get(store, call_id).await?;
    if row.is_some() {
        early_forget(store, call_id).await?;
    }
    Ok(row)
}

pub async fn early_forget(store: &Store, call_id: &str) -> Result<()> {
    sqlx::query("DELETE FROM msg_call_early WHERE call_id = ?").bind(call_id).execute(store.pool()).await.map_err(storage)?;
    Ok(())
}

/// The call was taken at `at`, before its record: the earliest answer
/// counts, and an end that came first and read it as missed was of a
/// call taken.
pub async fn early_answered(store: &Store, call_id: &str, at: i64, now: i64) -> Result<()> {
    early_entry(store, call_id, now).await?;
    sqlx::query(
        "UPDATE msg_call_early SET answered_at = MIN(COALESCE(answered_at, ?), ?),
         outcome = CASE WHEN outcome = ? THEN ? ELSE outcome END WHERE call_id = ?",
    )
    .bind(at)
    .bind(at)
    .bind(OUTCOME_MISSED)
    .bind(OUTCOME_ENDED)
    .bind(call_id)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(())
}

/// The call is over, before its record. The first end holds, as on the
/// record.
pub async fn early_ended(store: &Store, call_id: &str, outcome: &str, at: i64, now: i64) -> Result<()> {
    early_entry(store, call_id, now).await?;
    sqlx::query(
        "UPDATE msg_call_early SET ended_at = ?,
         outcome = CASE WHEN ? = ? AND answered_at IS NOT NULL THEN ? ELSE ? END
         WHERE call_id = ? AND outcome IS NULL",
    )
    .bind(at)
    .bind(outcome)
    .bind(OUTCOME_MISSED)
    .bind(OUTCOME_ENDED)
    .bind(outcome)
    .bind(call_id)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(())
}

/// The call was taken out of the journal on another device of mine before
/// its record came here.
pub async fn early_hidden(store: &Store, call_id: &str, at: i64, now: i64) -> Result<()> {
    early_entry(store, call_id, now).await?;
    sqlx::query("UPDATE msg_call_early SET hidden_at = COALESCE(hidden_at, ?) WHERE call_id = ?")
        .bind(at)
        .bind(call_id)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(())
}

/// The call was taken at `at`: an earlier answer than the one on record
/// replaces it (another device of mine heard it first). `true` when it did.
pub async fn set_answered_min(store: &Store, call_id: &str, at: i64) -> Result<bool> {
    let res = sqlx::query("UPDATE msg_calls SET answered_at = ? WHERE call_id = ? AND (answered_at IS NULL OR answered_at > ?)")
        .bind(at)
        .bind(call_id)
        .bind(at)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(res.rows_affected() == 1)
}

/// Take out of the journal every call that ended at or before `before`,
/// and keep the mark for calls that come later (`KEY_CLEARED_AT`).
pub async fn hide_ended_before(store: &Store, before: i64, at: i64) -> Result<u64> {
    if cleared_at(store).await? < before {
        crate::settings::set(store, KEY_CLEARED_AT, &before.to_string()).await?;
    }
    let res = sqlx::query(
        "UPDATE msg_calls SET hidden_at = ? WHERE outcome IS NOT NULL AND hidden_at IS NULL AND COALESCE(ended_at, started_at) <= ?",
    )
    .bind(at)
    .bind(before)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(res.rows_affected())
}

/// When the journal was last cleared on any device of mine; 0 for never.
pub async fn cleared_at(store: &Store) -> Result<i64> {
    Ok(crate::settings::get(store, KEY_CLEARED_AT).await?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// The call, once over, out of the journal when it ended before the
/// journal was cleared. `true` when it went.
pub async fn hide_if_cleared(store: &Store, call_id: &str, at: i64) -> Result<bool> {
    let res = sqlx::query(
        "UPDATE msg_calls SET hidden_at = ? WHERE call_id = ? AND outcome IS NOT NULL AND hidden_at IS NULL AND COALESCE(ended_at, started_at) <= ?",
    )
    .bind(at)
    .bind(call_id)
    .bind(cleared_at(store).await?)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(res.rows_affected() == 1)
}

/// Whether the call is out of the journal.
pub async fn is_hidden(store: &Store, call_id: &str) -> Result<bool> {
    Ok(sqlx::query_scalar::<_, Option<i64>>("SELECT hidden_at FROM msg_calls WHERE call_id = ?")
        .bind(call_id)
        .fetch_optional(store.pool())
        .await
        .map_err(storage)?
        .flatten()
        .is_some())
}

/// Take the call out of the journal, also while it is under way (another
/// device of mine hid it once it was over there). `true` when it went.
pub async fn hide_one(store: &Store, call_id: &str, at: i64) -> Result<bool> {
    let res = sqlx::query("UPDATE msg_calls SET hidden_at = ? WHERE call_id = ? AND hidden_at IS NULL")
        .bind(at)
        .bind(call_id)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(res.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_words_before_the_record_are_kept_and_go_after_a_week() {
        let store = Store::open_in_memory().await.unwrap();
        assert_eq!(early_get(&store, "c1").await.unwrap(), None);
        early_ended(&store, "c1", OUTCOME_MISSED, 150, 1000).await.unwrap();
        early_ended(&store, "c1", OUTCOME_FAILED, 160, 1000).await.unwrap();
        let row = early_get(&store, "c1").await.unwrap().unwrap();
        assert_eq!((row.outcome.as_deref(), row.ended_at), (Some(OUTCOME_MISSED), Some(150)), "the first end holds");
        assert!(row.settled());
        early_answered(&store, "c1", 120, 1000).await.unwrap();
        early_answered(&store, "c1", 110, 1000).await.unwrap();
        early_answered(&store, "c1", 130, 1000).await.unwrap();
        let row = early_get(&store, "c1").await.unwrap().unwrap();
        assert_eq!((row.answered_at, row.outcome.as_deref()), (Some(110), Some(OUTCOME_ENDED)), "taken, so not missed; the first answer");

        // An answer first, then an end that reads it as missed.
        early_answered(&store, "c2", 200, 1000).await.unwrap();
        early_ended(&store, "c2", OUTCOME_MISSED, 260, 1000).await.unwrap();
        assert_eq!(early_get(&store, "c2").await.unwrap().unwrap().outcome.as_deref(), Some(OUTCOME_ENDED));

        early_hidden(&store, "c3", 300, 1000).await.unwrap();
        let row = early_get(&store, "c3").await.unwrap().unwrap();
        assert_eq!(row.hidden_at, Some(300));
        assert!(!row.settled());

        assert!(early_take(&store, "c1").await.unwrap().is_some());
        assert_eq!(early_get(&store, "c1").await.unwrap(), None, "taken by the record");
        early_hidden(&store, "c4", 400, 1000 + EARLY_KEPT_SECS + 1).await.unwrap();
        assert_eq!(early_get(&store, "c2").await.unwrap(), None, "a week on, the record never came");
        assert!(early_get(&store, "c4").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_clearing_holds_for_calls_that_come_later() {
        let store = Store::open_in_memory().await.unwrap();
        let call = |id: &str, at: i64| NewCall {
            call_id: id.into(),
            chat_id: "dm:aa".into(),
            peer: "aa".into(),
            direction: DIR_IN.into(),
            media: MEDIA_AUDIO.into(),
            started_at: at,
        };
        insert(&store, &call("a", 100)).await.unwrap();
        insert(&store, &call("live", 150)).await.unwrap();
        finish(&store, "a", OUTCOME_ENDED, 120).await.unwrap();
        assert!(set_answered_min(&store, "a", 105).await.unwrap());
        assert!(!set_answered_min(&store, "a", 108).await.unwrap());
        assert!(set_answered_min(&store, "a", 101).await.unwrap());
        assert_eq!(get(&store, "a").await.unwrap().unwrap().answered_at, Some(101));

        assert_eq!(cleared_at(&store).await.unwrap(), 0);
        assert_eq!(hide_ended_before(&store, 200, 500).await.unwrap(), 1, "a call under way stays");
        assert_eq!(hide_ended_before(&store, 150, 600).await.unwrap(), 0);
        assert_eq!(cleared_at(&store).await.unwrap(), 200, "the mark only moves on");
        assert!(is_hidden(&store, "a").await.unwrap());
        assert!(!is_hidden(&store, "live").await.unwrap());

        // A call that ended before the clearing, learned of later.
        insert(&store, &call("late", 170)).await.unwrap();
        assert!(!hide_if_cleared(&store, "late", 700).await.unwrap(), "under way");
        finish(&store, "late", OUTCOME_MISSED, 190).await.unwrap();
        assert!(hide_if_cleared(&store, "late", 700).await.unwrap());
        finish(&store, "live", OUTCOME_ENDED, 250).await.unwrap();
        assert!(!hide_if_cleared(&store, "live", 700).await.unwrap(), "ended after it");
        assert!(hide_one(&store, "live", 800).await.unwrap());
        assert!(!hide_one(&store, "live", 900).await.unwrap());
        assert!(history(&store, None, 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_call_is_recorded_once_and_ends_once() {
        let store = Store::open_in_memory().await.unwrap();
        let new = NewCall {
            call_id: "c1".into(),
            chat_id: "dm:aa".into(),
            peer: "aa".into(),
            direction: DIR_OUT.into(),
            media: MEDIA_AUDIO.into(),
            started_at: 100,
        };
        assert!(insert(&store, &new).await.unwrap());
        assert!(!insert(&store, &new).await.unwrap(), "a copy changes nothing");
        let row = get(&store, "c1").await.unwrap().unwrap();
        assert_eq!(row.outcome, None);
        assert_eq!(row.duration_secs(), None);
        assert!(!row.via_relay);

        set_answered(&store, "c1", 105).await.unwrap();
        set_answered(&store, "c1", 110).await.unwrap();
        set_via_relay(&store, "c1", true).await.unwrap();
        assert!(finish(&store, "c1", OUTCOME_ENDED, 165).await.unwrap());
        assert!(!finish(&store, "c1", OUTCOME_FAILED, 170).await.unwrap(), "the first end holds");
        let row = get(&store, "c1").await.unwrap().unwrap();
        assert_eq!(row.answered_at, Some(105));
        assert_eq!(row.outcome.as_deref(), Some(OUTCOME_ENDED));
        assert_eq!(row.duration_secs(), Some(60));
        assert!(row.via_relay);
        set_outcome(&store, "c1", OUTCOME_FAILED, 180).await.unwrap();
        assert_eq!(get(&store, "c1").await.unwrap().unwrap().outcome.as_deref(), Some(OUTCOME_FAILED), "a later word overrides");

        insert(&store, &NewCall { call_id: "c2".into(), started_at: 200, ..new.clone() }).await.unwrap();
        let ids: Vec<String> = list(&store, "dm:aa", 10).await.unwrap().into_iter().map(|r| r.call_id).collect();
        assert_eq!(ids, vec!["c2", "c1"]);
        delete(&store, "c2").await.unwrap();
        assert!(get(&store, "c2").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_group_call_is_a_row_of_its_own_kind() {
        let store = Store::open_in_memory().await.unwrap();
        let new = NewCall {
            call_id: "g1".into(),
            chat_id: "group:aa".into(),
            peer: "aa".into(),
            direction: DIR_IN.into(),
            media: MEDIA_AUDIO.into(),
            started_at: 100,
        };
        assert!(insert_group(&store, &new, "bb").await.unwrap());
        assert!(!insert_group(&store, &new, "cc").await.unwrap(), "the first start holds");
        let info = group_info(&store, "g1").await.unwrap().unwrap();
        assert_eq!(info, GroupCallInfo { kind: KIND_GROUP.into(), started_by: Some("bb".into()), participants: 0 });
        assert_eq!(group_info(&store, "nope").await.unwrap(), None);
        set_participants(&store, "g1", 3).await.unwrap();
        set_participants(&store, "g1", 2).await.unwrap();
        assert_eq!(group_info(&store, "g1").await.unwrap().unwrap().participants, 3, "the count only grows");
        assert_eq!(open_group_calls(&store, "group:aa").await.unwrap().len(), 1);
        assert_eq!(stale_group_calls(&store, 100).await.unwrap().len(), 0, "started at 100 is not before 100");
        assert_eq!(stale_group_calls(&store, 101).await.unwrap().len(), 1);
        assert!(finish(&store, "g1", OUTCOME_ENDED, 300).await.unwrap());
        assert!(open_group_calls(&store, "group:aa").await.unwrap().is_empty());
        assert!(stale_group_calls(&store, 101).await.unwrap().is_empty());

        // A call between two is of the kind `dm`, by the default of the column.
        insert(&store, &NewCall { call_id: "c1".into(), chat_id: "dm:aa".into(), ..new }).await.unwrap();
        assert_eq!(group_info(&store, "c1").await.unwrap().unwrap().kind, KIND_DM);
        assert!(open_group_calls(&store, "dm:aa").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_journal_lists_finished_calls_of_every_chat() {
        let store = Store::open_in_memory().await.unwrap();
        let call = |id: &str, chat: &str, dir: &str, at: i64| NewCall {
            call_id: id.into(),
            chat_id: chat.into(),
            peer: chat.trim_start_matches("dm:").trim_start_matches("group:").into(),
            direction: dir.into(),
            media: MEDIA_AUDIO.into(),
            started_at: at,
        };
        insert(&store, &call("a", "dm:aa", DIR_IN, 100)).await.unwrap();
        insert(&store, &call("b", "dm:bb", DIR_OUT, 200)).await.unwrap();
        insert_group(&store, &call("g", "group:gg", DIR_IN, 300), "cc").await.unwrap();
        insert(&store, &call("live", "dm:aa", DIR_IN, 400)).await.unwrap();
        finish(&store, "a", OUTCOME_MISSED, 145).await.unwrap();
        finish(&store, "b", OUTCOME_ENDED, 260).await.unwrap();
        finish(&store, "g", OUTCOME_ENDED, 360).await.unwrap();

        let ids = |rows: Vec<LogRow>| rows.into_iter().map(|r| r.call.call_id).collect::<Vec<_>>();
        assert_eq!(ids(history(&store, None, 10).await.unwrap()), vec!["g", "b", "a"], "a call under way is not in it");
        assert_eq!(ids(history(&store, Some(300), 10).await.unwrap()), vec!["b", "a"], "pages go back strictly before");
        assert_eq!(ids(history(&store, None, 1).await.unwrap()), vec!["g"]);
        let g = history(&store, None, 1).await.unwrap().remove(0);
        assert_eq!(g.group, GroupCallInfo { kind: KIND_GROUP.into(), started_by: Some("cc".into()), participants: 0 });

        assert_eq!(missed_since(&store, 0).await.unwrap(), 1, "only the missed call between two");
        assert_eq!(missed_since(&store, 100).await.unwrap(), 0, "seen after it");
        assert_eq!(latest_start(&store).await.unwrap(), Some(400));

        assert_eq!(hide(&store, &["a".into(), "live".into()], 500).await.unwrap(), 1, "a call under way stays");
        assert_eq!(ids(history(&store, None, 10).await.unwrap()), vec!["g", "b"]);
        assert_eq!(missed_since(&store, 0).await.unwrap(), 0, "a hidden call is no longer new");
        assert!(get(&store, "a").await.unwrap().is_some(), "its row stays");
        finish(&store, "live", OUTCOME_ENDED, 450).await.unwrap();
        assert_eq!(hide_all(&store, 600).await.unwrap(), 3);
        assert!(history(&store, None, 10).await.unwrap().is_empty());
    }
}
