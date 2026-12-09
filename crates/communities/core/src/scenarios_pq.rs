// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The notes of the channels under the hybrid post-quantum seal
//! (internal/pq-plan.md, task 6; internal/communities-wire.md §7 «Две формы
//! обёртки»): sealed to the key the messenger holds of the receiver, NIP-44
//! to one it holds none of, never NIP-44 in place of a seal that failed,
//! and kept by a device without the secret until it comes.

use crate::db;
use crate::op::{History, JoinMode, OpBody};
use crate::secrets;
use crate::service::{NewChannel, MEMBERSHIP_JOINED};
use messenger_core::TextFormat;
use crate::testkit::{pq_secret, Node, World, H1, H2};
use std::sync::atomic::Ordering;

async fn create(w: &World, owner: &Node) -> String {
    let new = NewChannel {
        name: "News".into(),
        about: String::new(),
        picture: String::new(),
        join: JoinMode::Open,
        history: History::FromJoin,
        relays: vec!["wss://r1.example".into()],
        storage: vec![H1.into(), H2.into()],
    };
    let (cid, _) = owner.svc.create(&owner.keys, new).await.unwrap_or_else(|e| panic!("create: {e}"));
    w.pump(&[owner]).await;
    cid
}

async fn join_by_link(w: &World, owner: &Node, reader: &Node, cid: &str, all: &[&Node]) {
    let link = owner.svc.share_link(cid).await.unwrap_or_else(|e| panic!("link: {e}"));
    w.pump(&[reader]).await;
    reader.svc.open_link(&reader.keys, &link, "").await.unwrap_or_else(|e| panic!("open link: {e}"));
    w.pump(all).await;
}

async fn membership(n: &Node, cid: &str) -> String {
    db::channels::get(n.svc.db(), cid).await.ok().flatten().map(|r| r.membership).unwrap_or_default()
}

/// The reader reads what the owner posts now: it holds the key of the
/// channel.
async fn reads(w: &World, owner: &Node, reader: &Node, cid: &str, text: &str) -> bool {
    // A history from the join: the reader's first key is the next epoch's.
    owner.svc.act(&owner.keys, cid, OpBody::RotateNow { scope_id: None }).await.unwrap_or_else(|e| panic!("rotate: {e}"));
    w.pump(&[owner, reader]).await;
    owner.svc.send_post(&owner.keys, cid, text, TextFormat::Plain).await.unwrap_or_else(|e| panic!("post: {e}"));
    w.pump(&[owner, reader]).await;
    db::content::posts(reader.svc.db(), cid, None, 100).await.unwrap_or_default().into_iter().filter_map(|p| p.text).any(|t| t == text)
}

/// The gift wraps the relay holds for `who`.
fn inbox(w: &World, who: &Node) -> Vec<serde_json::Value> {
    w.relay.inbox.lock().unwrap_or_else(|e| e.into_inner()).get(who.me.as_hex()).cloned().unwrap_or_default()
}

fn hybrid(wrap: &serde_json::Value) -> bool {
    wrap["content"].as_str().is_some_and(crate::notes::is_hybrid)
}

/// Owner and reader both hold the secret of their accounts: every note of
/// the join (to the keeper's inbox, the owner's key; the issue to the
/// reader; the owner's notes of keys to their devices) is sealed in the
/// hybrid form, opens with the secret of its receiver and not with the
/// nsec alone, and the channel works: the reader holds its key.
#[tokio::test]
async fn notes_to_people_whose_keys_are_held_go_hybrid_and_the_channel_works() {
    let w = World::new();
    let (owner, reader) = (w.node().await, w.node().await);
    w.pq_on(&owner, 1);
    w.pq_on(&reader, 2);
    let cid = create(&w, &owner).await;
    join_by_link(&w, &owner, &reader, &cid, &[&owner, &reader]).await;
    assert_eq!(membership(&reader, &cid).await, MEMBERSHIP_JOINED);
    assert!(reads(&w, &owner, &reader, &cid, "hello").await, "the reader holds the key of the channel");
    for (node, byte) in [(&owner, 1u8), (&reader, 2u8)] {
        let wraps = inbox(&w, node);
        assert!(!wraps.is_empty());
        let held = crate::notes::Held::new(pq_secret(byte), 1);
        for wr in &wraps {
            assert!(hybrid(wr), "every note to a key held is hybrid");
            assert!(crate::notes::is_marked(wr), "with the mark of the push outside");
            assert!(crate::notes::open(&node.keys, wr).is_err(), "not with the nsec alone");
            assert!(crate::notes::open_held(&node.keys, Some(&held), wr).is_ok(), "with the secret");
        }
    }
    // Every note asks for the word of the relays about its receiver, the
    // keeper's answers too.
    assert!(reader.pq.waited.load(Ordering::SeqCst) > 0);
    assert!(owner.errors().is_empty() && reader.errors().is_empty(), "{:?} {:?}", owner.errors(), reader.errors());
}

/// A receiver whose key the messenger does not hold gets NIP-44 as
/// before, readable by any NIP-59 client with the nsec, while the notes to
/// the one whose key is held in the same channel go hybrid.
#[tokio::test]
async fn a_receiver_without_a_key_gets_nip44_as_before() {
    let w = World::new();
    let (owner, reader) = (w.node().await, w.node().await);
    w.pq_on(&owner, 1);
    let cid = create(&w, &owner).await;
    join_by_link(&w, &owner, &reader, &cid, &[&owner, &reader]).await;
    assert!(reads(&w, &owner, &reader, &cid, "hello").await);
    let to_reader = inbox(&w, &reader);
    assert!(!to_reader.is_empty());
    for wr in &to_reader {
        assert!(!hybrid(wr));
        let event: nostr::prelude::Event = serde_json::from_value(wr.clone()).unwrap_or_else(|e| panic!("{e}"));
        let gift = nostr::nips::nip59::UnwrappedGift::from_gift_wrap(&reader.keys, &event).unwrap_or_else(|e| panic!("a NIP-59 reader opens it: {e}"));
        assert!([crate::notes::KIND_NOTE, crate::notes::KIND_OWN].contains(&gift.rumor.kind.as_u16()));
        // The outside as NIP-59 builders write it: the mark, then `p`.
        let tags = wr["tags"].as_array().cloned().unwrap_or_default();
        assert_eq!(tags, vec![serde_json::json!(["channel", "1"]), serde_json::json!(["p", reader.me.as_hex()])]);
    }
    assert!(inbox(&w, &owner).iter().all(hybrid), "to the owner, whose key is held: hybrid");
}

/// The keyring cannot answer (its store does not read): the note of the
/// join is not sealed at all, nothing goes out (no NIP-44 in its place),
/// the row waits in the outbox, and goes once the keyring answers again.
#[tokio::test]
async fn a_seal_that_fails_sends_nothing_and_the_note_goes_later() {
    let w = World::new();
    let (owner, reader) = (w.node().await, w.node().await);
    w.pq_on(&owner, 1);
    let cid = create(&w, &owner).await;
    let before = inbox(&w, &owner).len();
    reader.pq.fail.store(true, Ordering::SeqCst);
    join_by_link(&w, &owner, &reader, &cid, &[&owner, &reader]).await;
    assert_eq!(reader.net.wraps.load(Ordering::SeqCst), 0, "no wrap of the reader went out");
    assert_eq!(inbox(&w, &owner).len(), before, "nothing reached the keeper");
    assert_ne!(membership(&reader, &cid).await, MEMBERSHIP_JOINED);
    reader.pq.fail.store(false, Ordering::SeqCst);
    for _ in 0..5 {
        w.clock.advance(120);
        w.pump(&[&owner, &reader]).await;
    }
    assert_eq!(membership(&reader, &cid).await, MEMBERSHIP_JOINED, "the join went at its next try, sealed");
    assert!(reads(&w, &owner, &reader, &cid, "late").await);
    assert!(inbox(&w, &owner).iter().all(hybrid));
}

/// The owner's second device does not hold the secret of the account yet:
/// the owner's notes of keys to it (sealed to the account's published key)
/// do not open there; they are kept, not dropped, and the device reads the
/// channel once the secret comes.
#[tokio::test]
async fn a_device_without_the_secret_keeps_the_notes_and_takes_them_once_it_has_it() {
    let w = World::new();
    let a = w.node().await;
    w.pq_on(&a, 1);
    let cid = create(&w, &a).await;
    let r = w.node().await;
    join_by_link(&w, &a, &r, &cid, &[&a, &r]).await;
    let b = w.device(a.keys.clone()).await;
    w.pump(&[&a, &b, &r]).await;
    assert_ne!(membership(&b, &cid).await, MEMBERSHIP_JOINED, "B cannot read A's notes yet");
    let kept = db::sealed::count(b.svc.db()).await.unwrap_or_else(|e| panic!("{e}"));
    assert!(kept > 0, "they wait on B");
    assert!(b.errors().is_empty(), "{:?}", b.errors());
    // Heard again (a replay of the relays): kept once.
    b.replay_inboxes();
    w.pump(&[&b]).await;
    assert_eq!(db::sealed::count(b.svc.db()).await.unwrap_or(-1), kept);

    // The secret is confirmed on B.
    assert_eq!(b.pq_install(1).await as i64, kept);
    w.pump(&[&a, &b, &r]).await;
    assert_eq!(membership(&b, &cid).await, MEMBERSHIP_JOINED, "B reads the channel");
    let root_a = secrets::root(a.svc.env.secrets.as_ref(), &cid).await.ok().flatten().map(|r| *r.as_bytes());
    let root_b = secrets::root(b.svc.env.secrets.as_ref(), &cid).await.ok().flatten().map(|r| *r.as_bytes());
    assert!(root_a.is_some() && root_a == root_b, "and holds the root");
    assert_eq!(db::sealed::count(b.svc.db()).await.unwrap_or(-1), 0, "nothing waits any more");
    assert!(b.errors().is_empty(), "{:?}", b.errors());
}

/// The keeper moves to the owner's other device under the hybrid seal:
/// the state and its key go in a note sealed to the account's key.
#[tokio::test]
async fn the_keeper_moves_to_another_device_in_a_hybrid_note() {
    let w = World::new();
    let a = w.node().await;
    w.pq_on(&a, 1);
    let cid = create(&w, &a).await;
    let r = w.node().await;
    join_by_link(&w, &a, &r, &cid, &[&a, &r]).await;
    let b = w.device(a.keys.clone()).await;
    b.pq.set_held(Some(crate::notes::Held::new(pq_secret(1), 1)));
    w.pump(&[&a, &b, &r]).await;
    let before = inbox(&w, &a).len();
    b.svc.keeper_take(&b.keys, &cid, false).await.unwrap_or_else(|e| panic!("take: {e}"));
    w.pump(&[&a, &b, &r]).await;
    assert!(b.svc.keeper(&cid).await.ok().flatten().is_some(), "B keeps the channel");
    assert!(a.svc.keeper(&cid).await.ok().flatten().is_none());
    let after = inbox(&w, &a);
    assert!(after.len() > before);
    assert!(after.iter().all(hybrid), "the handover went hybrid, as every note to the account");
    assert!(a.errors().is_empty() && b.errors().is_empty(), "{:?} {:?}", a.errors(), b.errors());
}

/// Row 138 of §11 of internal/pq-plan.md, round 3: the handover of the
/// keeper carries the key of its state, so it goes under NIP-44 only on
/// the word of the relays that the next inbox has no key record, never
/// because they were silent. While the keyring has neither a key of the
/// account nor that word the keeper before puts no state on any host
/// and sends no note; it keeps its rows, acts no more, and hands over on
/// a later turn, once the word came. Before the change the note left
/// under NIP-44 at once.
#[tokio::test]
async fn the_keeper_is_not_handed_over_into_the_silence_of_the_relays() {
    let w = World::new();
    let a = w.node().await;
    let cid = create(&w, &a).await;
    let r = w.node().await;
    join_by_link(&w, &a, &r, &cid, &[&a, &r]).await;
    let b = w.device(a.keys.clone()).await;
    w.pump(&[&a, &b, &r]).await;

    a.pq.wordless.store(true, Ordering::SeqCst);
    let (puts, to_me) = (w.hosts.puts.load(Ordering::SeqCst), inbox(&w, &a).len());
    b.svc.keeper_take(&b.keys, &cid, false).await.unwrap_or_else(|e| panic!("take: {e}"));
    w.pump(&[&a, &b, &r]).await;
    assert!(db::keeper::keeper(a.svc.db(), &cid).await.unwrap_or_else(|e| panic!("{e}")).is_some(), "A keeps the rows of the keeper");
    assert!(a.svc.keeper(&cid).await.ok().flatten().is_none(), "and acts as the keeper no more");
    assert_eq!(w.hosts.puts.load(Ordering::SeqCst), puts, "no state of the keeper went to a host");
    assert_eq!(inbox(&w, &a).len(), to_me, "no note of a handover left");
    assert!(db::keeper::keeper(b.svc.db(), &cid).await.unwrap_or_else(|e| panic!("{e}")).is_none(), "B has no state to keep with yet");

    // The relays said that the account has no record: at the next try.
    a.pq.wordless.store(false, Ordering::SeqCst);
    for _ in 0..5 {
        w.clock.advance(120);
        w.pump(&[&a, &b, &r]).await;
    }
    assert!(b.svc.keeper(&cid).await.ok().flatten().is_some(), "B keeps the channel");
    assert!(db::keeper::keeper(a.svc.db(), &cid).await.unwrap_or_else(|e| panic!("{e}")).is_none(), "handed over");
    assert!(inbox(&w, &a).iter().skip(to_me).all(|wr| !hybrid(wr)), "under NIP-44, by the word of the relays");
    assert!(a.errors().is_empty() && b.errors().is_empty(), "{:?} {:?}", a.errors(), b.errors());
}

/// The rows of the outbox of `n` that carry a note of the type `t`:
/// how often each was tried and what it was refused with.
async fn notes_waiting(n: &Node, t: &str) -> Vec<(i64, Option<String>)> {
    let mark = format!("\"t\":\"{t}\"");
    db::outbox::all(n.svc.db()).await.unwrap_or_else(|e| panic!("{e}")).into_iter().filter(|r| r.lane == db::outbox::LANE_INBOX && r.payload.contains(&mark)).map(|r| (r.attempts, r.error)).collect()
}

/// Row 138 of §11 of internal/pq-plan.md, round 4: `channel.issue`
/// carries the keys of the channel and the secret of its link, and it is
/// the keeper's own note, which took what the messenger held and went
/// under NIP-44 to a member whose key was simply not here yet. It goes
/// by the word of the relays now: while they have said nothing of the
/// member the issue is not built, its row waits in the outbox with the
/// code of the refusal, and it goes at a later try, hybrid, once the
/// key is here. (The messenger's own keyring, with relays that are
/// silent, is tried in `sdk/tests/channels_e2e.rs`.)
#[tokio::test]
async fn the_keeper_issues_no_keys_into_the_silence_of_the_relays() {
    let w = World::new();
    let (owner, reader) = (w.node().await, w.node().await);
    let cid = create(&w, &owner).await;

    owner.pq.wordless.store(true, Ordering::SeqCst);
    join_by_link(&w, &owner, &reader, &cid, &[&owner, &reader]).await;
    assert!(inbox(&w, &reader).is_empty(), "no issue left for the reader: {}", inbox(&w, &reader).len());
    assert_ne!(membership(&reader, &cid).await, MEMBERSHIP_JOINED);
    let waiting = notes_waiting(&owner, crate::wire::T_ISSUE).await;
    assert_eq!(waiting.len(), 1, "the issue waits in the outbox of the keeper: {waiting:?}");
    assert_eq!(waiting[0].1.as_deref(), Some(crate::notes::PEER_KEY_UNKNOWN), "refused with the code of a message: {waiting:?}");

    // The relays speak: the reader has a key record.
    w.pq_on(&reader, 2);
    owner.pq.wordless.store(false, Ordering::SeqCst);
    for _ in 0..3 {
        w.clock.advance(crate::keeper::OWED_MAX_WAIT_SECS);
        w.pump(&[&owner, &reader]).await;
    }
    assert_eq!(membership(&reader, &cid).await, MEMBERSHIP_JOINED);
    assert!(notes_waiting(&owner, crate::wire::T_ISSUE).await.is_empty());
    let to_reader = inbox(&w, &reader);
    assert!(!to_reader.is_empty() && to_reader.iter().all(hybrid), "the issue went in the hybrid form, and nothing under NIP-44");
    assert!(reads(&w, &owner, &reader, &cid, "hello").await, "the reader holds the key of the channel");
}

/// Row 138, round 5: a note that waits for the word of the relays is
/// no failure of its row. Nothing in the outbox hears the messenger say
/// that the word came, and the wait of a failed row grows to ten
/// minutes: the keys of a channel then reached a member that long after
/// their record was heard. Such a row is tried again (the try is a look
/// at what the messenger holds), is not counted as tried and is never
/// labelled failed; once the word came the note leaves with the next
/// short wait. Round 7: that wait is the age of the row, from the first
/// wait to a minute and no further — every fifteen seconds for ever
/// rewrote every waiting row that often.
#[tokio::test]
async fn a_note_that_waits_for_the_word_leaves_with_the_next_short_wait_after_it_came() {
    let w = World::new();
    let (owner, reader) = (w.node().await, w.node().await);
    let cid = create(&w, &owner).await;
    let issue = || async {
        let mark = format!("\"t\":\"{}\"", crate::wire::T_ISSUE);
        db::outbox::all(owner.svc.db()).await.unwrap_or_else(|e| panic!("{e}")).into_iter().filter(|r| r.lane == db::outbox::LANE_INBOX && r.payload.contains(&mark)).collect::<Vec<_>>()
    };

    owner.pq.wordless.store(true, Ordering::SeqCst);
    join_by_link(&w, &owner, &reader, &cid, &[&owner, &reader]).await;
    // A long silence: many more tries than label a row failed.
    for _ in 0..(2 * crate::outbox::FAILED_AFTER_ATTEMPTS) {
        w.clock.advance(crate::keeper::OWED_FIRST_WAIT_SECS);
        w.pump(&[&owner, &reader]).await;
    }
    assert!(inbox(&w, &reader).is_empty(), "no issue left for the reader");
    let rows = issue().await;
    assert_eq!(rows.len(), 1, "the issue waits: {rows:?}");
    let row = &rows[0];
    assert_eq!(row.error.as_deref(), Some(crate::notes::PEER_KEY_UNKNOWN));
    assert_eq!((row.state.as_str(), row.attempts), (db::outbox::STATE_QUEUED, 0), "waiting is no failure of the row: {row:?}");
    assert!(row.next_at <= w.clock.now() + crate::outbox::WORD_MAX_WAIT_SECS, "its next try is no further than the cap: {row:?}");
    // The row has waited longer than the cap: from its next try on it is
    // tried, and rewritten, once in the cap, and stays what it was.
    let due = row.next_at;
    w.clock.advance(due - w.clock.now());
    w.pump(&[&owner, &reader]).await;
    let rows = issue().await;
    let row = &rows[0];
    assert_eq!(row.next_at - due, crate::outbox::WORD_MAX_WAIT_SECS, "the wait of a row that waits for the word is capped, and is not the first wait for ever: {row:?}");
    assert_eq!((row.state.as_str(), row.attempts), (db::outbox::STATE_QUEUED, 0), "{row:?}");

    // The relays speak: the reader has a key record. One short wait,
    // and the keys are with the reader.
    w.pq_on(&reader, 2);
    owner.pq.wordless.store(false, Ordering::SeqCst);
    w.clock.advance(crate::outbox::WORD_MAX_WAIT_SECS);
    w.pump(&[&owner, &reader]).await;
    assert!(issue().await.is_empty(), "the issue left");
    let to_reader = inbox(&w, &reader);
    assert!(!to_reader.is_empty() && to_reader.iter().all(hybrid), "in the hybrid form, and nothing under NIP-44");
    assert_eq!(membership(&reader, &cid).await, MEMBERSHIP_JOINED);
}

/// Row 138, round 4: a request to be let into a channel carries the
/// words the person typed, to every moderator. It asked the relays and
/// went under NIP-44 when they were silent. Now the command is refused
/// with the code of a message, `pq_peer_key_unknown`, before anything is
/// queued or kept, and goes when it is given again after the word —
/// under NIP-44 to a moderator the relays said has no record.
#[tokio::test]
async fn a_request_to_be_let_in_is_not_sent_into_the_silence_of_the_relays() {
    let w = World::new();
    let (owner, asker) = (w.node().await, w.node().await);
    let new = NewChannel {
        name: "Closed".into(),
        about: String::new(),
        picture: String::new(),
        join: JoinMode::Request,
        history: History::FromJoin,
        relays: vec!["wss://r1.example".into()],
        storage: vec![H1.into(), H2.into()],
    };
    let (cid, _) = owner.svc.create(&owner.keys, new).await.unwrap_or_else(|e| panic!("create: {e}"));
    w.pump(&[&owner]).await;
    let link = owner.svc.share_link(&cid).await.unwrap_or_else(|e| panic!("link: {e}"));
    w.pump(&[&asker]).await;
    let to_owner = inbox(&w, &owner).len();

    asker.pq.wordless.store(true, Ordering::SeqCst);
    let refused = asker.svc.open_link(&asker.keys, &link, "let me in, it is Vera").await.err().unwrap_or_else(|| panic!("a request sent into the silence"));
    assert!(matches!(&refused, messenger_core::MessengerError::Invalid(code) if code == crate::notes::PEER_KEY_UNKNOWN), "{refused}");
    w.pump(&[&owner, &asker]).await;
    assert_eq!(inbox(&w, &owner).len(), to_owner, "nothing left for the moderator");
    assert!(notes_waiting(&asker, crate::wire::T_REQUEST).await.is_empty(), "nothing queued");
    assert!(db::channels::request(asker.svc.db(), &cid, asker.me.as_hex(), "out").await.unwrap_or_else(|e| panic!("{e}")).is_none(), "and no request kept as sent");

    // The relays said that the moderator has no key record.
    asker.pq.wordless.store(false, Ordering::SeqCst);
    asker.svc.open_link(&asker.keys, &link, "let me in, it is Vera").await.unwrap_or_else(|e| panic!("open link: {e}"));
    w.pump(&[&owner, &asker]).await;
    let got = inbox(&w, &owner);
    assert!(got.len() > to_owner && got.iter().skip(to_owner).all(|wr| !hybrid(wr)), "under NIP-44, by the word of the relays");
    assert!(db::channels::request(asker.svc.db(), &cid, asker.me.as_hex(), "out").await.unwrap_or_else(|e| panic!("{e}")).is_some());
    let asked = db::channels::requests(owner.svc.db(), &cid, "in", "pending").await.unwrap_or_else(|e| panic!("{e}"));
    assert!(asked.iter().any(|r| r.requester == asker.me.as_hex()), "the moderator has the request: {}", asked.len());
}

/// Row 138, round 4: the keys of my channels go to my other devices in a
/// note to my own account (`own.channel_keys`), which asked the relays
/// and went under NIP-44 when they were silent. It goes by their word
/// about my account too: nothing leaves into the silence, the row waits
/// with the code of the refusal, and the note goes at a later try.
#[tokio::test]
async fn the_keys_of_my_channels_do_not_go_to_my_devices_into_the_silence_of_the_relays() {
    let w = World::new();
    let owner = w.node().await;
    owner.pq.wordless.store(true, Ordering::SeqCst);
    let cid = create(&w, &owner).await;
    assert!(inbox(&w, &owner).is_empty(), "no note to my devices left: {}", inbox(&w, &owner).len());
    let waiting = notes_waiting(&owner, crate::member::T_OWN_KEYS).await;
    assert!(!waiting.is_empty() && waiting.iter().all(|(_, why)| why.as_deref() == Some(crate::notes::PEER_KEY_UNKNOWN)), "{waiting:?}");

    // The relays said that the account has no record.
    owner.pq.wordless.store(false, Ordering::SeqCst);
    for _ in 0..3 {
        w.clock.advance(crate::keeper::OWED_MAX_WAIT_SECS);
        w.pump(&[&owner]).await;
    }
    assert!(notes_waiting(&owner, crate::member::T_OWN_KEYS).await.is_empty());
    let mine = inbox(&w, &owner);
    assert!(!mine.is_empty() && mine.iter().all(|wr| !hybrid(wr)), "under NIP-44, by the word of the relays");
    let second = w.device(owner.keys.clone()).await;
    w.pump(&[&owner, &second]).await;
    assert!(db::channels::get(second.svc.db(), &cid).await.unwrap_or_else(|e| panic!("{e}")).is_some(), "my other device has the channel");
}
