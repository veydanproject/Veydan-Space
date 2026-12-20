// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! One smoke a family of commands that send words or a secret (row 138
//! of §11 of internal/pq-plan.md, round 3): a reaction, a pressed
//! button, an accept with the secret of an invitation, an edit, a taking
//! back. Each through the wiring of the app and nothing that stands in
//! for it: the device of `testing::log_in_protected` (the secret of the
//! account made on it, its record on the relays), the command of the
//! runtime, `pqkeys::Directory`, the loop of the session and the event
//! of the page, on two local home relays of which one stops answering
//! about key records. Each is refused while that relay is silent, with
//! nothing kept and nothing queued, and goes once the word came.
//!
//! Round 4 adds, on the same device: a message to a key held with no
//! relay connected (kept and queued in the hybrid form: a key held
//! asks nobody), a file (refused before its upload, then out with its
//! message in the hybrid form), and the two commands of a group that
//! hand words or keys to somebody new — a request to join by a link and
//! the approval of one — between two devices of the app.

use super::claim::{message_of, peer_word_told, waits_for};
use super::quorum::{two_relays, Mute, Refusing};
use super::*;
use crate::testing::Door;
use std::sync::atomic::AtomicBool;

/// The device of the app on two home relays; `mute` up, the second one
/// holds every question about key records.
struct Stand {
    _relays: (nostr_sdk::local_relay::LocalRelay, nostr_sdk::local_relay::LocalRelay),
    plain_url: String,
    odd_url: String,
    mute: Arc<AtomicBool>,
    dir: tempfile::TempDir,
    secrets: Arc<MemorySecretStore>,
    rt: MessengerRuntime,
    me: PubKey,
}

impl Stand {
    async fn new() -> Self {
        Self::behind(false).await.0
    }

    /// [`Stand::new`] with a door before each relay, both open: shut and
    /// cut, the device has no relay connected, and the relays live on
    /// (`plain_url` and `odd_url` are theirs, past the doors).
    async fn behind_doors() -> (Self, Vec<Door>) {
        Self::behind(true).await
    }

    async fn behind(doors: bool) -> (Self, Vec<Door>) {
        let (plain, plain_url, odd, odd_url, mute) = two_relays(Mute).await;
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), secrets.clone()).await.unwrap();
        let doors = if doors { vec![Door::to(&plain_url).await, Door::to(&odd_url).await] } else { Vec::new() };
        let me = match doors.as_slice() {
            [a, b] => crate::testing::log_in_protected(&rt, &[&a.url, &b.url]).await.pubkey,
            _ => crate::testing::log_in_protected(&rt, &[&plain_url, &odd_url]).await.pubkey,
        };
        connected(&*rt.relays().pool().await).await;
        quick(&rt);
        (Self { _relays: (plain, odd), plain_url, odd_url, mute, dir, secrets, rt, me }, doors)
    }

    /// The app closed and opened again: the session of the account
    /// starts with the runtime.
    async fn restarted(mut self) -> Self {
        self.rt.shutdown().await;
        self.rt = MessengerRuntime::start(MessengerConfig::new(self.dir.path().join("messenger")), self.secrets.clone()).await.unwrap();
        quick(&self.rt);
        self.rt.refresh_signer().await.unwrap();
        assert_eq!(self.rt.session_pubkey().await, Some(self.me.clone()));
        connected(&*self.rt.relays().pool().await).await;
        self
    }
}

/// The questions asked behind come soon: a bound on the wait of a test,
/// nothing it asserts.
fn quick(rt: &MessengerRuntime) {
    rt.pq.set_word_gaps(Duration::from_millis(100), Duration::from_millis(300), Duration::from_millis(600));
}

fn refused_for_the_peer<T: std::fmt::Debug>(r: &Result<T>) -> bool {
    matches!(r, Err(MessengerError::Invalid(code)) if code == messenger_dm::PEER_KEY_UNKNOWN)
}

/// `who`, a client without the layer, wrote `envelope` to `to`: on the relay `url`.
async fn wrote_as(url: &str, who: &Keys, to: &PubKey, envelope: &messenger_core::Envelope) {
    let now = SystemClock.now().secs();
    let w = messenger_dm::wrap::wrap_as_to(who, to, &envelope.encode(), now, None, messenger_dm::wrap::Wake::Peer, &messenger_dm::SealTo::classic()).unwrap();
    let pool = pool_on(url).await;
    assert!(pool.send(Outbound::PublishOwn { event: w.to_peer.clone() }).await.unwrap().is_delivered());
    pool.shutdown().await;
}

/// How many wraps for `peer` were put in the outbox of `rt`, whether
/// they left since or not.
async fn queued_for(rt: &MessengerRuntime, peer: &PubKey) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM msg_outbox WHERE outbound_json LIKE ?").bind(format!("%{}%", peer.as_hex())).fetch_one(rt.store().pool()).await.unwrap()
}

/// The message `text` of `peer`, once this device read it and queued
/// its receipt (the one note the app sends for it by itself, behind the
/// handler: counted before a command, so that what the command queued is
/// told from it).
async fn read(rt: &MessengerRuntime, peer: &PubKey, text: &str) -> messenger_dm::MessageView {
    until("the message of the peer", || async { message_of(rt, peer, text).await.is_some() }).await;
    until("its receipt in the outbox", || async { queued_for(rt, peer).await > 0 }).await;
    message_of(rt, peer, text).await.unwrap()
}

/// A reaction says what I think of a message: refused before it is put
/// on the message here, then put and queued.
#[tokio::test]
async fn a_reaction_waits_for_the_word_of_the_relays() {
    let s = Stand::new().await;
    let bob = Keys::generate();
    let peer = pk(&bob);
    s.mute.store(true, SeqCst);
    friends(&s.rt, &peer).await;
    wrote_as(&s.plain_url, &bob, &s.me, &messenger_core::Envelope::text("lunch?")).await;
    let m = read(&s.rt, &peer, "lunch?").await;
    let mut ui = s.rt.ui_events();
    let queued = queued_for(&s.rt, &peer).await;

    let refused = s.rt.dm_react(&m.id, "👍").await;
    assert!(refused_for_the_peer(&refused), "{refused:?}");
    assert!(s.rt.dm().message(&m.id).await.unwrap().unwrap().reactions.is_empty(), "no reaction is put");
    assert_eq!(queued_for(&s.rt, &peer).await, queued, "no reaction waits to leave");

    s.mute.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": peer.as_hex(), "key": false }));
    let put = s.rt.dm_react(&m.id, "👍").await.unwrap();
    assert_eq!(put.reactions.len(), 1);
    assert!(queued_for(&s.rt, &peer).await > queued, "the reaction leaves");
    s.rt.shutdown().await;
}

/// The data of a button of a bot: refused before the press is marked.
#[tokio::test]
async fn a_pressed_button_waits_for_the_word_of_the_relays() {
    let s = Stand::new().await;
    let bot = Keys::generate();
    let peer = pk(&bot);
    s.mute.store(true, SeqCst);
    friends(&s.rt, &peer).await;
    let kb = messenger_core::keyboard::Keyboard { rows: vec![vec![messenger_core::keyboard::Button::data("Allow", "a:78fe6469")]] };
    wrote_as(&s.plain_url, &bot, &s.me, &messenger_core::Envelope::text("Open wttr.in?").with_kb(Some(&kb))).await;
    let m = read(&s.rt, &peer, "Open wttr.in?").await;
    s.rt.profiles().apply_event(&peer, Timestamp(SystemClock.now().secs()), r#"{"name":"Bot","bot":true}"#).await.unwrap();
    let mut ui = s.rt.ui_events();
    let queued = queued_for(&s.rt, &peer).await;

    let refused = s.rt.dm_press(&m.id, "a:78fe6469").await;
    assert!(refused_for_the_peer(&refused), "{refused:?}");
    assert!(s.rt.dm().message(&m.id).await.unwrap().unwrap().pressed.is_none(), "no press is marked");
    assert_eq!(queued_for(&s.rt, &peer).await, queued, "no press waits to leave");

    s.mute.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": peer.as_hex(), "key": false }));
    let pressed = s.rt.dm_press(&m.id, "a:78fe6469").await.unwrap();
    assert_eq!(pressed.pressed.as_ref().map(|p| p.d.as_str()), Some("a:78fe6469"));
    assert!(queued_for(&s.rt, &peer).await > queued, "the press leaves");
    s.rt.shutdown().await;
}

/// An accept that carries the secret of an invitation: refused before
/// the request is kept.
#[tokio::test]
async fn an_accept_with_an_invitation_waits_for_the_word_of_the_relays() {
    let s = Stand::new().await;
    let host = pk(&Keys::generate());
    s.mute.store(true, SeqCst);
    let mut ui = s.rt.ui_events();
    let rows = messenger_store::messages::count_all(s.rt.store()).await.unwrap();

    let refused = s.rt.dm_request(host.as_hex(), Some("AAECAwQFBgcICQoLDA0O_w"), None).await;
    assert!(refused_for_the_peer(&refused), "{refused:?}");
    assert_eq!(messenger_store::messages::count_all(s.rt.store()).await.unwrap(), rows, "no signal is kept");
    assert!(!waits_for(&s.rt, &host).await, "nothing for the host waits to leave");

    s.mute.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": host.as_hex(), "key": false }));
    assert_eq!(s.rt.dm_request(host.as_hex(), Some("AAECAwQFBgcICQoLDA0O_w"), None).await.unwrap().mode, "request_sent");
    assert!(waits_for(&s.rt, &host).await || !wraps_on(&s.plain_url, &host).await.is_empty(), "the accept leaves");
    s.rt.shutdown().await;
}

/// An edit and a taking back of a message that went under NIP-44 by the
/// word of the relays, a day later (the word kept is too old) and in a
/// session in which one relay is silent: each is refused and changes
/// nothing, and goes once the relays said again that there is no record.
#[tokio::test]
async fn an_edit_and_a_taking_back_wait_for_the_word_of_the_relays() {
    let s = Stand::new().await;
    let peer = pk(&Keys::generate());
    friends(&s.rt, &peer).await;
    let sent = s.rt.dm_send_text(peer.as_hex(), "a draft", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("classical"), "the relays said that the peer has no record");
    // More than an hour went by, and the app was closed.
    let slot = format!("{KEY_NONE}{}", peer.as_hex());
    settings::set(s.rt.store(), &slot, &(now() - ASK_GAP_SECS - 1).to_string()).await.unwrap();
    s.mute.store(true, SeqCst);
    let s = s.restarted().await;
    let mut ui = s.rt.ui_events();
    let as_it_was = || async {
        let m = s.rt.dm().message(&sent.id).await.unwrap().unwrap();
        (m.text.clone(), m.edited_at, m.deleted)
    };

    let refused = s.rt.dm_edit(&sent.id, "the last word").await;
    assert!(refused_for_the_peer(&refused), "{refused:?}");
    let refused = s.rt.dm_delete(&sent.id, true).await;
    assert!(refused_for_the_peer(&refused), "{refused:?}");
    assert_eq!(as_it_was().await, (Some("a draft".to_string()), None, false), "neither changed the message");

    s.mute.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": peer.as_hex(), "key": false }));
    let edited = s.rt.dm_edit(&sent.id, "the last word").await.unwrap();
    assert_eq!(edited.text.as_deref(), Some("the last word"));
    s.rt.dm_delete(&sent.id, true).await.unwrap();
    assert!(s.rt.dm().message(&sent.id).await.unwrap().is_none_or(|m| m.deleted), "taken back");
    s.rt.shutdown().await;
}

/// The wraps for `peer` in the outbox of `rt`: whether each is in the
/// hybrid form.
pub(crate) async fn queued_wraps(rt: &MessengerRuntime, peer: &PubKey) -> Vec<bool> {
    fn wrap_of(v: &serde_json::Value) -> Option<&str> {
        match v {
            serde_json::Value::Object(o) if o.get("kind").and_then(|k| k.as_u64()) == Some(1059) => o.get("content").and_then(|c| c.as_str()),
            serde_json::Value::Object(o) => o.values().find_map(wrap_of),
            serde_json::Value::Array(a) => a.iter().find_map(wrap_of),
            _ => None,
        }
    }
    let rows: Vec<String> = sqlx::query_scalar("SELECT outbound_json FROM msg_outbox WHERE outbound_json LIKE ?").bind(format!("%{}%", peer.as_hex())).fetch_all(rt.store().pool()).await.unwrap();
    rows.iter().map(|json| wrap_of(&serde_json::from_str(json).unwrap()).is_some_and(messenger_giftwrap::is_hybrid)).collect()
}

/// Row 138, round 4. The refusal is for a peer nothing is known of; a
/// key held asks nobody. The device of the app holds the key of its
/// peer and has no relay connected (both of its links fell and are not
/// taken up): the message is kept and queued in the hybrid form, with no
/// question and no refusal, and leaves so when a relay is back.
#[tokio::test]
async fn a_message_to_a_key_held_is_kept_and_queued_hybrid_with_no_relay_connected() {
    let (s, doors) = Stand::behind_doors().await;
    let bob = Keys::generate();
    let peer = pk(&bob);
    let her_key = fresh_key();
    put(&s.plain_url, &record(&bob, &content(&her_key, 1), 1_000)).await;
    friends(&s.rt, &peer).await;
    assert_eq!(s.rt.pq_seal_key(&peer, true).await.unwrap(), Some(her_key), "the key of the peer is held");
    for door in &doors {
        door.set_open(false);
        door.cut();
    }
    until("no relay is connected", || async { s.rt.relays().pool().await.status().await.relays.iter().all(|r| r.state != RelayState::Connected) }).await;
    let before = ids(&wraps_on(&s.plain_url, &peer).await);

    let sent = s.rt.dm_send_text(peer.as_hex(), "see you at eight", None).await.unwrap();
    assert_eq!(sent.seal.as_deref(), Some("hybrid"));
    assert!(message_of(&s.rt, &peer, "see you at eight").await.is_some(), "the message is kept");
    let queued = queued_wraps(&s.rt, &peer).await;
    assert!(!queued.is_empty() && queued.iter().all(|hybrid| *hybrid), "it waits in the outbox, in the hybrid form: {queued:?}");
    assert!(wraps_since(&s.plain_url, &peer, &before).await.is_empty(), "no relay took it yet");

    for door in &doors {
        door.set_open(true);
    }
    until("the wrap on the relay", || async { !wraps_since(&s.plain_url, &peer, &before).await.is_empty() }).await;
    assert!(wraps_since(&s.plain_url, &peer, &before).await.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "it left as it was queued");
    s.rt.shutdown().await;
}

/// No blob is read back in these tests.
struct NoFetch;

#[async_trait::async_trait]
impl messenger_media::download::BlobFetcher for NoFetch {
    async fn fetch(&self, _url: &str, _max: u64) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// A file: the record of the peer lies on the relay that is silent, so
/// the file is refused before anything of it is uploaded, kept or
/// queued; once the relay brought the key, the file is uploaded and its
/// message leaves in the hybrid form.
#[tokio::test]
async fn a_file_waits_for_the_word_of_the_relays() {
    let mut s = Stand::new().await;
    let backend = messenger_media::MemoryBackend::new("https://mem.example/a");
    s.rt.media = s.rt.media.clone().with_backend(Arc::new(backend.clone()), Arc::new(NoFetch));
    let bob = Keys::generate();
    let peer = pk(&bob);
    put(&s.odd_url, &record(&bob, &content(&fresh_key(), 1), 1_000)).await;
    s.mute.store(true, SeqCst);
    friends(&s.rt, &peer).await;
    let file = s.dir.path().join("notes.txt");
    std::fs::write(&file, vec![7u8; 4096]).unwrap();
    let mut ui = s.rt.ui_events();
    let rows = messenger_store::messages::count_all(s.rt.store()).await.unwrap();

    let refused = s.rt.dm_send_file(peer.as_hex(), &file, None, None, crate::PhotoQuality::Sd).await;
    assert!(refused_for_the_peer(&refused), "{refused:?}");
    assert!(s.rt.media.active_transfers().await.unwrap().is_empty(), "no upload was started");
    assert!(backend.is_empty(), "nothing reached the server");
    assert_eq!(messenger_store::messages::count_all(s.rt.store()).await.unwrap(), rows, "no row of it");
    assert_eq!(queued_for(&s.rt, &peer).await, 0, "nothing waits to leave");

    s.mute.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": peer.as_hex(), "key": true }));
    let placeholder = s.rt.dm_send_file(peer.as_hex(), &file, None, None, crate::PhotoQuality::Sd).await.unwrap();
    let transfer = placeholder.media.as_ref().and_then(|f| f["transfer_id"].as_str()).unwrap().to_string();
    until("the upload is done", || async { s.rt.media.transfer(&transfer).await.unwrap().unwrap().status == "done" }).await;
    assert!(!backend.is_empty(), "the file is on the server");
    until("the message of the file on the relay", || async { !wraps_on(&s.plain_url, &peer).await.is_empty() }).await;
    assert!(wraps_on(&s.plain_url, &peer).await.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to the peer under NIP-44");
    s.rt.shutdown().await;
}

/// A device of the app at home on `urls` ([`crate::testing::log_in_protected`]).
pub(crate) async fn protected_on(urls: &[&str]) -> (tempfile::TempDir, MessengerRuntime, PubKey) {
    protected_with(urls, crate::calls::CallBackends::of_build()).await
}

/// [`protected_on`] whose calls are made with `backends` (the fakes of
/// the testkit, in the tests of the calls).
pub(crate) async fn protected_with(urls: &[&str], backends: crate::calls::CallBackends) -> (tempfile::TempDir, MessengerRuntime, PubKey) {
    let dir = tempfile::tempdir().unwrap();
    let rt = MessengerRuntime::start_with_backends(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked()), backends).await.unwrap();
    let me = crate::testing::log_in_protected(&rt, urls).await.pubkey;
    connected(&*rt.relays().pool().await).await;
    quick(&rt);
    (dir, rt, me)
}

/// Two devices of the app and a private group. The owner is at home on
/// one relay, which can be made to refuse every question about key
/// records (`CLOSED`, where the mute one would hold everything of the
/// link behind the question); the other person is at home on that relay
/// and on a plain one, which holds no record of the owner.
struct Pair {
    _relays: (nostr_sdk::local_relay::LocalRelay, nostr_sdk::local_relay::LocalRelay),
    owners_url: String,
    refusing: Arc<AtomicBool>,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
    owner: MessengerRuntime,
    owner_key: PubKey,
    other: MessengerRuntime,
    other_key: PubKey,
    group: String,
    link: String,
}

impl Pair {
    async fn new() -> Self {
        let (plain, plain_url, odd, odd_url, refusing) = two_relays(Refusing).await;
        let (owner_dir, owner, owner_key) = protected_on(&[&odd_url]).await;
        let (other_dir, other, other_key) = protected_on(&[&plain_url, &odd_url]).await;
        let g = owner.group_create(crate::GroupKind::Private, "Team", "", true, None).await.unwrap();
        let link = g.link.clone().expect("the owner may share the link");
        Self { _relays: (plain, odd), owners_url: odd_url, refusing, _dirs: (owner_dir, other_dir), owner, owner_key, other, other_key, group: g.id, link }
    }

    async fn shutdown(self) {
        self.owner.shutdown().await;
        self.other.shutdown().await;
    }
}

fn refused_as<T: std::fmt::Debug>(r: &Result<T>, code: &str) -> bool {
    matches!(r, Err(MessengerError::Invalid(c)) if c == code)
}

/// A request to be let into a private group by its link carries what
/// the person wrote, to the managers of the group. The relay that holds
/// the record of the owner refuses the question: the command of the app
/// is refused, no group is kept here and nothing waits to leave. The
/// relay answers, the page is told, and the request given again reaches
/// the owner in the hybrid form.
#[tokio::test]
async fn a_request_to_join_a_group_by_its_link_waits_for_the_word_of_the_relays() {
    let p = Pair::new().await;
    let mut ui = p.other.ui_events();

    p.refusing.store(true, SeqCst);
    let refused = p.other.group_open_link(&p.link, "let me in").await;
    assert!(refused_as(&refused, messenger_dm::PEER_KEY_UNKNOWN), "{refused:?}");
    assert!(p.other.group_list().await.unwrap().is_empty(), "no group is kept");
    assert!(!waits_for(&p.other, &p.owner_key).await, "nothing for the owner waits to leave");

    p.refusing.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": p.owner_key.as_hex(), "key": true }));
    p.other.group_open_link(&p.link, "let me in").await.unwrap();
    until("the owner hears the request", || async { !p.owner.group_get(&p.group).await.unwrap().requests.is_empty() }).await;
    let to_owner = wraps_on(&p.owners_url, &p.owner_key).await;
    assert!(!to_owner.is_empty() && to_owner.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to the owner under NIP-44");
    p.shutdown().await;
}

/// The approval of a request hands the keys of the group to somebody
/// the owner may hold no key of. The asker holds the key of the owner
/// and asks while the relay of the owner refuses the questions about
/// key records, so the owner hears the request and knows no key of the
/// asker: the approval is refused, the request stays as it was and
/// nobody is let in. The relay answers, the page is told, and the
/// approval given again lets the asker in, every wrap to them hybrid.
#[tokio::test]
async fn the_approval_of_a_request_waits_for_the_word_of_the_relays() {
    let p = Pair::new().await;
    assert!(p.other.pq_seal_key(&p.owner_key, true).await.unwrap().is_some(), "the asker holds the key of the owner");
    p.refusing.store(true, SeqCst);
    p.other.group_open_link(&p.link, "let me in").await.unwrap();
    until("the owner hears the request", || async { !p.owner.group_get(&p.group).await.unwrap().requests.is_empty() }).await;
    let mut ui = p.owner.ui_events();

    let refused = p.owner.group_answer_request(&p.group, p.other_key.as_hex(), true).await;
    assert!(refused_as(&refused, messenger_dm::PEER_KEY_UNKNOWN), "{refused:?}");
    let g = p.owner.group_get(&p.group).await.unwrap();
    assert!(!g.requests.is_empty(), "the request waits as it was");
    assert!(g.members.iter().all(|m| m.pubkey != p.other_key.as_hex()), "nobody is let in");
    assert!(!waits_for(&p.owner, &p.other_key).await, "nothing for the asker waits to leave");

    p.refusing.store(false, SeqCst);
    assert_eq!(peer_word_told(&mut ui).await, serde_json::json!({ "peer": p.other_key.as_hex(), "key": true }));
    p.owner.group_answer_request(&p.group, p.other_key.as_hex(), true).await.unwrap();
    until("the asker is in", || async { p.other.group_get(&p.group).await.is_ok_and(|g| g.membership == "joined") }).await;
    let to_asker = wraps_on(&p.owners_url, &p.other_key).await;
    assert!(!to_asker.is_empty() && to_asker.iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)), "nothing to the asker under NIP-44");
    p.shutdown().await;
}
