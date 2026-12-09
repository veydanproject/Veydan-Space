// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Scenarios of a keeper whose secrets are gone from the secret store of
//! its device (internal/communities-wire.md §15, «Секреты хранителя
//! потеряны»): the vault reset of 5.2.4 emptied every box, the lock's
//! give-up removes the values nothing at hand reads. The keeper is not kept
//! there any more; everything else of the device goes on, and the owner
//! recovers the keeper on that same device.

use crate::db;
use crate::op::{History, JoinMode};
use crate::secrets;
use crate::service::{NewChannel, MEMBERSHIP_JOINED};
use crate::state::SCOPE_EVERYONE;
use crate::testkit::{Fault, Node, World, H1, H2};
use crate::wire::KIND_EPOCH;
use messenger_core::{SecretStore, TextFormat};

fn new_channel(name: &str) -> NewChannel {
    NewChannel {
        name: name.into(),
        about: String::new(),
        picture: String::new(),
        join: JoinMode::Open,
        history: History::Open,
        relays: vec!["wss://r1.example".into(), "wss://r2.example".into()],
        storage: vec![H1.into(), H2.into()],
    }
}

async fn create(w: &World, owner: &Node, name: &str) -> String {
    let (cid, _) = owner.svc.create(&owner.keys, new_channel(name)).await.unwrap_or_else(|e| panic!("create: {e}"));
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

async fn post_texts(n: &Node, cid: &str) -> Vec<String> {
    let mut t: Vec<String> = db::content::posts(n.svc.db(), cid, None, 100).await.unwrap_or_default().into_iter().filter_map(|p| p.text).collect();
    t.sort();
    t
}

async fn post(w: &World, n: &Node, cid: &str, text: &str, all: &[&Node]) {
    n.svc.send_post(&n.keys, cid, text, TextFormat::Plain).await.unwrap_or_else(|e| panic!("post: {e}"));
    w.pump(all).await;
}

async fn tick(n: &Node) {
    n.svc.tick().await.unwrap_or_else(|e| panic!("tick: {e}"));
}

/// Whether this device runs the keeper of the channel now.
async fn keeps(n: &Node, cid: &str) -> bool {
    n.svc.keeper(cid).await.ok().flatten().is_some()
}

async fn lost(n: &Node, cid: &str) -> bool {
    n.svc.keeper_lost(cid).await.unwrap_or_else(|e| panic!("lost: {e}"))
}

/// The names of the secret store of `n` that hold something of the channel.
fn names_of(n: &Node, cid: &str) -> Vec<String> {
    let mut names: Vec<String> = n.secrets.dump().into_keys().filter(|k| k.contains(cid)).collect();
    names.sort();
    names
}

/// The values of the box `communities` of `n` named are gone, as the lock
/// leaves them: a value that went is missing, not unreadable. Then the app
/// starts again (the update after 5.2.4, the next start after a give-up):
/// no keeper is held in memory.
async fn lose(n: &Node, names: &[String]) {
    for name in names {
        n.secrets.delete(name).await.unwrap_or_else(|e| panic!("delete {name}: {e}"));
    }
    n.svc.unload_keepers().await;
}

/// The owner's only device keeps a channel with one reader, and its keeper
/// published a snapshot that names them.
async fn kept_channel(w: &World, name: &str) -> (Node, Node, String) {
    let a = w.node().await;
    let cid = create(w, &a, name).await;
    let r = w.node().await;
    join_by_link(w, &a, &r, &cid, &[&a, &r]).await;
    assert_eq!(membership(&r, &cid).await, MEMBERSHIP_JOINED);
    w.clock.advance(600);
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    (a, r, cid)
}

/// (a), (c): every value of the channel gone from the box (the reset of
/// 5.2.4). The keeper is not kept here any more and says so; a gift wrap
/// to the device's own key is taken all the same: the owner joins another
/// person's channel and reads it.
#[tokio::test]
async fn a_keeper_whose_secrets_are_gone_holds_up_no_note_to_my_own_key() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    let names = names_of(&a, &cid);
    assert!(names.contains(&secrets::keeper_name(&cid)) && names.contains(&secrets::root_name(&cid)), "{names:?}");
    assert!(!lost(&a, &cid).await, "a keeper with its secrets is not lost");
    lose(&a, &names).await;
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    assert!(!keeps(&a, &cid).await, "not kept here any more");
    assert!(lost(&a, &cid).await, "the status says the secrets are lost");
    assert_eq!(a.svc.kept().await.unwrap_or_default(), vec![cid.clone()], "its rows stay for the recovery");
    // The device listens on: the subscriptions are built.
    assert!(a.svc.subscriptions(&a.keys).await.is_ok(), "the subscriptions of the device");
    // Another person's channel: its keeper's `channel.issue` comes to my key.
    let x = w.node().await;
    let other = create(&w, &x, "Theirs").await;
    join_by_link(&w, &x, &a, &other, &[&x, &a, &r]).await;
    assert_eq!(membership(&a, &other).await, MEMBERSHIP_JOINED, "the issue to my key was taken: {:?}", a.errors());
    post(&w, &x, &other, "to everyone", &[&x, &a, &r]).await;
    assert_eq!(post_texts(&a, &other).await, ["to everyone"]);
    assert!(a.errors().is_empty(), "{:?}", a.errors());
}

/// (b): two channels kept on one device, the secrets of one gone. The
/// other one's keeper takes the joins that come to my inbox and runs its
/// turns.
#[tokio::test]
async fn a_lost_keeper_holds_up_no_other_channel_kept_on_the_device() {
    let w = World::new();
    let (a, r, lost_cid) = kept_channel(&w, "Lost").await;
    let kept_cid = create(&w, &a, "Kept").await;
    join_by_link(&w, &a, &r, &kept_cid, &[&a, &r]).await;
    lose(&a, &names_of(&a, &lost_cid)).await;
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    assert!(lost(&a, &lost_cid).await);
    assert!(!lost(&a, &kept_cid).await && keeps(&a, &kept_cid).await, "the other keeper is not affected");
    // A newcomer's join goes to my inbox (the owner's key), past the keeper
    // that lost its secrets.
    let n = w.node().await;
    join_by_link(&w, &a, &n, &kept_cid, &[&a, &r, &n]).await;
    assert_eq!(membership(&n, &kept_cid).await, MEMBERSHIP_JOINED, "let in by the other keeper: {:?}", a.errors());
    post(&w, &a, &kept_cid, "still kept", &[&a, &r, &n]).await;
    assert_eq!(post_texts(&n, &kept_cid).await, ["still kept"]);
    // Its turns run: an epoch asked for now is published and read.
    let before = db::keys::newest_epoch(n.svc.db(), &kept_cid).await.unwrap_or(0);
    assert!(a.svc.rotate_now(&kept_cid).await.unwrap_or(false));
    w.clock.advance(60);
    tick(&a).await;
    w.pump(&[&a, &r, &n]).await;
    assert!(db::keys::newest_epoch(n.svc.db(), &kept_cid).await.unwrap_or(0) > before, "a new epoch of the other channel");
    // A take on the device that keeps it with its secrets is refused as before.
    let err = a.svc.keeper_take(&a.keys, &kept_cid, true).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(err.contains("this device keeps the channel"), "{err}");
    assert!(a.errors().is_empty(), "{:?}", a.errors());
}

/// (d): the owner's only device recovers the keeper whose secrets are gone,
/// by the emergency of wire §15 as the app's command runs it: a new keeper
/// key and root, the next series in the journal signed by the owner, a new
/// bundle to every reader, and the readers read on. Nobody else may.
#[tokio::test]
async fn the_owner_recovers_a_keeper_whose_secrets_are_gone_on_the_same_device() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    let old_series = a.svc.log(&cid).await.ok().flatten().and_then(|l| l.state().keeper().cloned()).unwrap_or_else(|| panic!("keeper"));
    lose(&a, &names_of(&a, &cid)).await;
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    assert!(lost(&a, &cid).await);
    // A reader may not recover it.
    let err = r.svc.keeper_take(&r.keys, &cid, true).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(err.contains("not permitted"), "{err}");
    // The owner does, as `channel_keeper_take` with `emergency` runs it.
    let pump = async {
        for _ in 0..40 {
            a.sync().await;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    let (taken, ()) = tokio::join!(a.svc.keeper_take_at_head(&a.keys, &cid, true, false, std::time::Duration::from_secs(20)), pump);
    taken.unwrap_or_else(|e| panic!("take: {e}"));
    w.pump(&[&a, &r]).await;
    assert!(keeps(&a, &cid).await, "kept here again");
    assert!(!lost(&a, &cid).await);
    assert!(a.svc.keeper_take_status(&cid).await.ok().flatten().is_none(), "no take waits");
    // The next series, in the journal of the reader too: the owner's
    // operation, the new keeper key, the owner's inbox.
    let series = r.svc.log(&cid).await.ok().flatten().and_then(|l| l.state().keeper().cloned()).unwrap_or_else(|| panic!("keeper"));
    assert_eq!(series.serial, old_series.serial + 1);
    assert_ne!(series.pubkey, old_series.pubkey);
    assert_eq!(series.inbox(), &a.me);
    let kk = secrets::keeper_keys(a.svc.env.secrets.as_ref(), &cid).await.ok().flatten().unwrap_or_else(|| panic!("a keeper key"));
    assert_eq!(kk.public_key().to_hex(), series.pubkey.as_hex());
    assert!(secrets::root(a.svc.env.secrets.as_ref(), &cid).await.ok().flatten().is_some(), "a new root");
    assert_eq!(secrets::root_serial(a.svc.env.secrets.as_ref(), &cid).await.unwrap_or(0), series.serial);
    // The reader got a bundle of the emergency generation, and the epochs of
    // the series under the new key.
    let bundles = db::keys::bundles(r.svc.db(), &cid, SCOPE_EVERYONE).await.unwrap_or_default();
    assert!(bundles.iter().any(|(_, _, emergency)| *emergency), "{bundles:?}");
    let signers: Vec<(u32, String)> = w
        .relay
        .of_kind(KIND_EPOCH)
        .iter()
        .filter_map(|e| Some((e["tags"].as_array()?.iter().find(|t| t[0] == "n")?[1].as_str()?.parse().ok()?, e["pubkey"].as_str()?.to_string())))
        .collect();
    assert!(signers.iter().any(|(n, s)| *n == series.from_epoch && *s == series.pubkey.as_hex()), "{signers:?}");
    assert_eq!(db::keys::newest_epoch(r.svc.db(), &cid).await.unwrap_or(0), series.from_epoch);
    post(&w, &a, &cid, "after the reset", &[&a, &r]).await;
    assert_eq!(post_texts(&r, &cid).await, ["after the reset"]);
    // Its turns run on: an epoch asked for now reaches the reader.
    let before = db::keys::newest_epoch(r.svc.db(), &cid).await.unwrap_or(0);
    assert!(a.svc.rotate_now(&cid).await.unwrap_or(false));
    w.clock.advance(60);
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    assert!(db::keys::newest_epoch(r.svc.db(), &cid).await.unwrap_or(0) > before, "a new epoch after the recovery");
    assert!(r.errors().is_empty(), "{:?}", r.errors());
    // The one trace an emergency leaves on any device of the owner, this one
    // or another (B in `scenarios3`): its note of keys to my other devices
    // goes before my member side holds the new bundle, and its old bundle
    // is refused when the copy comes back.
    assert!(a.errors().iter().all(|e| e.contains("issued before an emergency")), "{:?}", a.errors());
}

/// A keeper key kept and the root gone (the lock's give-up takes only what
/// nothing at hand reads, and the root may sit under another key than the
/// keeper's): the rows do not add up without it, and the keeper failed the
/// same way. Not kept here meanwhile; my other device's `own.channel_keys`
/// brings the root back, and the keeper runs again by itself.
#[tokio::test]
async fn a_keeper_whose_root_came_back_from_my_other_device_runs_again() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    let b = w.device(a.keys.clone()).await;
    w.pump(&[&a, &b, &r]).await;
    assert!(b.svc.holds_root(&cid).await.unwrap_or(false), "B holds the root");
    lose(&a, &[secrets::root_name(&cid), secrets::root_serial_name(&cid)]).await;
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    assert!(secrets::keeper_keys(a.svc.env.secrets.as_ref(), &cid).await.ok().flatten().is_some(), "the keeper key stays");
    assert!(lost(&a, &cid).await, "without the root its rows do not add up");
    // B's note of keys, with the root, to my own inbox.
    let state = b.svc.log(&cid).await.ok().flatten().map(|l| l.state().clone()).unwrap_or_else(|| panic!("journal"));
    b.svc.member(&b.keys).send_own_keys(&state, w.clock.now()).await.unwrap_or_else(|e| panic!("own keys: {e}"));
    w.pump(&[&a, &b, &r]).await;
    assert!(a.svc.holds_root(&cid).await.unwrap_or(false), "the root came back: {:?}", a.errors());
    w.clock.advance(crate::service::LOST_RECHECK_SECS);
    assert!(keeps(&a, &cid).await, "the keeper runs again");
    assert!(!lost(&a, &cid).await);
    let n = w.node().await;
    join_by_link(&w, &a, &n, &cid, &[&a, &b, &r, &n]).await;
    assert_eq!(membership(&n, &cid).await, MEMBERSHIP_JOINED, "let in again");
    assert!(a.errors().is_empty(), "{:?}", a.errors());
}

/// A plain take of the keeper («Сделать хранителем это устройство») on the
/// device whose keeper lost its secrets is the emergency: the keeper before
/// is this device, and nothing of it can be handed over or waited for.
#[tokio::test]
async fn a_take_on_the_device_that_lost_the_keeper_is_an_emergency() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    lose(&a, &names_of(&a, &cid)).await;
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    a.svc.keeper_take(&a.keys, &cid, false).await.unwrap_or_else(|e| panic!("take: {e}"));
    assert!(a.svc.keeper_take_status(&cid).await.ok().flatten().is_none(), "no handover is waited for");
    assert!(keeps(&a, &cid).await && !lost(&a, &cid).await);
    assert!(!a.svc.keeper_handing(&cid).await.unwrap_or(true), "it hands nothing over to itself");
    w.pump(&[&a, &r]).await;
    let bundles = db::keys::bundles(r.svc.db(), &cid, SCOPE_EVERYONE).await.unwrap_or_default();
    assert!(bundles.iter().any(|(_, _, emergency)| *emergency), "{bundles:?}");
    post(&w, &a, &cid, "taken back", &[&a, &r]).await;
    assert_eq!(post_texts(&r, &cid).await, ["taken back"]);
}

/// The keeper lost its secrets on A, and the owner takes it over on B: A
/// cannot hand its state over (the note is signed by the key that is gone),
/// so it lets its rows go at once instead of trying for ever, and B recovers
/// the keeper by the emergency once its wait is long.
#[tokio::test]
async fn a_keeper_of_a_past_series_whose_secrets_are_gone_lets_its_rows_go() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    let b = w.device(a.keys.clone()).await;
    w.pump(&[&a, &b, &r]).await;
    lose(&a, &names_of(&a, &cid)).await;
    tick(&a).await;
    w.pump(&[&a, &b, &r]).await;
    assert!(lost(&a, &cid).await);
    b.svc.keeper_take(&b.keys, &cid, false).await.unwrap_or_else(|e| panic!("take: {e}"));
    w.pump(&[&a, &b, &r]).await;
    w.clock.advance(60);
    tick(&a).await;
    w.pump(&[&a, &b, &r]).await;
    assert!(db::keeper::keeper(a.svc.db(), &cid).await.ok().flatten().is_none(), "A's rows are gone");
    assert!(!a.svc.keeper_handing(&cid).await.unwrap_or(true) && !lost(&a, &cid).await, "A neither hands over nor keeps");
    assert!(b.svc.keeper_take_status(&cid).await.ok().flatten().is_some(), "B still waits");
    b.svc.keeper_take(&b.keys, &cid, true).await.unwrap_or_else(|e| panic!("emergency: {e}"));
    w.pump(&[&a, &b, &r]).await;
    assert!(keeps(&b, &cid).await);
    post(&w, &b, &cid, "from B", &[&a, &b, &r]).await;
    assert_eq!(post_texts(&r, &cid).await, ["from B"]);
    assert!(r.errors().is_empty(), "{:?}", r.errors());
}

/// An emergency on the device that lost the keeper, stopped after its
/// `keeper` operation went out (the row says emergency, the new keeper key
/// is in the store under the same name as the lost one, the old rows are
/// still here): the turns meanwhile hand nothing over to this very device
/// and take nothing away, and the take asked again goes on to its end.
#[tokio::test]
async fn an_emergency_stopped_half_way_on_the_device_that_lost_the_keeper_is_resumed() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    lose(&a, &names_of(&a, &cid)).await;
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    let last = a.svc.log(&cid).await.ok().flatten().and_then(|l| l.state().keeper().cloned()).unwrap_or_else(|| panic!("keeper"));
    let kk = nostr::key::Keys::generate();
    let pubkey = messenger_core::PubKey::parse(&kk.public_key().to_hex()).unwrap_or_else(|| panic!("key"));
    let from_epoch = a.svc.next_series_epoch(&cid, last.from_epoch).await.unwrap_or_else(|e| panic!("{e}"));
    secrets::put_keeper_keys(a.svc.env.secrets.as_ref(), &cid, &kk).await.unwrap_or_else(|e| panic!("{e}"));
    let take = db::handover::TakeRow {
        community_id: cid.clone(),
        keeper_pubkey: pubkey.as_hex().to_string(),
        serial: i64::from(last.serial + 1),
        from_epoch: i64::from(from_epoch),
        mode: db::handover::MODE_EMERGENCY.into(),
        started_at: w.clock.now(),
    };
    db::handover::put_take(a.svc.db(), &take).await.unwrap_or_else(|e| panic!("{e}"));
    let body = crate::op::OpBody::Keeper { pubkey, serial: last.serial + 1, from_epoch, inbox: Some(a.me.clone()) };
    a.svc.act(&a.keys, &cid, body).await.unwrap_or_else(|e| panic!("keeper op: {e}"));
    for _ in 0..2 {
        w.clock.advance(60);
        tick(&a).await;
        w.pump(&[&a, &r]).await;
    }
    assert!(!a.svc.keeper_handing(&cid).await.unwrap_or(true), "nothing handed over to itself");
    let held = secrets::keeper_keys(a.svc.env.secrets.as_ref(), &cid).await.ok().flatten().map(|k| k.public_key().to_hex());
    assert_eq!(held, Some(kk.public_key().to_hex()), "the new series' key stays");
    a.svc.keeper_take(&a.keys, &cid, true).await.unwrap_or_else(|e| panic!("resumed: {e}"));
    w.pump(&[&a, &r]).await;
    assert!(keeps(&a, &cid).await);
    post(&w, &a, &cid, "resumed", &[&a, &r]).await;
    assert_eq!(post_texts(&r, &cid).await, ["resumed"]);
}

/// A keeper key under the name of the lost one that is not the key its
/// rows name (a take on this device stopped before its operation went out)
/// is no key of this keeper: it is not loaded with it, and signs nothing.
#[tokio::test]
async fn a_key_of_another_series_under_the_keepers_name_is_not_its_key() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    lose(&a, &[secrets::keeper_name(&cid)]).await;
    let stray = nostr::key::Keys::generate();
    secrets::put_keeper_keys(a.svc.env.secrets.as_ref(), &cid, &stray).await.unwrap_or_else(|e| panic!("{e}"));
    let epochs = w.relay.of_kind(KIND_EPOCH).len();
    assert!(a.svc.rotate_now(&cid).await.unwrap_or(false));
    w.clock.advance(60);
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    assert!(!keeps(&a, &cid).await && lost(&a, &cid).await, "not loaded with a key its rows do not name");
    assert_eq!(w.relay.of_kind(KIND_EPOCH).len(), epochs, "no epoch signed by the stray key");
}

/// An emergency on the device that lost the keeper, stopped between its
/// rows and the rest of its secrets (the lock closed under the write of the
/// keeper key): the root of the series was put away before any row derived
/// from it, so the take asked again finds rows and root of one series and
/// ends there — no second series burnt, the readers read on.
#[tokio::test]
async fn an_emergency_stopped_between_its_rows_and_its_secrets_ends_on_the_same_device() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    lose(&a, &names_of(&a, &cid)).await;
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    // The first write of the keeper key passes (the take), the one that ends
    // the rows of the emergency fails.
    a.secrets.fail_write(&secrets::keeper_name(&cid), 1, Fault::Locked);
    let err = a.svc.keeper_take(&a.keys, &cid, true).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(!err.is_empty(), "the first run stopped half-way");
    let series = a.svc.log(&cid).await.ok().flatten().and_then(|l| l.state().keeper().cloned()).unwrap_or_else(|| panic!("keeper"));
    a.svc.keeper_take(&a.keys, &cid, true).await.unwrap_or_else(|e| panic!("asked again: {e}"));
    w.pump(&[&a, &r]).await;
    assert!(keeps(&a, &cid).await && !lost(&a, &cid).await, "kept here: {:?}", a.errors());
    let now = a.svc.log(&cid).await.ok().flatten().and_then(|l| l.state().keeper().cloned()).unwrap_or_else(|| panic!("keeper"));
    assert_eq!(now.serial, series.serial, "no second series");
    assert_eq!(secrets::root_serial(a.svc.env.secrets.as_ref(), &cid).await.unwrap_or(0), series.serial);
    post(&w, &a, &cid, "after the stop", &[&a, &r]).await;
    assert_eq!(post_texts(&r, &cid).await, ["after the stop"]);
}

/// The same stop on the owner's other device, which still holds the root of
/// the lost keeper (`own.channel_keys`): the keeper it ends with runs on the
/// new root of its series, never on the one the lost device holds.
#[tokio::test]
async fn an_emergency_stopped_half_way_on_my_other_device_never_runs_on_the_root_before() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    let b = w.device(a.keys.clone()).await;
    w.pump(&[&a, &b, &r]).await;
    let before = secrets::root(b.svc.env.secrets.as_ref(), &cid).await.ok().flatten().unwrap_or_else(|| panic!("B holds the root"));
    b.secrets.fail_write(&secrets::keeper_name(&cid), 1, Fault::Locked);
    let err = b.svc.keeper_take(&b.keys, &cid, true).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(!err.is_empty(), "the first run stopped half-way");
    let series = b.svc.log(&cid).await.ok().flatten().and_then(|l| l.state().keeper().cloned()).unwrap_or_else(|| panic!("keeper"));
    // Asked again, or the keeper loaded by a turn meanwhile.
    tick(&b).await;
    b.svc.keeper_take(&b.keys, &cid, true).await.unwrap_or_else(|e| panic!("asked again: {e}"));
    w.pump(&[&b, &r]).await;
    assert!(keeps(&b, &cid).await);
    let root = secrets::root(b.svc.env.secrets.as_ref(), &cid).await.ok().flatten().unwrap_or_else(|| panic!("a root"));
    assert!(root != before, "the keeper runs on the new root of its series");
    assert_eq!(secrets::root_serial(b.svc.env.secrets.as_ref(), &cid).await.unwrap_or(0), series.serial);
    post(&w, &b, &cid, "from B", &[&b, &r]).await;
    assert_eq!(post_texts(&r, &cid).await, ["from B"]);
}

/// The root back from my other device: the keeper runs again at once, not
/// after the wait a loss found has (`LOST_RECHECK_SECS`).
#[tokio::test]
async fn a_root_from_my_other_device_brings_the_keeper_back_at_once() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    let b = w.device(a.keys.clone()).await;
    w.pump(&[&a, &b, &r]).await;
    lose(&a, &[secrets::root_name(&cid), secrets::root_serial_name(&cid)]).await;
    tick(&a).await;
    assert!(lost(&a, &cid).await);
    let state = b.svc.log(&cid).await.ok().flatten().map(|l| l.state().clone()).unwrap_or_else(|| panic!("journal"));
    b.svc.member(&b.keys).send_own_keys(&state, w.clock.now()).await.unwrap_or_else(|e| panic!("own keys: {e}"));
    w.pump(&[&a, &b, &r]).await;
    assert!(!lost(&a, &cid).await && keeps(&a, &cid).await, "kept again with no wait");
}

/// A root put back by other means (a restore) and a take within the minute a
/// loss found is remembered: the take looks at the store again, and the
/// keeper that runs again is no reason for an emergency.
#[tokio::test]
async fn a_take_right_after_the_root_came_back_is_no_emergency() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    let root = secrets::root(a.svc.env.secrets.as_ref(), &cid).await.ok().flatten().unwrap_or_else(|| panic!("a root"));
    let serial = secrets::root_serial(a.svc.env.secrets.as_ref(), &cid).await.unwrap_or(0);
    lose(&a, &[secrets::root_name(&cid), secrets::root_serial_name(&cid)]).await;
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    assert!(lost(&a, &cid).await);
    let series = a.svc.log(&cid).await.ok().flatten().and_then(|l| l.state().keeper().cloned()).unwrap_or_else(|| panic!("keeper"));
    secrets::put_root_of(a.svc.env.secrets.as_ref(), &cid, &root, serial).await.unwrap_or_else(|e| panic!("{e}"));
    let err = a.svc.keeper_take(&a.keys, &cid, false).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(err.contains("this device keeps the channel"), "{err}");
    let now = a.svc.log(&cid).await.ok().flatten().and_then(|l| l.state().keeper().cloned()).unwrap_or_else(|| panic!("keeper"));
    assert_eq!(now.serial, series.serial, "no new series");
    assert!(keeps(&a, &cid).await);
}

/// A keeper whose key does not read for another reason than a loss: a value
/// under a replaced key waiting for its PIN (`Storage`), the lock closed
/// (`SecretsLocked`), a value that does not open (`Crypto`). None of these
/// is a loss — the keeper is not given up, and it runs again once the value
/// reads — and none holds up anything of the other channels: the device's
/// subscriptions, a gift wrap to my key, the other keeper kept here. Only a
/// wrap to the troubled keeper's own key waits for it, never taken for
/// foreign.
#[tokio::test]
async fn a_keeper_whose_key_does_not_read_is_not_lost_and_holds_up_nothing_else() {
    for fault in [Fault::Storage, Fault::Locked, Fault::Crypto] {
        let w = World::new();
        let (a, r, cid) = kept_channel(&w, "Troubled").await;
        let other = create(&w, &a, "Kept").await;
        join_by_link(&w, &a, &r, &other, &[&a, &r]).await;
        let kpk = db::keeper::keeper(a.svc.db(), &cid).await.ok().flatten().map(|k| k.keeper_pubkey).unwrap_or_else(|| panic!("a row"));
        a.secrets.fail_reads(&secrets::keeper_name(&cid), fault);
        a.svc.unload_keepers().await;
        tick(&a).await;
        w.pump(&[&a, &r]).await;
        assert!(!keeps(&a, &cid).await, "{fault:?}: not loaded");
        assert!(!lost(&a, &cid).await, "{fault:?}: not a loss");
        assert!(a.svc.subscriptions(&a.keys).await.is_ok(), "{fault:?}: the subscriptions of the device");
        // A wrap to the troubled keeper's own key: the error goes up, the
        // wrap is not marked foreign.
        let wrap = serde_json::json!({ "id": format!("{:064x}", 7), "kind": 1059, "pubkey": kpk, "created_at": w.clock.now(), "tags": [["p", kpk]], "content": "", "sig": "" });
        assert!(a.svc.on_wrap(&a.keys, &wrap).await.is_err(), "{fault:?}: the wrap to the keeper waits for it");
        assert!(!a.svc.foreign_wraps.lock().is_ok_and(|f| f.contains(&format!("{:064x}", 7))), "{fault:?}: not foreign");
        // Another person's channel: its issue comes to my key.
        let x = w.node().await;
        let theirs = create(&w, &x, "Theirs").await;
        join_by_link(&w, &x, &a, &theirs, &[&x, &a, &r]).await;
        assert_eq!(membership(&a, &theirs).await, MEMBERSHIP_JOINED, "{fault:?}: the issue to my key was taken");
        // The other keeper lets a newcomer in.
        let n = w.node().await;
        join_by_link(&w, &a, &n, &other, &[&a, &r, &n]).await;
        assert_eq!(membership(&n, &other).await, MEMBERSHIP_JOINED, "{fault:?}: let in by the other keeper");
        // The value reads again: the keeper runs, nothing to recover.
        a.secrets.heal(&secrets::keeper_name(&cid));
        assert!(keeps(&a, &cid).await && !lost(&a, &cid).await, "{fault:?}: kept again");
    }
}

/// The keeper of a past series with its key and without its root: it cannot
/// make the state it hands over yet (the masters come from the root), so its
/// rows stay and it tries again at its next turns; the root back from my
/// other device, it hands the keeper over as usual — no emergency needed.
#[tokio::test]
async fn a_keeper_of_a_past_series_without_its_root_hands_over_once_the_root_is_back() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    let b = w.device(a.keys.clone()).await;
    w.pump(&[&a, &b, &r]).await;
    assert!(b.svc.holds_root(&cid).await.unwrap_or(false), "B holds the root");
    lose(&a, &[secrets::root_name(&cid), secrets::root_serial_name(&cid)]).await;
    b.svc.keeper_take(&b.keys, &cid, false).await.unwrap_or_else(|e| panic!("take: {e}"));
    w.pump(&[&a, &b, &r]).await;
    w.clock.advance(60);
    tick(&a).await;
    w.pump(&[&a, &b, &r]).await;
    assert!(db::keeper::keeper(a.svc.db(), &cid).await.ok().flatten().is_some(), "A's rows stay");
    assert!(secrets::keeper_keys(a.svc.env.secrets.as_ref(), &cid).await.ok().flatten().is_some(), "and its key");
    assert!(b.svc.keeper_take_status(&cid).await.ok().flatten().is_some(), "B waits");
    let state = b.svc.log(&cid).await.ok().flatten().map(|l| l.state().clone()).unwrap_or_else(|| panic!("journal"));
    b.svc.member(&b.keys).send_own_keys(&state, w.clock.now()).await.unwrap_or_else(|e| panic!("own keys: {e}"));
    w.pump(&[&a, &b, &r]).await;
    w.clock.advance(60);
    tick(&a).await;
    w.pump(&[&a, &b, &r]).await;
    assert!(db::keeper::keeper(a.svc.db(), &cid).await.ok().flatten().is_none(), "A handed over");
    assert!(keeps(&b, &cid).await && b.svc.keeper_take_status(&cid).await.ok().flatten().is_none(), "B keeps it, by the handover");
    let bundles = db::keys::bundles(r.svc.db(), &cid, SCOPE_EVERYONE).await.unwrap_or_default();
    assert!(!bundles.iter().any(|(_, _, emergency)| *emergency), "no emergency: {bundles:?}");
    post(&w, &b, &cid, "from B", &[&a, &b, &r]).await;
    assert_eq!(post_texts(&r, &cid).await, ["from B"]);
}

async fn running(n: &Node) -> Vec<String> {
    let mut v = n.svc.kept_running().await.unwrap_or_else(|e| panic!("kept_running: {e}"));
    v.sort();
    v
}

/// What the service of a phone in the background is kept going for: not a
/// keeper whose secrets are gone (it acts no more, its switch is hidden),
/// still one whose value does not read for now, and the lost one again once
/// the owner recovered it.
#[tokio::test]
async fn the_background_of_a_phone_is_not_kept_going_for_a_lost_keeper() {
    let w = World::new();
    let (a, r, lost_cid) = kept_channel(&w, "Lost").await;
    let troubled = create(&w, &a, "Troubled").await;
    let fine = create(&w, &a, "Fine").await;
    let mut all = vec![lost_cid.clone(), troubled.clone(), fine.clone()];
    all.sort();
    assert_eq!(running(&a).await, all);
    lose(&a, &names_of(&a, &lost_cid)).await;
    a.secrets.fail_reads(&secrets::keeper_name(&troubled), Fault::Storage);
    tick(&a).await;
    w.pump(&[&a, &r]).await;
    let mut left = vec![troubled.clone(), fine.clone()];
    left.sort();
    assert_eq!(running(&a).await, left, "the lost keeper is not kept going for");
    a.secrets.heal(&secrets::keeper_name(&troubled));
    a.svc.keeper_take(&a.keys, &lost_cid, true).await.unwrap_or_else(|e| panic!("recover: {e}"));
    assert_eq!(running(&a).await, all, "recovered, it runs again");
}

/// The recovery on the device that lost the keeper: a reader the keeper let
/// in after its newest snapshot is in its rows, and reads on; one put out
/// after that snapshot, while the keeper could not act, stays out.
#[tokio::test]
async fn a_reader_let_in_after_the_newest_snapshot_reads_on_after_the_recovery_here() {
    let w = World::new();
    let (a, r, cid) = kept_channel(&w, "Mine").await;
    let late = w.node().await;
    join_by_link(&w, &a, &late, &cid, &[&a, &r, &late]).await;
    let gone = w.node().await;
    join_by_link(&w, &a, &gone, &cid, &[&a, &r, &late, &gone]).await;
    assert_eq!(membership(&late, &cid).await, MEMBERSHIP_JOINED);
    assert_eq!(membership(&gone, &cid).await, MEMBERSHIP_JOINED);
    let log = a.svc.log(&cid).await.ok().flatten().unwrap_or_else(|| panic!("journal"));
    let in_snapshot = a.svc.member(&a.keys).all_readers(&log).await.ok().flatten().unwrap_or_default();
    let key = |n: &Node| <[u8; 32]>::try_from(hex::decode(n.me.as_hex()).unwrap_or_default()).unwrap_or([0; 32]);
    assert!(!in_snapshot.iter().any(|e| e.pubkey == key(&late)), "let in after the newest snapshot");
    let all = [&a, &r, &late, &gone];
    lose(&a, &names_of(&a, &cid)).await;
    tick(&a).await;
    w.pump(&all).await;
    a.svc.act(&a.keys, &cid, crate::op::OpBody::Remove { who: gone.me.clone() }).await.unwrap_or_else(|e| panic!("remove: {e}"));
    w.pump(&all).await;
    a.svc.keeper_take(&a.keys, &cid, true).await.unwrap_or_else(|e| panic!("recover: {e}"));
    w.pump(&all).await;
    post(&w, &a, &cid, "after the recovery", &all).await;
    assert_eq!(post_texts(&r, &cid).await, ["after the recovery"]);
    assert_eq!(post_texts(&late, &cid).await, ["after the recovery"], "the reader let in late reads on");
    assert!(post_texts(&gone, &cid).await.is_empty(), "the one put out stays out");
}
