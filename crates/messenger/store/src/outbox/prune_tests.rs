// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! [`prune`]: what goes and what stays, and a message sent stays sent when its row goes.

use super::*;
use crate::messages::{self, NewMessage};
use messenger_core::{MessengerConfig, SubId};

fn out() -> Outbound {
    Outbound::Unsubscribe { id: SubId("x".into()) }
}

fn mine(id: &str, local: &str) -> NewMessage {
    NewMessage {
        id: id.into(),
        chat_id: "dm:p".into(),
        wire_id: None,
        direction: messages::DIR_OUT.into(),
        status: messages::STATUS_QUEUED.into(),
        content_type: messages::CT_TEXT.into(),
        text: Some(id.into()),
        envelope_json: "{}".into(),
        sender_pubkey: "me".into(),
        reply_to_id: None,
        target_id: None,
        created_at: 1,
        is_hidden: false,
        outbox_local_id: Some(local.into()),
        media_json: None,
    }
}

/// The row was last changed `at` (unix seconds).
async fn changed_at(s: &Store, local: &str, at: i64) {
    sqlx::query("UPDATE msg_outbox SET updated_at = ? WHERE local_id = ?").bind(at).bind(local).execute(s.pool()).await.unwrap();
}

async fn left(s: &Store) -> Vec<String> {
    sqlx::query_scalar("SELECT local_id FROM msg_outbox ORDER BY local_id").fetch_all(s.pool()).await.unwrap()
}

/// Out a day ago goes, out lately stays; given up a week ago goes when
/// nothing names it, stays when a message, my own copy of one or a
/// setting does, and stays while young; what is on its way stays however
/// old.
#[tokio::test]
async fn prune_takes_what_nothing_needs_and_nothing_on_its_way() {
    let s = Store::open_in_memory().await.unwrap();
    let now = 10_000_000;
    let old_out = now - KEEP_PUBLISHED_SECS - 1;
    let old_given_up = now - KEEP_ABANDONED_SECS - 1;
    for id in [
        "out_old", "out_young", "gone_old", "gone_young", "gone_named", "gone_own", "gone_set", "queued_old", "failed_old",
        "publishing_old",
    ] {
        enqueue(&s, id, &out(), 0, None).await.unwrap();
    }
    mark_published(&s, "out_old").await.unwrap();
    changed_at(&s, "out_old", old_out).await;
    mark_published(&s, "out_young").await.unwrap();
    changed_at(&s, "out_young", now - KEEP_PUBLISHED_SECS + 60).await;
    for id in ["gone_old", "gone_named", "gone_own", "gone_set"] {
        mark_abandoned(&s, id, "expired: offline").await.unwrap();
        changed_at(&s, id, old_given_up).await;
    }
    mark_abandoned(&s, "gone_young", "refused").await.unwrap();
    changed_at(&s, "gone_young", now - KEEP_ABANDONED_SECS + 60).await;
    // A message shown as not sent names its row; my own copy of another
    // names its own; the post-quantum record's copy is named by a setting.
    messages::insert(&s, &mine("failed", "gone_named")).await.unwrap();
    messages::set_status(&s, "failed", messages::STATUS_FAILED, Some("expired: offline")).await.unwrap();
    messages::insert(&s, &mine("other", "out_old")).await.unwrap();
    messages::set_outbox_self_id(&s, "other", "gone_own").await.unwrap();
    crate::settings::set(&s, "pq.published@srv", "fingerprint|gone_set").await.unwrap();
    // Whatever is on its way stays, however old.
    mark_failed(&s, "failed_old", "no relay", 0, false).await.unwrap();
    mark_publishing(&s, "publishing_old").await.unwrap();
    for id in ["queued_old", "failed_old", "publishing_old"] {
        changed_at(&s, id, 0).await;
    }

    assert_eq!(prune(&s, now).await.unwrap(), Pruned { published: 1, abandoned: 1 });
    assert_eq!(
        left(&s).await,
        ["failed_old", "gone_named", "gone_own", "gone_set", "gone_young", "out_young", "publishing_old", "queued_old"]
    );
    assert_eq!(prune(&s, now).await.unwrap(), Pruned::default(), "nothing more");
    // The message «failed» can be tried again: its row is there.
    retry_now(&s, "gone_named", now, 3600).await.unwrap();
    assert_eq!(get(&s, "gone_named").await.unwrap().unwrap().state, STATE_QUEUED);
    // Named no more: the setting moved on, the message went.
    crate::settings::set(&s, "pq.published@srv", "fingerprint|another").await.unwrap();
    messages::delete(&s, "other").await.unwrap();
    assert_eq!(prune(&s, now).await.unwrap(), Pruned { published: 0, abandoned: 2 });
    assert!(get(&s, "gone_set").await.unwrap().is_none() && get(&s, "gone_own").await.unwrap().is_none());
}

/// A backlog of every event ever sent goes in several short writes, all
/// of it.
#[tokio::test]
async fn a_long_backlog_goes_whole_in_chunks() {
    let s = Store::open_in_memory().await.unwrap();
    let n = PRUNE_CHUNK * 2 + 345;
    sqlx::query(
        "WITH RECURSIVE c(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM c WHERE i + 1 < ?)
         INSERT INTO msg_outbox (local_id, outbound_json, state, attempts, next_retry_at, created_at, updated_at)
         SELECT 'o' || i, '{}', CASE WHEN i % 3 = 0 THEN 'abandoned' ELSE 'published' END, 1, 0, 0, 0 FROM c",
    )
    .bind(n)
    .execute(s.pool())
    .await
    .unwrap();
    enqueue(&s, "waiting", &out(), 0, None).await.unwrap();
    let pruned = prune(&s, KEEP_ABANDONED_SECS + 10).await.unwrap();
    assert_eq!(pruned.published + pruned.abandoned, n as u64);
    assert!(!pruned.cut_short());
    assert_eq!(left(&s).await, ["waiting"]);
}

/// A backlog longer than one call takes goes over several calls: each
/// stops at its bound and says so, the last says it is done.
#[tokio::test]
async fn a_backlog_longer_than_a_call_takes_several() {
    let s = Store::open_in_memory().await.unwrap();
    let a_call = PRUNE_CHUNKS_A_CALL as i64 * PRUNE_CHUNK;
    let n = a_call * 2 + 7;
    sqlx::query(
        "WITH RECURSIVE c(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM c WHERE i + 1 < ?)
         INSERT INTO msg_outbox (local_id, outbound_json, state, attempts, next_retry_at, created_at, updated_at)
         SELECT 'o' || i, '{}', 'published', 1, 0, 0, 0 FROM c",
    )
    .bind(n)
    .execute(s.pool())
    .await
    .unwrap();
    enqueue(&s, "waiting", &out(), 0, None).await.unwrap();
    let now = KEEP_PUBLISHED_SECS + 10;
    for _ in 0..2 {
        let pruned = prune(&s, now).await.unwrap();
        assert_eq!(pruned.published, a_call as u64);
        assert!(pruned.cut_short());
    }
    let last = prune(&s, now).await.unwrap();
    assert_eq!((last.published, last.cut_short()), (7, false));
    assert_eq!(left(&s).await, ["waiting"]);
}

/// A message that went out stays «sent» when its row goes: after the next
/// status sync, after a restart, and after a late word of the relay
/// (`mark_published` of a row that is gone) and a sync after it.
#[tokio::test]
async fn a_message_sent_stays_sent_when_its_row_goes() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = MessengerConfig::new(dir.path().join("msg"));
    let s = Store::open(&cfg).await.unwrap();
    enqueue(&s, "row", &out(), 0, Some(3600)).await.unwrap();
    messages::insert(&s, &mine("m", "row")).await.unwrap();
    mark_publishing(&s, "row").await.unwrap();
    mark_published(&s, "row").await.unwrap();
    assert_eq!(messages::sync_outbox_status(&s).await.unwrap(), (vec!["m".to_string()], vec![]));
    let status = async |s: &Store| messages::get(s, "m").await.unwrap().unwrap().status;
    assert_eq!(status(&s).await, messages::STATUS_SENT);

    let later = crate::now() + KEEP_PUBLISHED_SECS + 1;
    assert_eq!(prune(&s, later).await.unwrap(), Pruned { published: 1, abandoned: 0 });
    assert!(get(&s, "row").await.unwrap().is_none());
    assert_eq!(messages::sync_outbox_status(&s).await.unwrap(), (vec![], vec![]));
    assert_eq!(status(&s).await, messages::STATUS_SENT);

    s.close().await;
    let s = Store::open(&cfg).await.unwrap();
    assert_eq!(messages::sync_outbox_status(&s).await.unwrap(), (vec![], vec![]));
    assert_eq!(status(&s).await, messages::STATUS_SENT, "after a restart");

    // A late answer of a relay for the row that went: nothing to write.
    mark_published(&s, "row").await.unwrap();
    mark_failed(&s, "row", "late", 0, false).await.unwrap();
    assert!(get(&s, "row").await.unwrap().is_none());
    assert_eq!(messages::sync_outbox_status(&s).await.unwrap(), (vec![], vec![]));
    assert_eq!(status(&s).await, messages::STATUS_SENT, "after a late word");
    assert_eq!(count_pending(&s).await.unwrap(), 0);
}
