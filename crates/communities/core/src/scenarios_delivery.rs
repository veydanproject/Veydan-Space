// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Scenarios of what arrives going wrong on the way (the audit of
//! 2026-12, §8.3, 8.4, 8.6): an event whose handler failed, an operation
//! whose parent never came, a journal longer than the bound of what waits,
//! an epoch and a snapshot dated past my clock.

use crate::db;
use crate::log::Insert;
use crate::op::{History, JoinMode, Op, OpBody};
use crate::service::NewChannel;
use crate::state::SCOPE_EVERYONE;
use crate::testkit::{Node, World, H1, H2};
use crate::transport::PART_JOURNAL;
use crate::wire::{self, KIND_EPOCH, KIND_JOURNAL};
use messenger_core::{Outbound, PubKey, TextFormat};
use nostr::key::Keys;

fn new_channel() -> NewChannel {
    NewChannel {
        name: "News".into(),
        about: String::new(),
        picture: String::new(),
        join: JoinMode::Open,
        history: History::Open,
        relays: vec!["wss://r1.example".into()],
        storage: vec![H1.into(), H2.into()],
    }
}

async fn create(w: &World, owner: &Node) -> String {
    let (cid, _) = owner.svc.create(&owner.keys, new_channel()).await.unwrap_or_else(|e| panic!("create: {e}"));
    w.pump(&[owner]).await;
    cid
}

async fn join_by_link(w: &World, owner: &Node, reader: &Node, cid: &str, all: &[&Node]) {
    let link = owner.svc.share_link(cid).await.unwrap_or_else(|e| panic!("link: {e}"));
    w.pump(&[reader]).await;
    reader.svc.open_link(&reader.keys, &link, "").await.unwrap_or_else(|e| panic!("open link: {e}"));
    w.pump(all).await;
}

fn stranger() -> PubKey {
    PubKey::parse(&Keys::generate().public_key().to_hex()).unwrap_or_else(|| panic!("key"))
}

/// The owner trusts somebody: an operation of the journal, published.
async fn trust(w: &World, owner: &Node, cid: &str) -> Op {
    w.clock.advance(10);
    let (op, _) = owner.svc.act_op(&owner.keys, cid, OpBody::SetTrusted { who: stranger(), trusted: true }).await.unwrap_or_else(|e| panic!("op: {e}"));
    w.pump(&[owner]).await;
    op
}

/// The event on the relay that carries `op`.
fn event_of(w: &World, cid: &str, op: &Op) -> serde_json::Value {
    w.relay.of_kind(KIND_JOURNAL).into_iter().find(|e| wire::verify_op(e, cid).is_ok_and(|o| o.id() == op.id())).unwrap_or_else(|| panic!("the operation on the relay"))
}

async fn log_of(n: &Node, cid: &str) -> crate::log::OpLog {
    n.svc.log(cid).await.ok().flatten().unwrap_or_else(|| panic!("journal"))
}

/// The newest date of the journal a round of its catch-up heard.
async fn round_max(n: &Node, cid: &str) -> Option<i64> {
    db::channels::round(n.svc.db(), cid, PART_JOURNAL).await.ok().flatten().and_then(|r| r.round_max)
}

/// Every write of an operation fails, as one that met SQLITE_BUSY_SNAPSHOT.
async fn fail_ops(n: &Node, on: bool) {
    let sql = if on { "CREATE TRIGGER fail_ops BEFORE INSERT ON cm_ops BEGIN SELECT RAISE(ABORT, 'database is locked'); END" } else { "DROP TRIGGER fail_ops" };
    sqlx::query(sql).execute(n.svc.db().pool()).await.unwrap_or_else(|e| panic!("trigger: {e}"));
}

async fn has_key(n: &Node, cid: &str, epoch: u32) -> bool {
    db::keys::epochs(n.svc.db(), cid, SCOPE_EVERYONE).await.unwrap_or_default().iter().any(|r| r.epoch == i64::from(epoch) && r.key_hex.is_some())
}

async fn early_rows(n: &Node, cid: &str) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM cm_pending WHERE community_id = ? AND key_id = ?")
        .bind(cid)
        .bind(db::channels::EARLY_MARKER)
        .fetch_one(n.svc.db().pool())
        .await
        .unwrap_or_else(|e| panic!("{e}"))
}

// ─── 8.3: an event whose handler failed ─────────────────────────────────────

/// An operation whose write failed is not counted as heard: the cursor
/// stays, the host reads it again once, and then it is taken and heard.
#[tokio::test]
async fn an_event_whose_handler_failed_moves_no_cursor_and_is_taken_when_read_again() {
    let w = World::new();
    let (owner, reader) = (w.node().await, w.node().await);
    let cid = create(&w, &owner).await;
    join_by_link(&w, &owner, &reader, &cid, &[&owner, &reader]).await;
    let before = round_max(&reader, &cid).await;
    let op = trust(&w, &owner, &cid).await;
    reader.skip_all(&w.relay);
    let ev = event_of(&w, &cid, &op);

    fail_ops(&reader, true).await;
    assert!(reader.svc.on_event(&reader.keys, &ev, true).await.is_err(), "the write failed");
    assert_eq!(round_max(&reader, &cid).await, before, "not heard");
    assert!(!log_of(&reader, &cid).await.contains(&op.id()));
    assert!(reader.svc.on_event_failed(&ev, true).await, "read again, once");

    fail_ops(&reader, false).await;
    reader.svc.on_event(&reader.keys, &ev, true).await.unwrap_or_else(|e| panic!("read again: {e}"));
    let log = log_of(&reader, &cid).await;
    assert!(log.contains(&op.id()) && log.rejection(&op.id()).is_none(), "taken on the second reading");
    assert_eq!(round_max(&reader, &cid).await, Some(op.created_at), "heard once taken");
    assert!(!reader.svc.retrying(&ev), "no longer one that failed");
}

/// One that fails again is given up on, and the cursor of its part stays
/// before it: the next catch-up asks for it again, and it is taken then.
#[tokio::test]
async fn an_event_that_failed_twice_holds_the_cursor_before_it() {
    let w = World::new();
    let (owner, reader) = (w.node().await, w.node().await);
    let cid = create(&w, &owner).await;
    join_by_link(&w, &owner, &reader, &cid, &[&owner, &reader]).await;
    let op = trust(&w, &owner, &cid).await;
    reader.skip_all(&w.relay);
    let ev = event_of(&w, &cid, &op);
    // The cursor had gone past it already (later events of the round).
    db::channels::heard(reader.svc.db(), &cid, PART_JOURNAL, op.created_at + 1000).await.unwrap_or_else(|e| panic!("{e}"));

    fail_ops(&reader, true).await;
    for again in [true, false] {
        assert!(reader.svc.on_event(&reader.keys, &ev, false).await.is_err());
        assert_eq!(reader.svc.on_event_failed(&ev, false).await, again);
    }
    let held = db::channels::heard_at(reader.svc.db(), &cid, PART_JOURNAL).await.ok().flatten().unwrap_or(i64::MAX);
    assert!(held < op.created_at, "held before it: {held} ≥ {}", op.created_at);
    // A round that came back whole lets the hold go but keeps the cursor
    // before the event, so the round after it asks for it.
    let now = w.clock.now();
    db::channels::round_start(reader.svc.db(), &cid, PART_JOURNAL, 0, now - 3600).await.unwrap_or_else(|e| panic!("{e}"));
    db::channels::round_done(reader.svc.db(), &cid, PART_JOURNAL).await.unwrap_or_else(|e| panic!("{e}"));
    assert!(db::channels::heard_at(reader.svc.db(), &cid, PART_JOURNAL).await.ok().flatten().is_some_and(|a| a < op.created_at));
    fail_ops(&reader, false).await;
    for out in reader.svc.catch_up(&reader.keys).await.unwrap_or_else(|e| panic!("catch-up: {e}")) {
        reader.svc.send_asks(vec![out]).await;
    }
    w.pump(&[&reader]).await;
    assert!(log_of(&reader, &cid).await.contains(&op.id()), "the catch-up brought it again");
}

// ─── 8.4: operations whose parents are not here ─────────────────────────────

/// An operation heard without its parent (the author's outbox gave up on
/// one relay): the parent is asked of the relays, and both apply when it
/// comes.
#[tokio::test]
async fn a_parent_that_never_came_is_asked_for_and_both_apply() {
    let w = World::new();
    let (owner, reader) = (w.node().await, w.node().await);
    let cid = create(&w, &owner).await;
    join_by_link(&w, &owner, &reader, &cid, &[&owner, &reader]).await;
    let parent = trust(&w, &owner, &cid).await;
    let child = trust(&w, &owner, &cid).await;
    assert_eq!(child.parents, vec![parent.id()]);
    reader.skip_all(&w.relay);
    let _ = reader.svc.take_asks();

    reader.svc.on_event(&reader.keys, &event_of(&w, &cid, &child), true).await.unwrap_or_else(|e| panic!("{e}"));
    let log = log_of(&reader, &cid).await;
    assert!(log.waits(&child.id()) && !log.contains(&parent.id()), "it waits for its parent");
    let asks = reader.svc.take_asks();
    let journal: Vec<&serde_json::Value> = asks
        .iter()
        .filter_map(|a| match a {
            Outbound::Sync { filter, .. } if filter.0["kinds"] == serde_json::json!([KIND_JOURNAL]) => Some(&filter.0),
            _ => None,
        })
        .collect();
    assert!(journal.iter().any(|f| f["until"].as_i64().is_some_and(|u| u >= parent.created_at) && f["#h"] == serde_json::json!([cid])), "the journal up to the child asked for: {journal:?}");
    // Asked once: the next child that waits for the same parent asks nothing.
    reader.svc.on_event(&reader.keys, &event_of(&w, &cid, &child), true).await.unwrap_or_else(|e| panic!("{e}"));
    assert!(reader.svc.take_asks().is_empty(), "not asked again within ten minutes");

    reader.svc.send_asks(asks).await;
    w.pump(&[&reader]).await;
    let log = log_of(&reader, &cid).await;
    assert!(log.contains(&parent.id()) && log.contains(&child.id()), "both in the journal");
    assert!(log.rejection(&child.id()).is_none() && log.waiting_len() == 0);
    assert_eq!(log.state(), log_of(&owner, &cid).await.state());
}

/// A journal longer than the bound of what waits before its `create`
/// (1024 then), heard newest first as a relay hands it: every operation
/// is kept, and the journal is the owner's once its `create` comes.
#[tokio::test]
async fn a_journal_of_1500_operations_heard_newest_first_converges() {
    let w = World::new();
    let owner = w.node().await;
    let cid = create(&w, &owner).await;
    let mut log = log_of(&owner, &cid).await;
    let mut events = w.relay.of_kind(KIND_JOURNAL);
    let start = w.clock.now();
    for i in 0..1500 {
        let op = log.next(&owner.me, start + 1 + i, OpBody::SetTrusted { who: stranger(), trusted: true });
        assert_eq!(log.insert(op.clone()), Insert::Applied);
        events.push(serde_json::to_value(wire::sign_op(&owner.keys, &op).unwrap_or_else(|e| panic!("{e}"))).unwrap_or_else(|e| panic!("{e}")));
    }
    w.clock.advance(1600);
    events.sort_by_key(|e| std::cmp::Reverse(e["created_at"].as_i64()));
    let reader = w.node().await;
    for e in &events {
        reader.svc.on_event(&reader.keys, e, false).await.unwrap_or_else(|e| panic!("{e}"));
    }
    let got = log_of(&reader, &cid).await;
    assert_eq!(got.len(), log.len(), "every operation");
    assert_eq!(got.waiting_len(), 0);
    assert_eq!(got.state(), log.state());
}

// ─── 8.6: dated past my clock ───────────────────────────────────────────────

/// An epoch from a keeper whose clock runs six minutes ahead of mine is
/// kept aside, not refused for good, and taken once my clock reaches it.
#[tokio::test]
async fn an_epoch_dated_six_minutes_ahead_is_taken_a_minute_later() {
    let w = World::new();
    let (owner, reader) = (w.node().await, w.node().await);
    let cid = create(&w, &owner).await;
    join_by_link(&w, &owner, &reader, &cid, &[&owner, &reader]).await;
    let before = *w.relay.epochs().last().unwrap_or(&0);
    assert!(has_key(&reader, &cid, before).await);
    reader.hold(KIND_EPOCH, true);
    // The keeper's clock six minutes ahead.
    let mine = w.clock.now();
    w.clock.advance(360);
    assert!(owner.svc.rotate_now(&cid).await.unwrap_or_else(|e| panic!("{e}")));
    owner.svc.tick().await.unwrap_or_else(|e| panic!("tick: {e}"));
    let epoch = *w.relay.epochs().last().unwrap_or(&0);
    assert!(epoch > before, "a new epoch");
    w.clock.set(mine);
    reader.hold(KIND_EPOCH, false);
    w.pump(&[&reader]).await;
    assert!(!has_key(&reader, &cid, epoch).await, "not yet: dated past my clock");
    assert!(early_rows(&reader, &cid).await > 0, "kept aside");
    w.clock.advance(60);
    w.pump(&[&reader]).await;
    assert!(has_key(&reader, &cid, epoch).await, "taken at its date");
    assert_eq!(early_rows(&reader, &cid).await, 0);
    assert!(reader.errors().is_empty(), "{:?}", reader.errors());
}

/// The first snapshot of a keeper series dated before the last snapshot of
/// the series before it (a device whose clock runs behind took the keeper
/// over) is the newest: newer is told within a series.
#[tokio::test]
async fn a_snapshot_of_the_next_series_dated_before_the_last_one_is_taken() {
    let w = World::new();
    let a = w.node().await;
    let cid = create(&w, &a).await;
    let r = w.node().await;
    join_by_link(&w, &a, &r, &cid, &[&a, &r]).await;
    let b = w.device(a.keys.clone()).await;
    w.pump(&[&a, &b, &r]).await;
    w.clock.advance(600);
    a.svc.tick().await.unwrap_or_else(|e| panic!("tick: {e}"));
    w.pump(&[&a, &b, &r]).await;
    let (held, _) = db::snapshots::latest(r.svc.db(), &cid).await.ok().flatten().unwrap_or_else(|| panic!("a snapshot of A"));
    // A's clock ran an hour ahead when it made its last one.
    let ahead = held + 3600;
    sqlx::query("UPDATE cm_snapshots SET at = ? WHERE community_id = ? AND at = ?").bind(ahead).bind(&cid).bind(held).execute(r.svc.db().pool()).await.unwrap_or_else(|e| panic!("{e}"));
    // A is lost; B takes the keeper with a clock of the right time.
    b.svc.keeper_take(&b.keys, &cid, true).await.unwrap_or_else(|e| panic!("take: {e}"));
    w.pump(&[&b, &r]).await;
    w.clock.advance(600);
    b.svc.tick().await.unwrap_or_else(|e| panic!("tick: {e}"));
    w.pump(&[&b, &r]).await;
    let series = log_of(&r, &cid).await.state().keeper().map(|k| k.pubkey.as_hex().to_string()).unwrap_or_default();
    let (at, json) = db::snapshots::latest(r.svc.db(), &cid).await.ok().flatten().unwrap_or_else(|| panic!("a snapshot"));
    assert!(at < ahead, "dated before A's last one");
    let signer = serde_json::from_str::<serde_json::Value>(&json).ok().and_then(|v| v["pubkey"].as_str().map(str::to_string)).unwrap_or_default();
    assert_eq!(signer, series, "B's snapshot is the newest held");
    b.svc.send_post(&b.keys, &cid, "after the loss", TextFormat::Plain).await.unwrap_or_else(|e| panic!("post: {e}"));
    w.pump(&[&b, &r]).await;
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}
