// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! `sync_outbox_status` read from the waiting messages (migration 059):
//! the same statuses as the join
//! through every published row of the outbox it replaced, and a cost that
//! does not grow with the history.

use super::*;
use crate::outbox;
use messenger_core::{Outbound, SubId};

/// The statement before wave 6, word for word: the reference the new one
/// is held to. Kept here only.
async fn old_sync(store: &Store) -> Result<(Vec<String>, Vec<String>)> {
    let sent = sqlx::query_scalar::<_, String>(
        "SELECT m.id FROM msg_messages m JOIN msg_outbox o ON o.local_id = m.outbox_local_id
         WHERE m.status IN ('queued', 'failed') AND o.state = 'published'",
    )
    .fetch_all(store.pool())
    .await
    .map_err(storage)?;
    for id in &sent {
        set_status(store, id, STATUS_SENT, None).await?;
    }
    let failed = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT m.id, o.last_error FROM msg_messages m JOIN msg_outbox o ON o.local_id = m.outbox_local_id
         WHERE m.status = 'queued' AND o.state = 'abandoned'",
    )
    .fetch_all(store.pool())
    .await
    .map_err(storage)?;
    let mut failed_ids = Vec::with_capacity(failed.len());
    for (id, err) in failed {
        set_status(store, &id, STATUS_FAILED, err.as_deref()).await?;
        failed_ids.push(id);
    }
    Ok((sent, failed_ids))
}

/// xorshift64: the same store on both sides, run after run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len())]
    }
}

/// One change, done the same way to both stores.
#[derive(Clone, Debug)]
enum Op {
    Row { local: String, state: &'static str, error: Option<String> },
    State { local: String, state: &'static str, error: Option<String> },
    Message { id: String, status: String, content_type: &'static str, hidden: bool, local: Option<String>, own: Option<String> },
    Status { id: String, status: String, reason: Option<String> },
    Attach { id: String, local: Option<String> },
    Retry { local: String },
}

const STATES: [&str; 5] = ["queued", "publishing", "failed", "published", "abandoned"];
const STATUSES: [&str; 6] = ["queued", "queued", "failed", "sent", "received", "uploading"];
/// What a row of the outbox may track: a message, an edit, a deletion and
/// a reaction of mine (each a hidden row naming another message).
const KINDS: [(&str, bool); 4] = [("text", false), ("edit", true), ("delete", true), ("reaction", true)];

async fn apply(store: &Store, op: &Op) {
    let out = Outbound::Unsubscribe { id: SubId("x".into()) };
    match op {
        Op::Row { local, state, error } => {
            outbox::enqueue(store, local, &out, 0, Some(3600)).await.unwrap();
            set_state(store, local, state, error.as_deref()).await;
        }
        Op::State { local, state, error } => set_state(store, local, state, error.as_deref()).await,
        Op::Message { id, status, content_type, hidden, local, own } => {
            let m = NewMessage {
                id: id.clone(),
                chat_id: format!("dm:{}", id.len() % 3),
                wire_id: None,
                direction: DIR_OUT.into(),
                status: status.clone(),
                content_type: (*content_type).into(),
                text: Some(id.clone()),
                envelope_json: "{}".into(),
                sender_pubkey: "me".into(),
                reply_to_id: None,
                target_id: hidden.then(|| "m0".to_string()),
                created_at: 1,
                is_hidden: *hidden,
                outbox_local_id: local.clone(),
                media_json: None,
            };
            insert(store, &m).await.unwrap();
            if let Some(own) = own {
                set_outbox_self_id(store, id, own).await.unwrap();
            }
        }
        Op::Status { id, status, reason } => set_status(store, id, status, reason.as_deref()).await.unwrap(),
        Op::Attach { id, local } => set_outbox_local_id(store, id, local.as_deref()).await.unwrap(),
        Op::Retry { local } => outbox::retry_now(store, local, 10, 3600).await.unwrap(),
    }
}

async fn set_state(store: &Store, local: &str, state: &str, error: Option<&str>) {
    let error = error.unwrap_or("why");
    match state {
        "queued" => outbox::retry_now(store, local, 5, 3600).await.unwrap(),
        "publishing" => outbox::mark_publishing(store, local).await.unwrap(),
        "failed" => outbox::mark_failed(store, local, error, 50, false).await.unwrap(),
        "published" => outbox::mark_published(store, local).await.unwrap(),
        "abandoned" => outbox::mark_abandoned(store, local, error).await.unwrap(),
        other => unreachable!("{other}"),
    }
}

fn error(rng: &mut Rng) -> Option<String> {
    (rng.below(4) > 0).then(|| format!("why {}", rng.below(50)))
}

/// Every message's status and reason, by id.
async fn statuses(store: &Store) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as("SELECT id, status, failure_reason FROM msg_messages ORDER BY id").fetch_all(store.pool()).await.unwrap()
}

fn sorted(mut v: (Vec<String>, Vec<String>)) -> (Vec<String>, Vec<String>) {
    v.0.sort();
    v.1.sort();
    v
}

/// The old statement and the new over the same randomised store, round
/// after round of changes: the same messages reported sent and failed,
/// and the same status and reason written to every message. The store
/// holds rows in every state, messages in every status, rows named by
/// several messages, hidden rows of edits, deletions and reactions,
/// messages naming a row that is gone, messages with no row, my own
/// copies (`outbox_self_id`, which neither reads), retries by the user
/// and attachments made after the row was out.
#[tokio::test]
async fn the_new_status_sync_reports_and_writes_what_the_old_did() {
    let (old, new) = (Store::open_in_memory().await.unwrap(), Store::open_in_memory().await.unwrap());
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut rows: Vec<String> = Vec::new();
    let mut messages: Vec<String> = Vec::new();
    let mut reported = (0, 0);
    for round in 0..12 {
        let mut ops = Vec::new();
        // New rows and messages: many in the first round, a few after.
        let (fresh_rows, fresh_messages) = if round == 0 { (400, 700) } else { (15, 25) };
        for _ in 0..fresh_rows {
            let local = format!("o{}", rows.len());
            rows.push(local.clone());
            ops.push(Op::Row { local, state: rng.pick(&STATES), error: error(&mut rng) });
        }
        for _ in 0..fresh_messages {
            let id = format!("m{}", messages.len());
            messages.push(id.clone());
            let (content_type, hidden) = KINDS[rng.below(KINDS.len())];
            let local = match rng.below(20) {
                0..=3 => None,
                4 => Some(format!("gone{}", rng.below(10))),
                // Some rows are named by several messages.
                _ => Some(rows[rng.below(rows.len())].clone()),
            };
            let own = (rng.below(3) == 0).then(|| rows[rng.below(rows.len())].clone());
            ops.push(Op::Message { id, status: rng.pick(&STATUSES).into(), content_type, hidden, local, own });
        }
        // Changes of what is there.
        for _ in 0..(if round == 0 { 0 } else { 120 }) {
            match rng.below(5) {
                0 | 1 => ops.push(Op::State { local: rows[rng.below(rows.len())].clone(), state: rng.pick(&STATES), error: error(&mut rng) }),
                2 => ops.push(Op::Status {
                    id: messages[rng.below(messages.len())].clone(),
                    status: rng.pick(&STATUSES).into(),
                    reason: error(&mut rng),
                }),
                3 => ops.push(Op::Attach {
                    id: messages[rng.below(messages.len())].clone(),
                    local: (rng.below(6) > 0).then(|| rows[rng.below(rows.len())].clone()),
                }),
                _ => ops.push(Op::Retry { local: rows[rng.below(rows.len())].clone() }),
            }
        }
        for op in &ops {
            apply(&old, op).await;
            apply(&new, op).await;
        }
        let was = sorted(old_sync(&old).await.unwrap());
        let now = sorted(sync_outbox_status(&new).await.unwrap());
        assert_eq!(now, was, "round {round}: the messages reported");
        assert_eq!(statuses(&new).await, statuses(&old).await, "round {round}: the statuses written");
        reported.0 += was.0.len();
        reported.1 += was.1.len();
        // A second sync with nothing changed reports nothing, both ways.
        assert_eq!(sorted(sync_outbox_status(&new).await.unwrap()), sorted(old_sync(&old).await.unwrap()));
    }
    assert!(reported.0 > 100 && reported.1 > 50, "the rounds reported enough of both to mean something: {reported:?}");
}

/// The statement reads the waiting messages by their index and each row
/// of the outbox by its key: no scan of the messages or of the outbox,
/// whatever the planner would choose. And its time stays flat when the
/// history grows from 1 000 messages to 50 000 (each sent, with its row
/// published) while the same 20 wait: printed, not asserted (a busy host
/// stretches any duration), with the old statement's beside it.
#[tokio::test]
async fn the_status_sync_reads_the_waiting_not_the_history() {
    let s = Store::open_in_memory().await.unwrap();
    let plan = explain(&s).await;
    assert_eq!(plan.len(), 2, "{plan:?}");
    assert!(plan[0].starts_with("SEARCH m USING INDEX msg_messages_waiting") || plan[0].starts_with("SCAN m USING INDEX msg_messages_waiting"), "{plan:?}");
    assert!(plan[1].contains("SEARCH o USING INDEX sqlite_autoindex_msg_outbox_1 (local_id=?)"), "{plan:?}");
    assert!(plan.iter().all(|step| step != "SCAN m" && step != "SCAN o"), "{plan:?}");

    for history in [1_000, 50_000] {
        let s = Store::open_in_memory().await.unwrap();
        fill(&s, history).await;
        let out = Outbound::Unsubscribe { id: SubId("x".into()) };
        let waiting = |n: usize| format!("w{n}");
        for n in 0..20 {
            outbox::enqueue(&s, &format!("ow{n}"), &out, 0, Some(3600)).await.unwrap();
            let mut m = waiting_message(&waiting(n));
            m.outbox_local_id = Some(format!("ow{n}"));
            insert(&s, &m).await.unwrap();
        }
        let in_index: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM msg_messages INDEXED BY msg_messages_waiting WHERE status IN ('queued', 'failed') AND outbox_local_id IS NOT NULL")
                .fetch_one(s.pool())
                .await
                .unwrap();
        assert_eq!(in_index, 20, "the index holds the waiting alone, not the {history} sent");
        // Rounds of 20 rows settling, read by each statement in turn.
        let (mut t_new, mut t_old) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
        let rounds = 20;
        for round in 0..rounds {
            for n in 0..20 {
                set_status(&s, &waiting(n), STATUS_QUEUED, None).await.unwrap();
                set_state(&s, &format!("ow{n}"), if (n + round) % 4 == 0 { "abandoned" } else { "published" }, None).await;
            }
            let t = std::time::Instant::now();
            let new = sorted(sync_outbox_status(&s).await.unwrap());
            t_new += t.elapsed();
            for n in 0..20 {
                set_status(&s, &waiting(n), STATUS_QUEUED, None).await.unwrap();
            }
            let t = std::time::Instant::now();
            let old = sorted(old_sync(&s).await.unwrap());
            t_old += t.elapsed();
            assert_eq!(new, old);
            assert_eq!(new.0.len() + new.1.len(), 20);
        }
        eprintln!(
            "status sync, {history} messages sent + 20 waiting: new {:?} a call, old {:?} a call",
            t_new / rounds as u32,
            t_old / rounds as u32
        );
    }
}

async fn explain(s: &Store) -> Vec<String> {
    let rows: Vec<(i64, i64, i64, String)> = sqlx::query_as(
        "EXPLAIN QUERY PLAN
         SELECT m.id, m.status, o.state, o.last_error
           FROM msg_messages m INDEXED BY msg_messages_waiting
           CROSS JOIN msg_outbox o ON o.local_id = m.outbox_local_id
          WHERE m.status IN ('queued', 'failed') AND m.outbox_local_id IS NOT NULL
            AND o.state IN ('published', 'abandoned')",
    )
    .fetch_all(s.pool())
    .await
    .unwrap();
    rows.into_iter().map(|r| r.3).collect()
}

/// `n` messages of mine, each sent, each with its row of the outbox
/// published: a history the size of `n`, written in one statement each.
async fn fill(s: &Store, n: usize) {
    let n = n as i64;
    sqlx::query(
        "WITH RECURSIVE c(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM c WHERE i + 1 < ?)
         INSERT INTO msg_outbox (local_id, outbound_json, state, attempts, next_retry_at, created_at, updated_at)
         SELECT 'o' || i, '{}', 'published', 1, 0, i, i FROM c",
    )
    .bind(n)
    .execute(s.pool())
    .await
    .unwrap();
    sqlx::query(
        "WITH RECURSIVE c(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM c WHERE i + 1 < ?)
         INSERT INTO msg_messages (id, chat_id, direction, status, content_type, text, envelope_json, sender_pubkey, created_at, received_at, outbox_local_id)
         SELECT 'h' || i, 'dm:' || (i % 50), 'out', 'sent', 'text', 'm' || i, '{}', 'me', i, i, 'o' || i FROM c",
    )
    .bind(n)
    .execute(s.pool())
    .await
    .unwrap();
}

fn waiting_message(id: &str) -> NewMessage {
    NewMessage {
        id: id.into(),
        chat_id: "dm:w".into(),
        wire_id: None,
        direction: DIR_OUT.into(),
        status: STATUS_QUEUED.into(),
        content_type: CT_TEXT.into(),
        text: Some(id.into()),
        envelope_json: "{}".into(),
        sender_pubkey: "me".into(),
        reply_to_id: None,
        target_id: None,
        created_at: 1,
        is_hidden: false,
        outbox_local_id: None,
        media_json: None,
    }
}
