// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A measurement, run by hand: how long the page's reads (the chat list, the open window)
//! wait while the ingress writes a catch-up of 500 messages, with the pool
//! of four connections the app opens and with eight. Nothing asserted on
//! time: it prints.
//!
//! `cargo test --release --locked -p messenger-store --lib pool_tests -- --ignored --nocapture`

use crate::{chats, events_raw, messages, Store};
use messenger_core::{EventId, EventSource, MessengerConfig, PubKey, RawEvent, Timestamp};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The app's file database as `Store::open` makes it, with `max` connections.
async fn open(cfg: &MessengerConfig, max: u32) -> Store {
    tokio::fs::create_dir_all(cfg.data_dir()).await.unwrap();
    let url = format!("sqlite://{}", cfg.db_path().to_string_lossy());
    let options = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new().max_connections(max).connect_with(options).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    Store { pool }
}

const CHATS: i64 = 50;

/// A history of `n` messages over `CHATS` chats.
async fn history(s: &Store, n: i64) {
    for c in 0..CHATS {
        chats::ensure_dm(s, &format!("{c:064x}"), None).await.unwrap();
    }
    sqlx::query(
        "WITH RECURSIVE c(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM c WHERE i + 1 < ?1)
         INSERT INTO msg_messages (id, chat_id, direction, status, content_type, text, envelope_json, sender_pubkey, created_at, received_at)
         SELECT 'h' || i, 'dm:' || printf('%064x', i % ?2), 'in', 'received', 'text', 'old message ' || i, '{}', 'p', i, i FROM c",
    )
    .bind(n)
    .bind(CHATS)
    .execute(s.pool())
    .await
    .unwrap();
}

/// One message of a catch-up as the ingress stores it: the wrap kept, the
/// chat made, the row written (with its words for search), the chat
/// moved and its last line read again.
async fn store_one(s: &Store, n: i64) {
    let peer = format!("{:064x}", n % CHATS);
    let chat_id = format!("dm:{peer}");
    let raw = RawEvent {
        id: EventId::parse(&format!("{:064x}", 1_000_000 + n)).unwrap(),
        kind: 1059,
        pubkey: PubKey::parse(&peer).unwrap(),
        created_at: Timestamp(2_000_000 + n),
        json: serde_json::json!({ "n": n }),
        source: EventSource::Archive,
    };
    events_raw::insert_if_new(s, &raw).await.unwrap();
    chats::ensure_dm(s, &peer, None).await.unwrap();
    let m = messages::NewMessage {
        id: format!("new{n}"),
        chat_id: chat_id.clone(),
        wire_id: Some(raw.id.as_hex().to_string()),
        direction: messages::DIR_IN.into(),
        status: messages::STATUS_RECEIVED.into(),
        content_type: messages::CT_TEXT.into(),
        text: Some(format!("a message of the catch-up number {n}")),
        envelope_json: "{}".into(),
        sender_pubkey: peer.clone(),
        reply_to_id: None,
        target_id: None,
        created_at: 2_000_000 + n,
        is_hidden: false,
        outbox_local_id: None,
        media_json: None,
    };
    messages::insert_sealed(s, &m, messages::SEAL_UNKNOWN).await.unwrap();
    chats::touch(s, &chat_id, 2_000_000 + n, Some("line"), true).await.unwrap();
    chats::recompute_last(s, &chat_id).await.unwrap();
}

fn stats(mut v: Vec<Duration>) -> String {
    if v.is_empty() {
        return "none".into();
    }
    v.sort();
    let at = |q: f64| v[((v.len() - 1) as f64 * q) as usize];
    format!("n={} p50={:?} p95={:?} max={:?}", v.len(), at(0.5), at(0.95), v[v.len() - 1])
}

/// Reads of the page in a loop until `stop`: the chat list and a window
/// of 50, each timed from the call to its answer (a wait for a connection
/// included).
async fn reader(s: Store, stop: Arc<AtomicBool>, chat: String) -> (Vec<Duration>, Vec<Duration>) {
    let (mut list, mut window) = (Vec::new(), Vec::new());
    while !stop.load(Ordering::Relaxed) {
        let t = Instant::now();
        chats::list(&s, false).await.unwrap();
        list.push(t.elapsed());
        let t = Instant::now();
        messages::list(&s, &chat, None, 50, false).await.unwrap();
        window.push(t.elapsed());
    }
    (list, window)
}

async fn run(max: u32, readers: usize, writers: usize) {
    let dir = tempfile::tempdir().unwrap();
    let s = open(&MessengerConfig::new(dir.path().join("msg")), max).await;
    history(&s, 20_000).await;
    let chat = format!("dm:{:064x}", 7);
    // Quiet: the reads alone.
    let stop = Arc::new(AtomicBool::new(false));
    let quiet: Vec<_> = (0..readers).map(|_| tokio::spawn(reader(s.clone(), stop.clone(), chat.clone()))).collect();
    tokio::time::sleep(Duration::from_millis(500)).await;
    stop.store(true, Ordering::Relaxed);
    let (mut ql, mut qw) = (Vec::new(), Vec::new());
    for r in quiet {
        let (l, w) = r.await.unwrap();
        ql.extend(l);
        qw.extend(w);
    }
    // A catch-up of 500, by `writers` tasks, while the page reads.
    let stop = Arc::new(AtomicBool::new(false));
    let busy: Vec<_> = (0..readers).map(|_| tokio::spawn(reader(s.clone(), stop.clone(), chat.clone()))).collect();
    let t = Instant::now();
    let flood: Vec<_> = (0..writers)
        .map(|w| {
            let s = s.clone();
            tokio::spawn(async move {
                let mut n = w as i64;
                while n < 500 {
                    store_one(&s, n).await;
                    n += writers as i64;
                }
            })
        })
        .collect();
    for f in flood {
        f.await.unwrap();
    }
    let wrote = t.elapsed();
    stop.store(true, Ordering::Relaxed);
    let (mut bl, mut bw) = (Vec::new(), Vec::new());
    for r in busy {
        let (l, w) = r.await.unwrap();
        bl.extend(l);
        bw.extend(w);
    }
    eprintln!("pool {max}, {readers} readers, {writers} writer(s): 500 stored in {wrote:?}");
    eprintln!("  quiet  chat list {}  window {}", stats(ql), stats(qw));
    eprintln!("  flood  chat list {}  window {}", stats(bl), stats(bw));
    s.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement; run by hand with --release --ignored --nocapture"]
async fn page_reads_while_the_ingress_writes_a_catch_up() {
    {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&MessengerConfig::new(dir.path().join("msg")), 1).await;
        for p in ["journal_mode", "synchronous", "busy_timeout", "cache_size", "mmap_size", "wal_autocheckpoint", "page_size", "temp_store"] {
            let row = sqlx::query(sqlx::AssertSqlSafe(format!("PRAGMA {p}"))).fetch_one(s.pool()).await.unwrap();
            let v = sqlx::Row::try_get::<i64, _>(&row, 0).map(|n| n.to_string()).or_else(|_| sqlx::Row::try_get::<String, _>(&row, 0)).unwrap();
            eprintln!("PRAGMA {p} = {v}");
        }
    }
    for (readers, writers) in [(2, 1), (4, 1), (6, 2)] {
        for max in [4, 8] {
            run(max, readers, writers).await;
        }
    }
}
