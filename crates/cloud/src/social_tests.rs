// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Social Recovery end to end on loopback: the owner and three trusted
//! people on a relay in memory (the notes, their sealers and the rule of
//! the approved contacts are modelled here; the wraps themselves are the
//! messenger's, tested in messenger-runtime), a clean device that asks,
//! and the fake of `/cloud/v1` (fake.rs) as the meeting point. The shares,
//! the key put together and the check code are the real crates/recovery.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use veydan_recovery::RecoveryKey;
use veydan_shell::seams::{
    code, AnswerKey, ApprovedContact, CloudError, Contacts, LockBox, Note, PeerNotes, PqAccount, PqAdopted, PqCarried,
    PqHeld, SeamFuture, TempKey, PEER_TYPES, TO_KEY_TYPES,
};
use zeroize::Zeroizing;

use crate::api::CloudApi;
use crate::escrow;
use crate::fake::{Fake, MemoryBox};
use crate::reissue::{self, ShareDelivery};
use crate::request::{self, LockOpener, Recovered, RequestPhase, Requester, Restorer, Sessions, Unlocked};
use crate::restore::{LockOutcome, NewSecret, Restored, Vault};
use crate::social::{self, Health, Social};
use crate::trustee::{self, Helper, TrusteeSide};

const NOW: u64 = 1_791_000_000;

fn guard<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|p| p.into_inner())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The relay and the address books of everyone.
#[derive(Default)]
struct Relay {
    /// The notes to an identity, by its devices.
    inboxes: HashMap<String, Vec<mpsc::Sender<Note>>>,
    /// The notes to a key T.
    keys: HashMap<String, Vec<mpsc::Sender<Note>>>,
    /// Who chose to talk with whom, both ways.
    approved: HashSet<(String, String)>,
    names: HashMap<String, String>,
    /// Every note that went, `(t, from, to)`.
    log: Vec<(String, String, String)>,
    /// The wrap of every note that went, `(t, to, hybrid)`.
    wraps: Vec<(String, String, bool)>,
    /// The identities with a key record of the post-quantum protection.
    records: HashSet<String>,
    /// The one-time keys of the answers, by T: what the asking device
    /// offered (`offer_answer_key`), or another event of T.
    offers: HashMap<String, AnswerKey>,
    /// Every key event of the answers offered: `(T, created_at, expires_at)`.
    offered: Vec<(String, u64, u64)>,
    /// The `expiration` of the key event the relay holds of T, the latest
    /// offered. As vrelay: an event past it is not there any more, and one
    /// that comes expired is not taken.
    offer_terms: HashMap<String, u64>,
    /// No relay answers a question.
    silent: bool,
    /// The offer of a one-time key fails once this many have gone.
    offers_fail_after: Option<usize>,
    /// So many seconds pass on the world's clock while a key is offered:
    /// the time of the proof of work between the two offers.
    offer_takes: u64,
    /// Listening on T fails.
    listen_fails: bool,
    /// The hybrid seal to these identities fails.
    seal_fails: HashSet<String>,
    /// Identities whose devices are away: the notes to them wait here.
    away: HashSet<String>,
    held: Vec<(String, Note)>,
}

#[derive(Clone)]
struct World {
    relay: Arc<Mutex<Relay>>,
    clock: Arc<AtomicU64>,
}

impl World {
    fn new() -> Self {
        Self {
            relay: Arc::default(),
            clock: Arc::new(AtomicU64::new(NOW)),
        }
    }
    fn later(&self, secs: u64) {
        self.clock.fetch_add(secs, Ordering::SeqCst);
    }
    fn clock(&self) -> social::Clock {
        let c = self.clock.clone();
        Arc::new(move || c.load(Ordering::SeqCst))
    }
    fn befriend(&self, a: &str, b: &str) {
        let mut r = guard(&self.relay);
        r.approved.insert((a.into(), b.into()));
        r.approved.insert((b.into(), a.into()));
    }
    fn sent(&self, t: &str) -> usize {
        guard(&self.relay).log.iter().filter(|(kind, _, _)| kind == t).count()
    }
    /// The wraps of the notes of type `t` that went to `to`, in order.
    fn wraps_to(&self, t: &str, to: &str) -> Vec<bool> {
        guard(&self.relay)
            .wraps
            .iter()
            .filter(|(kind, whom, _)| kind == t && whom == to)
            .map(|(_, _, hybrid)| *hybrid)
            .collect()
    }
    /// `who` publishes a key record.
    fn record(&self, who: &str) {
        guard(&self.relay).records.insert(who.to_string());
    }
    fn silence(&self, silent: bool) {
        guard(&self.relay).silent = silent;
    }
    /// The devices of `who` go away: what is sent to them waits.
    fn away(&self, who: &str) {
        guard(&self.relay).away.insert(who.to_string());
    }
    /// The notes that waited for the away devices of `who`, in the order
    /// they went; `who` stays away.
    fn held_for(&self, who: &str) -> Vec<Note> {
        guard(&self.relay).held.iter().filter(|(to, _)| to == who).map(|(_, note)| note.clone()).collect()
    }
}

/// A note as a failing order names it: `share 3`, `revoke 2`.
fn label(note: &Note) -> String {
    let generation = match note.fields.get("share").and_then(Value::as_str) {
        Some(b64) => B64
            .decode(b64)
            .ok()
            .and_then(|b| veydan_recovery::shamir::Share::from_bytes(&b).ok())
            .map(|s| u64::from(s.generation)),
        None => note.fields.get("generation").and_then(Value::as_u64),
    };
    format!("{} {}", note.t, generation.map(|g| g.to_string()).unwrap_or_default())
}

/// Every order of `items`.
fn orders<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut all = Vec::new();
    for i in 0..items.len() {
        let mut rest = items.to_vec();
        let first = rest.remove(i);
        for mut tail in orders(&rest) {
            tail.insert(0, first.clone());
            all.push(tail);
        }
    }
    all
}

/// What a trusted device whose box was `before` keeps of `owner` after it
/// reads `notes` in this order, as `TrusteeSide` reads them; its acks go
/// nowhere.
async fn replay(nsec: [u8; 32], owner: &str, before: &MemoryBox, notes: &[Note]) -> Option<(u32, veydan_recovery::shamir::Share)> {
    let elsewhere = World::new();
    let device = Device::new(&elsewhere, Some(nsec), "");
    elsewhere.befriend(&device.me(), owner);
    let boxed = Arc::new(before.snapshot());
    let side = TrusteeSide::new(device, boxed.clone());
    for note in notes {
        let _ = side.on_note(note).await;
    }
    trustee::share_of(boxed.as_ref(), owner).await.expect("box")
}

/// The share of `owner` kept by `who` now.
async fn kept(who: &Device, owner: &str) -> (u32, veydan_recovery::shamir::Share) {
    trustee::share_of(who.shares.as_ref(), owner).await.expect("box").expect("a share")
}

/// Whatever order the away device of `nsec` reads `notes` in (from its
/// box `before`), it ends on the share of the key in force on `owner`'s
/// device, and that share comes together with `other`.
async fn every_order_ends_in_force(owner: &Device, nsec: [u8; 32], before: &MemoryBox, notes: &[Note], other: &veydan_recovery::shamir::Share) {
    let rk = escrow::load_rk(owner.boxed.as_ref()).await.expect("box").expect("a key");
    let generation = escrow::load_generation(owner.boxed.as_ref()).await.expect("box");
    assert_eq!(other.generation, generation, "the other share is of the key in force");
    for order in orders(notes) {
        let ts: Vec<String> = order.iter().map(label).collect();
        let Some((g, share)) = replay(nsec, &owner.me(), before, &order).await else {
            panic!("no share after {ts:?}");
        };
        assert_eq!(g, generation, "the generation in force after {ts:?}");
        let together = veydan_recovery::shamir::combine(&[share, other.clone()]).map(|r| r.rk.as_bytes().to_vec());
        assert_eq!(together.ok(), Some(rk.as_bytes().to_vec()), "the shares come together after {ts:?}");
    }
}

/// One device: its identity (none on a clean install), its boxes.
struct Device {
    world: World,
    me: Option<String>,
    boxed: Arc<MemoryBox>,
    shares: Arc<MemoryBox>,
    /// An app from before task 5б: none of the hybrid ways of the notes.
    old: AtomicBool,
}

impl Device {
    fn new(world: &World, nsec: Option<[u8; 32]>, name: &str) -> Arc<Self> {
        let me = nsec.and_then(|n| veydan_recovery::rk::npub_of(&n)).map(|p| hex(&p));
        if let Some(me) = &me {
            guard(&world.relay).names.insert(me.clone(), name.to_string());
        }
        Arc::new(Self {
            world: world.clone(),
            me,
            boxed: Arc::new(MemoryBox::default()),
            shares: Arc::new(MemoryBox::default()),
            old: AtomicBool::new(false),
        })
    }
    fn old(&self) -> bool {
        self.old.load(Ordering::SeqCst)
    }
    fn make_old(&self) {
        self.old.store(true, Ordering::SeqCst);
    }
    fn make_new(&self) {
        self.old.store(false, Ordering::SeqCst);
    }
    fn me(&self) -> String {
        self.me.clone().unwrap_or_default()
    }
    fn deliver(&self, mut note: Note, to_identity: &str) {
        note.from = Some(self.me());
        let mut r = guard(&self.world.relay);
        r.log.push((note.t.clone(), self.me(), to_identity.to_string()));
        r.wraps.push((note.t.clone(), to_identity.to_string(), note.hybrid));
        if r.away.contains(to_identity) {
            r.held.push((to_identity.to_string(), note));
            return;
        }
        if let Some(inboxes) = r.inboxes.get_mut(to_identity) {
            inboxes.retain(|tx| tx.try_send(note.clone()).is_ok());
        }
    }
}

impl PeerNotes for Device {
    fn send<'a>(&'a self, note: Note, peer: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            if !PEER_TYPES.contains(&note.t.as_str()) {
                return Err(CloudError::new(code::BAD_REQUEST, "not a note to a contact"));
            }
            let allowed = guard(&self.world.relay)
                .approved
                .contains(&(self.me(), peer.to_string()));
            if !allowed {
                return Err(CloudError::new(code::BAD_REQUEST, "not an approved contact"));
            }
            self.deliver(note, peer);
            Ok(())
        })
    }
    fn send_own(&self, note: Note) -> SeamFuture<'_, ()> {
        Box::pin(async move {
            let me = self.me();
            self.deliver(note, &me);
            Ok(())
        })
    }
    fn send_to_key<'a>(&'a self, mut note: Note, pubkey: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            if !TO_KEY_TYPES.contains(&note.t.as_str()) {
                return Err(CloudError::new(code::BAD_REQUEST, "not a note to a key"));
            }
            note.from = Some(self.me());
            note.hybrid = false;
            let mut r = guard(&self.world.relay);
            r.log.push((note.t.clone(), self.me(), pubkey.to_string()));
            r.wraps.push((note.t.clone(), pubkey.to_string(), false));
            if let Some(listeners) = r.keys.get_mut(pubkey) {
                listeners.retain(|tx| tx.try_send(note.clone()).is_ok());
            }
            Ok(())
        })
    }
    fn send_to_key_sealed<'a>(&'a self, mut note: Note, pubkey: &'a str, kem: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            if self.old() {
                return Err(CloudError::new(code::NOT_SUPPORTED, "an old app"));
            }
            if !TO_KEY_TYPES.contains(&note.t.as_str()) || kem.is_empty() {
                return Err(CloudError::new(code::BAD_REQUEST, "not a note to a key"));
            }
            note.from = Some(self.me());
            note.hybrid = true;
            let mut r = guard(&self.world.relay);
            r.log.push((note.t.clone(), self.me(), pubkey.to_string()));
            r.wraps.push((note.t.clone(), pubkey.to_string(), true));
            if let Some(listeners) = r.keys.get_mut(pubkey) {
                listeners.retain(|tx| tx.try_send(note.clone()).is_ok());
            }
            Ok(())
        })
    }
    fn seal_form<'a>(&'a self, peer: &'a str, wait: bool) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            if self.old() {
                return Err(CloudError::new(code::NOT_SUPPORTED, "an old app"));
            }
            let r = guard(&self.world.relay);
            // As the app's seam says it (`cloud_link::from_runtime`: the
            // runtime's transport error is `no_relay`; merge of 5б, 4.3).
            if wait && r.silent && !r.records.contains(peer) {
                return Err(CloudError::new(code::NO_RELAY, "no relay answered"));
            }
            Ok(r.records.contains(peer))
        })
    }
    fn send_sealed<'a>(&'a self, mut note: Note, peer: &'a str, hybrid_only: bool) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            if self.old() {
                if hybrid_only {
                    return Err(CloudError::new(code::NOT_SUPPORTED, "an old app"));
                }
                self.send(note, peer).await?;
                return Ok(false);
            }
            let (hybrid, fails) = {
                let r = guard(&self.world.relay);
                (r.records.contains(peer), r.seal_fails.contains(peer))
            };
            if hybrid && fails {
                return Err(CloudError::new(code::CRYPTO, "the hybrid seal failed"));
            }
            if hybrid_only && !hybrid {
                return Err(CloudError::new(code::BAD_REQUEST, "no key record: not sent"));
            }
            note.hybrid = hybrid;
            self.send(note, peer).await?;
            Ok(hybrid)
        })
    }
    fn offer_answer_key<'a>(&'a self, t: &'a TempKey, created_at: u64, expires_at: u64) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            if self.old() {
                return Err(CloudError::new(code::NOT_SUPPORTED, "an old app"));
            }
            let seed = t.kem_seed().ok_or_else(|| CloudError::new(code::BAD_REQUEST, "T has no key"))?;
            let mut r = guard(&self.world.relay);
            self.world.later(r.offer_takes);
            if r.silent || r.offers_fail_after.is_some_and(|n| r.offered.len() >= n) {
                return Err(CloudError::new(code::TRANSPORT, "no relay took it"));
            }
            let t_pub = crate::nip98::temp_pub(t)?;
            if expires_at <= self.world.clock.load(Ordering::SeqCst) {
                // vrelay: `event expired`, and nobody took it.
                return Err(CloudError::new(code::TRANSPORT, "no relay took an expired event"));
            }
            r.offered.push((t_pub.clone(), created_at, expires_at));
            r.offer_terms.insert(t_pub.clone(), expires_at);
            r.offers.insert(t_pub, AnswerKey::Key(hex(seed)));
            Ok(())
        })
    }
    fn answer_key<'a>(&'a self, t_pub: &'a str) -> SeamFuture<'a, AnswerKey> {
        Box::pin(async move {
            if self.old() {
                return Err(CloudError::new(code::NOT_SUPPORTED, "an old app"));
            }
            let r = guard(&self.world.relay);
            if r.silent {
                return Err(CloudError::new(code::TRANSPORT, "no relay answered"));
            }
            // As vrelay: the event T offered is dropped at its
            // `expiration`, and what is asked after it finds nothing — the
            // relay never hands out an expired event to be told apart.
            if r.offer_terms.get(t_pub).is_some_and(|term| *term <= self.world.clock.load(Ordering::SeqCst)) {
                return Ok(AnswerKey::Old);
            }
            Ok(r.offers.get(t_pub).cloned().unwrap_or(AnswerKey::Old))
        })
    }
    fn listen_as(&self, t: TempKey) -> SeamFuture<'_, mpsc::Receiver<Note>> {
        Box::pin(async move {
            if guard(&self.world.relay).listen_fails {
                return Err(CloudError::new(code::TRANSPORT, "no relay took the subscription"));
            }
            let t_pub = crate::nip98::temp_pub(&t)?;
            let (tx, rx) = mpsc::channel(32);
            guard(&self.world.relay).keys.entry(t_pub).or_default().push(tx);
            Ok(rx)
        })
    }
    fn incoming(&self) -> SeamFuture<'_, mpsc::Receiver<Note>> {
        Box::pin(async move {
            let (tx, rx) = mpsc::channel(64);
            guard(&self.world.relay)
                .inboxes
                .entry(self.me())
                .or_default()
                .push(tx);
            Ok(rx)
        })
    }
}

impl Contacts for Device {
    fn approved(&self) -> SeamFuture<'_, Vec<ApprovedContact>> {
        Box::pin(async move {
            let r = guard(&self.world.relay);
            let me = self.me();
            let mut out: Vec<ApprovedContact> = r
                .approved
                .iter()
                .filter(|(a, _)| *a == me)
                .map(|(_, b)| ApprovedContact {
                    pubkey: b.clone(),
                    name: r.names.get(b).cloned().unwrap_or_default(),
                })
                .collect();
            out.sort_by(|a, b| a.pubkey.cmp(&b.pubkey));
            Ok(out)
        })
    }
}

/// A trusted person's device: keeps the shares, answers the notes.
async fn serve_trustee(device: Arc<Device>) -> TrusteeSide {
    let side = TrusteeSide::new(device.clone(), device.shares.clone()).with_clock(device.world.clock());
    let mut rx = device.incoming().await.expect("incoming");
    let served = side.clone();
    tokio::spawn(async move {
        while let Some(note) = rx.recv().await {
            let _ = served.on_note(&note).await;
        }
    });
    side
}

/// The post-quantum secret of an owner's account, held on its device: the
/// wraps of its shares are asked of the relays before they leave. Off: the
/// account before the protection came (an app of 5.2), none held.
struct Held(AtomicBool);

impl Held {
    fn on() -> Self {
        Held(AtomicBool::new(true))
    }
    fn off() -> Self {
        Held(AtomicBool::new(false))
    }
    /// The protection comes: the app was updated and made the secret.
    fn turn_on(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl PqAccount for Held {
    fn account(&self) -> SeamFuture<'_, String> {
        Box::pin(async { Ok(String::new()) })
    }
    fn held(&self) -> SeamFuture<'_, PqHeld> {
        Box::pin(async move {
            if !self.0.load(Ordering::SeqCst) {
                return Ok(PqHeld::None);
            }
            Ok(PqHeld::Secret(PqCarried {
                generation: 1,
                secret: Zeroizing::new([0x51; 32]),
            }))
        })
    }
    fn look(&self) -> SeamFuture<'_, PqHeld> {
        self.held()
    }
    fn adopt(&self, _pq: PqCarried) -> SeamFuture<'_, PqAdopted> {
        Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "not here")) })
    }
    fn changes(&self) -> SeamFuture<'_, mpsc::Receiver<()>> {
        Box::pin(async { Ok(mpsc::channel(1).1) })
    }
    fn escrow_noted<'a>(&'a self, _: u32, _: Option<&'a str>) -> SeamFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn escrow_replaced(&self) -> SeamFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    // It gives no marks: answered as `settled`.
    fn settled_as<'a>(&'a self, _mark: &'a str) -> SeamFuture<'a, bool> {
        self.settled()
    }
}

/// The owner's device: hears the acks and the pongs.
async fn serve_owner(device: Arc<Device>, api: Arc<dyn CloudApi>) -> Social {
    serve_owner_with(device, api, None).await
}

/// [`serve_owner`] with the post-quantum secret of the account, or not.
async fn serve_owner_with(device: Arc<Device>, api: Arc<dyn CloudApi>, pq: Option<Arc<dyn PqAccount>>) -> Social {
    let social = Social::new(device.clone(), device.boxed.clone(), api, device.me())
        .with(device.world.clock(), WAIT)
        .with_pq(pq);
    let mut rx = device.incoming().await.expect("incoming");
    let heard = social.clone();
    tokio::spawn(async move {
        while let Some(note) = rx.recv().await {
            let from = note.from.clone().unwrap_or_default();
            match note.t.as_str() {
                social::T_ACK => {
                    let _ = heard.on_ack(&from, &note.fields).await;
                }
                social::T_PONG => {
                    let _ = heard.on_pong(&from, &note.fields).await;
                }
                _ => {}
            }
        }
    });
    social
}

/// How long a test waits for what it awaits; past it the test fails.
const WAIT: Duration = Duration::from_secs(30);

async fn until<F: Fn() -> bool>(what: &str, f: F) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{what}: did not happen in time");
}

async fn until_async<F, Fut>(what: &str, f: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{what}: did not happen in time");
}

/// Waits until each of `listeners` took every note sent to it so far. Each
/// hears its notes one by one, so a note it ignores, sent after them, is
/// taken out of its queue only once they were handled to their end; a
/// listener that stopped hears nothing more.
async fn heard_through(listeners: Vec<mpsc::Sender<Note>>) {
    let marker = Note::new("test.marker", Map::new());
    let open: Vec<mpsc::Sender<Note>> = listeners
        .into_iter()
        .filter(|tx| match tx.try_send(marker.clone()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Closed(_)) => false,
            Err(mpsc::error::TrySendError::Full(_)) => panic!("a queue of notes is full"),
        })
        .collect();
    until("every note heard", || {
        open.iter().all(|tx| tx.is_closed() || tx.capacity() == tx.max_capacity())
    })
    .await;
}

/// A trusted device of a build from before the count of the wraps: it
/// kept no word of the wrap its share came in, nor of the set.
async fn an_older_build(who: &Device, owner: &str) {
    let generation = trustee::generation_of(who.shares.as_ref(), owner).await.expect("box").expect("a share");
    for what in ["wrap", "told"] {
        veydan_shell::seams::LockBox::delete(who.shares.as_ref(), &format!("{owner}:{generation}:{what}"))
            .await
            .expect("an older build");
    }
}

/// The devices of `who` that hear the notes to the identity.
fn inbox(world: &World, who: &str) -> Vec<mpsc::Sender<Note>> {
    guard(&world.relay).inboxes.get(who).cloned().unwrap_or_default()
}

/// What listens to the notes to the key `t_pub`.
fn listeners_of(world: &World, t_pub: &str) -> Vec<mpsc::Sender<Note>> {
    guard(&world.relay).keys.get(t_pub).cloned().unwrap_or_default()
}

/// The restore of §7, as far as this test goes: the words are recorded.
/// As the real one, it reads the escrow the words name first: none there
/// is `not_found`, bytes that do not open (or are sealed with other
/// parameters than the production ones) are `escrow_invalid`, one of
/// another account than the request's is `other_account`, all before
/// anything is written.
struct Recorder(
    Mutex<Vec<String>>,
    Mutex<Vec<bool>>,
    Mutex<Vec<request::ClassicalAnswers>>,
    Mutex<Vec<(String, Standing)>>,
    /// How many times an escrow was looked for (each a `GET` of vstore).
    Mutex<u32>,
);

/// What stands under some words, as the fake store holds it.
#[derive(Clone, PartialEq)]
enum Standing {
    /// An escrow of this account.
    Of(String),
    /// Bytes that do not open with the words.
    Garbage,
    /// An escrow of a version this build does not read: anyone can put one
    /// under words of their own.
    Newer,
}

impl Recorder {
    /// The escrow of the account of `stage` stands under its words.
    fn of(stage: &Stage) -> Self {
        Self(
            Mutex::new(Vec::new()),
            Mutex::new(Vec::new()),
            Mutex::new(Vec::new()),
            Mutex::new(vec![(stage.rk.words().to_string(), Standing::Of(stage.owner.me()))]),
            Mutex::new(0),
        )
    }

    /// Another escrow stands under `words`, of the account `npub`.
    fn with(self, words: &str, npub: &str) -> Self {
        guard(&self.3).push((words.to_string(), Standing::Of(npub.to_string())));
        self
    }

    /// Bytes that do not open stand under `words`.
    fn garbage(self, words: &str) -> Self {
        guard(&self.3).push((words.to_string(), Standing::Garbage));
        self
    }

    /// An escrow of a newer version stands under `words`.
    fn newer(self, words: &str) -> Self {
        guard(&self.3).push((words.to_string(), Standing::Newer));
        self
    }
}

impl Restorer for Recorder {
    fn restore<'a>(
        &'a self,
        words: &'a str,
        account: &'a str,
        secret: NewSecret,
        vault: Vault,
        answers: request::ClassicalAnswers,
    ) -> SeamFuture<'a, Restored> {
        Box::pin(async move {
            *guard(&self.4) += 1;
            let standing = guard(&self.3).iter().find(|(w, _)| w == words).map(|(_, a)| a.clone());
            match standing {
                None => return Err(CloudError::new(escrow::words::NOT_FOUND, "nothing is at this address")),
                Some(Standing::Garbage) => {
                    return Err(CloudError::new(escrow::words::ESCROW_INVALID, "the escrow does not open"))
                }
                Some(Standing::Newer) => {
                    return Err(CloudError::new(escrow::words::ESCROW_NEWER, "the escrow is of a newer version"))
                }
                Some(Standing::Of(a)) if a != account => {
                    return Err(CloudError::new(escrow::words::OTHER_ACCOUNT, "the escrow is of another account"))
                }
                Some(Standing::Of(_)) => {}
            }
            assert_eq!(secret.password, "4821");
            guard(&self.1).push(answers.any());
            guard(&self.2).push(answers);
            guard(&self.0).push(words.to_string());
            Ok(Restored {
                npub: "restored".into(),
                lock: LockOutcome::Kept,
                vault_joined: vault == Vault::Join,
                vault_absent: false,
                k: 2,
                n: 3,
                generation: 1,
                escrow_refreshed: None,
                pq_installed: false,
                pq_refused: None,
                unconfirmed: None,
                unconfirmed_unknown: false,
            })
        })
    }
}

struct Stage {
    world: World,
    fake: Fake,
    api: Arc<dyn CloudApi>,
    owner: Arc<Device>,
    social: Social,
    trustees: Vec<Arc<Device>>,
    rk: RecoveryKey,
    people: Vec<ApprovedContact>,
}

/// An owner with the fake's identity, a key issued, three trusted people
/// who approved each other, the shares delivered and acked.
async fn stage() -> Stage {
    stage_with([false; 3], false).await
}

/// [`stage`] where the trusted people marked in `records` have a key
/// record, and the owner holds the post-quantum secret with `held` — from
/// before the setup, or, for a set with someone without a record, from
/// right after it (dealt before the protection came: variant A refuses it
/// after).
async fn stage_with(records: [bool; 3], held: bool) -> Stage {
    stage_on(records, held, false).await
}

/// [`stage_with`] on a vcloud before 0.4.2 with `older`: no hash of the
/// set, no `abandon`.
async fn stage_on(records: [bool; 3], held: bool, older: bool) -> Stage {
    let world = World::new();
    let fake = Fake::start(2).await;
    fake.add_account();
    fake.require_config();
    if older {
        fake.older_server();
    }
    let api: Arc<dyn CloudApi> = Arc::new(fake.client());
    let owner = Device::new(&world, Some([0x3f; 32]), "Owner");
    assert_eq!(owner.me(), fake.npub());
    let trustees: Vec<Arc<Device>> = [([0x11; 32], "Ann"), ([0x22; 32], "Ben"), ([0x33; 32], "Cid")]
        .into_iter()
        .map(|(nsec, name)| Device::new(&world, Some(nsec), name))
        .collect();
    for (t, record) in trustees.iter().zip(records) {
        world.befriend(&owner.me(), &t.me());
        serve_trustee(t.clone()).await;
        if record {
            world.record(&t.me());
        }
    }
    let rk = RecoveryKey::generate().expect("rk");
    // As an issue leaves the box: the key, its generation, the top.
    escrow::save_rk(owner.boxed.as_ref(), &rk, 1).await.expect("rk kept");
    escrow::note_top(owner.boxed.as_ref(), 1).await.expect("top");
    // Made by this build: no share of it left yet (R1).
    escrow::mark_shares(owner.boxed.as_ref(), &escrow::address_of_key(&rk).expect("address"), false)
        .await
        .expect("never");
    // A set with someone without a key record is never dealt on an account
    // with the protection (variant A, `trustee_needs_update`): such a set
    // was dealt before the protection came, and the protection came after.
    let before = held && records.contains(&false);
    let protection = Arc::new(if before { Held::off() } else { Held::on() });
    let pq: Option<Arc<dyn PqAccount>> = if held { Some(protection.clone()) } else { None };
    let social = serve_owner_with(owner.clone(), api.clone(), pq).await;
    let people = owner.approved().await.expect("approved");
    assert_eq!(people.len(), 3);
    let status = social.setup(2, people.clone(), &people).await.expect("setup");
    protection.turn_on();
    // Every setup is a deal of its own, above the generation of the issue.
    assert!(status.configured && status.k == 2 && status.n == 3 && status.generation == 2);
    assert_eq!(fake.config().map(|c| c["k"].as_u64()), Some(Some(2)));
    let s = social.clone();
    until_async("every trusted person acked", || async { s.status().await.map(|s| s.acked).unwrap_or(0) == 3 }).await;
    Stage {
        world,
        fake,
        api,
        owner,
        social,
        trustees,
        rk,
        people,
    }
}

fn helper(stage: &Stage, device: &Arc<Device>) -> Helper {
    Helper::new(stage.api.clone(), device.clone(), Some(device.clone()), device.shares.clone())
}

fn requester_of(stage: &Stage, clean: &Arc<Device>) -> Requester {
    Requester::new(stage.api.clone(), clean.clone(), Arc::new(Sessions::default()))
        .with(stage.world.clock(), 2)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_shares_are_delivered_silently_and_the_set_is_known_by_person() {
    let stage = stage().await;
    for t in &stage.trustees {
        let (generation, share) = trustee::share_of(t.shares.as_ref(), &stage.owner.me())
            .await
            .expect("box")
            .expect("a share");
        assert_eq!((generation, share.k, share.n), (2, 2, 3));
        assert_eq!(hex(&share.npub), stage.owner.me());
    }
    assert_eq!(stage.world.sent(social::T_SHARE), 3);
    assert_eq!(stage.world.sent(social::T_ACK), 3);
    let status = stage.social.status().await.expect("status");
    assert!(status.people.iter().all(|p| p.health == Health::Delivered));
    let mut names: Vec<&str> = status.people.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Ann", "Ben", "Cid"]);
    assert_eq!(status.people.iter().map(|p| p.index).collect::<Vec<_>>(), [1, 2, 3]);
    // The escrow carries the numbers of this set (`escrow::write`).
    let set = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set");
    assert_eq!((set.k, set.n), (2, 3));

    // A share from a stranger, a share of another owner, an older share: dropped.
    let stranger = Device::new(&stage.world, Some([0x44; 32]), "Dan");
    let ann = &stage.trustees[0];
    let shares = veydan_recovery::shamir::split(&stage.rk, &social::unhex32(&stranger.me()).expect("hex"), 1, 2, 3).expect("split");
    let note = |share: &veydan_recovery::Share| {
        let mut f = Map::new();
        f.insert("share".into(), Value::String(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, share.to_bytes().as_slice())));
        Note::new(social::T_SHARE, f)
    };
    let side = TrusteeSide::new(ann.clone(), ann.shares.clone());
    let mut from_owner = note(&shares[0]);
    from_owner.from = Some(stage.owner.me());
    assert!(!side.on_note(&from_owner).await.expect("checked"), "the owner inside is not the sealer");
    let mut from_stranger = note(&shares[0]);
    from_stranger.from = Some(stranger.me());
    assert_eq!(side.on_note(&from_stranger).await.err().map(|e| e.code).as_deref(), Some(code::BAD_REQUEST), "the ack cannot go to a stranger");
    let older = veydan_recovery::shamir::split(&stage.rk, &social::unhex32(&stage.owner.me()).expect("hex"), 0, 2, 3).expect("split");
    let mut old = note(&older[0]);
    old.from = Some(stage.owner.me());
    assert!(!side.on_note(&old).await.expect("checked"), "an older generation is dropped");
    assert_eq!(trustee::generation_of(ann.shares.as_ref(), &stage.owner.me()).await.expect("box"), Some(2));

    // A person who is not approved cannot be chosen; the bounds hold.
    let mut with_stranger = stage.people.clone();
    with_stranger[0] = ApprovedContact { pubkey: stranger.me(), name: "Dan".into() };
    let e = stage.social.setup(2, with_stranger, &stage.people).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::NOT_APPROVED));
    let e = stage.social.setup(1, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::THRESHOLD));
    let e = stage.social.setup(2, stage.people[..2].to_vec(), &stage.people).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::TRUSTEES_COUNT));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clean_device_asks_two_people_confirm_and_the_key_is_put_together() {
    let stage = stage().await;
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    let view = requester.start(&stage.owner.me()).await.expect("request");
    assert_eq!(view.phase, RequestPhase::Waiting);
    assert_eq!((view.k, view.n), (2, 3));
    let code = view.code.clone().expect("code");
    assert_eq!(code.len(), 14);
    let link = view.link.clone().expect("link");
    assert_eq!(link, format!("veydan://recover/{}?c={code}", stage.owner.me()));
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"));
    // A second request from another device while one is open: the server
    // says so. (The same device gives its own up first, review of the
    // branch, 7.)
    let elsewhere = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let other = elsewhere.start(&stage.owner.me()).await.err().map(|e| e.code);
    assert_eq!(other.as_deref(), Some("request_open"));
    assert_eq!(elsewhere.poll().phase, RequestPhase::Failed);
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    stage.fake.expire_request();
    let view = requester.start(&stage.owner.me()).await.expect("request");
    let code = view.code.clone().expect("code");
    let link = view.link.clone().expect("link");
    let open = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open");
    let t_pub = open.temp_pub.expect("t");

    // Ann comes by the link: the code of the link is the code of the request.
    let ann = helper(&stage, &stage.trustees[0]);
    let seen = ann.lookup(&link).await.expect("looked up");
    assert_eq!(seen.name.as_deref(), Some("Owner"));
    assert_eq!((seen.code.as_str(), seen.code_matches, seen.can_confirm), (code.as_str(), Some(true), true));
    assert_eq!(seen.state, "open");
    assert_eq!(ann.confirm(false).await.err().map(|e| e.code).as_deref(), Some(trustee::words::CONFIRM_REQUIRED));
    let sent = ann.confirm(true).await.expect("sent");
    assert_eq!(sent.expires_at, seen.expires_at);
    assert_eq!(ann.confirm(true).await.err().map(|e| e.code).as_deref(), Some(trustee::words::NOT_LOOKED_UP));
    until("one confirmation", || requester.poll().confirmed.len() == 1).await;
    assert_eq!(requester.poll().confirmed[0].npub, stage.trustees[0].me());
    assert_eq!(requester.poll().phase, RequestPhase::Waiting);

    // Ben comes by the key alone: no code to compare, the talk decides.
    let ben = helper(&stage, &stage.trustees[1]);
    let seen = ben.lookup(&stage.owner.me()).await.expect("looked up");
    assert_eq!(seen.code_matches, None);
    ben.confirm(true).await.expect("sent");
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let view = requester.poll();
    assert_eq!(view.confirmed.len(), 2);
    assert!(view.confirmed.iter().all(|c| !c.forged));

    // A third answer after the key is together changes nothing.
    let cid = helper(&stage, &stage.trustees[2]);
    cid.lookup(&link).await.expect("looked up");
    cid.confirm(true).await.expect("sent");
    heard_through(listeners_of(&stage.world, &t_pub)).await;
    assert_eq!(requester.poll().confirmed.len(), 2);

    // The restore of §7 with the words, then close by T.
    let recorder = Recorder::of(&stage);
    let Recovered { words, closed, restored, answers_classical } = requester
        .finish(
            NewSecret {
                password: "4821".into(),
                kind: Some("pin".into()),
                hint: None,
                old: false,
            },
            Vault::Join,
            &recorder,
        )
        .await
        .expect("restored");
    assert_eq!(words, stage.rk.words().to_string());
    assert!(closed);
    assert_eq!(restored.lock, LockOutcome::Kept);
    assert_eq!(stage.fake.request_state().as_deref(), Some("closed"));
    assert_eq!(requester.poll().phase, RequestPhase::Restored);
    assert_eq!(guard(&recorder.0).len(), 1);
    // Every answer came hybrid, to the key the asking device offered.
    assert!(!answers_classical && *guard(&recorder.1) == [false]);
    assert!(requester.poll().confirmed.iter().all(|c| c.hybrid));
    assert!(stage.world.wraps_to(trustee::T_ANSWER, &t_pub).iter().all(|h| *h));
    // The words are what the owner wrote down: the key did not change.
    assert_eq!(RecoveryKey::from_words(&words).expect("rk"), stage.rk);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_code_a_cancel_and_a_lost_share_are_refused_by_the_trustee() {
    let stage = stage().await;
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    let view = requester.start(&stage.owner.me()).await.expect("request");
    let code = view.code.expect("code");

    // «Запрос подменён»: the code of the link is not the code of the request.
    let wrong = format!("veydan://recover/{}?c=AAAA-AAAA-AAAA", stage.owner.me());
    assert_ne!(code, "AAAA-AAAA-AAAA");
    let ann = helper(&stage, &stage.trustees[0]);
    let seen = ann.lookup(&wrong).await.expect("looked up");
    assert_eq!((seen.code_matches, seen.can_confirm), (Some(false), false));
    assert_eq!(ann.confirm(true).await.err().map(|e| e.code).as_deref(), Some(trustee::words::CODE_MISMATCH));
    assert_eq!(stage.world.sent(trustee::T_ANSWER), 0);

    // The owner says «это не я»: the trustee sees it cancelled.
    let cancelled = stage.api.recovery_cancel(&view.request_id.expect("id")).await.expect("cancelled");
    assert_eq!(cancelled.state, "cancelled");
    let ben = helper(&stage, &stage.trustees[1]);
    let seen = ben.lookup(&stage.owner.me()).await.expect("looked up");
    assert_eq!((seen.state.as_str(), seen.can_confirm), ("cancelled", false));
    assert!(seen.closed_at.is_some());
    assert_eq!(ben.confirm(true).await.err().map(|e| e.code).as_deref(), Some(trustee::words::REQUEST_CLOSED));

    // Looked up while open, cancelled after: confirm reads the request again,
    // sends nothing and forgets the session.
    let clean2 = Device::new(&stage.world, None, "");
    let requester2 = requester_of(&stage, &clean2);
    let view2 = requester2.start(&stage.owner.me()).await.expect("request");
    let dan = helper(&stage, &stage.trustees[1]);
    let seen = dan.lookup(&stage.owner.me()).await.expect("looked up");
    assert_eq!((seen.state.as_str(), seen.can_confirm), ("open", true));
    stage.api.recovery_cancel(&view2.request_id.expect("id")).await.expect("cancelled");
    assert_eq!(dan.confirm(true).await.err().map(|e| e.code).as_deref(), Some(trustee::words::REQUEST_CLOSED));
    assert_eq!(stage.world.sent(trustee::T_ANSWER), 0);
    assert_eq!(dan.confirm(true).await.err().map(|e| e.code).as_deref(), Some(trustee::words::NOT_LOOKED_UP));

    // Without a share there is nothing to look up; without a request either.
    let stranger = Device::new(&stage.world, Some([0x55; 32]), "Eve");
    let eve = helper(&stage, &stranger);
    assert_eq!(eve.lookup(&stage.owner.me()).await.err().map(|e| e.code).as_deref(), Some(trustee::words::NO_SHARE));
    assert_eq!(ann.lookup("nobody").await.err().map(|e| e.code).as_deref(), Some(trustee::words::BAD_NPUB));

    // A later request runs out: the trustee sees it expired, the requester too.
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    let view = requester.start(&stage.owner.me()).await.expect("request");
    stage.fake.expire_request();
    let cid = helper(&stage, &stage.trustees[2]);
    let seen = cid.lookup(&stage.owner.me()).await.expect("looked up");
    assert_eq!(seen.state, "expired");
    // The fake stamps the request by the real clock; the world's goes past it.
    stage.world.clock.store(view.expires_at.expect("end") + 1, Ordering::SeqCst);
    assert_eq!(requester.poll().phase, RequestPhase::Expired);
    let e = requester
        .finish(NewSecret { password: "4821".into(), kind: None, hint: None, old: false }, Vault::Join, &Recorder::of(&stage))
        .await
        .err()
        .map(|e| e.code);
    assert_eq!(e.as_deref(), Some(crate::request::words::REQUEST_EXPIRED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_generation_is_dropped_and_a_stale_answer_is_ignored() {
    let stage = stage().await;
    let ann = &stage.trustees[0];
    // A reissue delivers generation 2 and waits for the acks (step 5).
    let rk2 = RecoveryKey::generate().expect("rk");
    let g2 = fresh(&stage).await;
    stage.social.deliver(&rk2, g2, recorded(&stage)).await.expect("delivered and acked");
    assert_eq!(trustee::generation_of(ann.shares.as_ref(), &stage.owner.me()).await.expect("box"), Some(g2));
    assert_eq!(stage.social.status().await.expect("status").generation, g2);
    // The reissue is rolled back before step 6: its generation revoked, the
    // key in force dealt anew under a generation above it (round 7 of the
    // review), acked again.
    stage.social.revoke(g2).await.expect("revoked");
    let in_force = escrow::load_generation(stage.owner.boxed.as_ref()).await.expect("box");
    assert!(in_force > g2);
    let s = stage.social.clone();
    until_async("the key in force acked again", || async {
        s.status().await.map(|s| s.generation == in_force && s.acked == 3).unwrap_or(false)
    })
    .await;
    assert_eq!(trustee::generation_of(ann.shares.as_ref(), &stage.owner.me()).await.expect("box"), Some(in_force));
    assert_eq!(stage.world.sent(social::T_REVOKE), 3);

    // Ann keeps a stale share of generation 2 (she missed the revoke): her
    // answer does not stand in the way of two answers of generation 1.
    let stale = veydan_recovery::shamir::split(&rk2, &social::unhex32(&stage.owner.me()).expect("hex"), g2, 2, 3).expect("split");
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    let view = requester.start(&stage.owner.me()).await.expect("request");
    let open = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open");
    let mut fields = Map::new();
    fields.insert("request_id".into(), Value::String(view.request_id.clone().expect("id")));
    fields.insert("t_pub".into(), Value::String(open.temp_pub.clone().expect("t")));
    fields.insert("generation".into(), Value::from(g2));
    fields.insert("share".into(), Value::String(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, stale[0].to_bytes().as_slice())));
    ann.send_to_key(Note::new(trustee::T_ANSWER, fields), open.temp_pub.as_deref().expect("t")).await.expect("sent");
    // Not of the set the owner wrote (third review, 3): counted as another
    // set, kept apart (review of the branch, S).
    drained(&stage).await;
    assert_eq!(requester.poll().other_sets, 1);
    assert_eq!(requester.poll().phase, RequestPhase::Waiting);
    let ben = helper(&stage, &stage.trustees[1]);
    ben.lookup(&stage.owner.me()).await.expect("looked up");
    ben.confirm(true).await.expect("sent");
    // Ben's answer is counted and shown, his set leads the screen.
    let ben_npub = stage.trustees[1].me();
    until("Ben's answer is counted", || {
        let view = requester.poll();
        view.confirmed.len() == 1 && view.confirmed[0].npub == ben_npub
    })
    .await;
    assert_eq!(requester.poll().phase, RequestPhase::Waiting, "one of generation 1 is not enough");
    let cid = helper(&stage, &stage.trustees[2]);
    cid.lookup(&stage.owner.me()).await.expect("looked up");
    cid.confirm(true).await.expect("sent");
    until("the key is together from generation 1", || requester.poll().phase == RequestPhase::Collected).await;
    let recorder = Recorder::of(&stage);
    let recovered = requester
        .finish(NewSecret { password: "4821".into(), kind: None, hint: None, old: false }, Vault::Join, &recorder)
        .await
        .expect("restored");
    assert_eq!(RecoveryKey::from_words(&recovered.words).expect("rk"), stage.rk);

    // A revoke of the generation in force: the people forget, and a
    // look-up finds nothing.
    stage.social.revoke(in_force).await.expect("revoked");
    until_async("the shares are gone", || async {
        trustee::generation_of(ann.shares.as_ref(), &stage.owner.me()).await.expect("box").is_none()
    })
    .await;
    let eve = helper(&stage, ann);
    assert_eq!(eve.lookup(&stage.owner.me()).await.err().map(|e| e.code).as_deref(), Some(trustee::words::NO_SHARE));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_health_is_asked_with_pings_and_a_lost_share_is_sent_again() {
    let stage = stage().await;
    let status = stage.social.check(true).await.expect("pinged");
    assert_eq!(stage.world.sent(social::T_PING), 3);
    assert!(status.people.iter().all(|p| p.health == Health::Delivered), "the pongs are on their way");
    let s = stage.social.clone();
    until_async("every pong", || async { s.status().await.map(|s| s.alive).unwrap_or(0) == 3 }).await;
    let status = stage.social.status().await.expect("status");
    assert_eq!(status.checked_at, Some(NOW));
    assert!(status.people.iter().all(|p| p.health == Health::Alive));

    // Ben's devices lost the share: silence to the next ping, a week later
    // «не подтверждена» and the share goes again.
    let ben = &stage.trustees[1];
    ben.shares.clear();
    stage.world.later(social::PING_EVERY_SECS);
    let pongs = stage.world.sent(social::T_PONG);
    stage.social.check(false).await.expect("pinged");
    // Ann and Cid answer; Ben heard the ping to its end and sent nothing;
    // the owner heard both pongs.
    until("the pongs of Ann and Cid", || stage.world.sent(social::T_PONG) >= pongs + 2).await;
    heard_through(inbox(&stage.world, &ben.me())).await;
    assert_eq!(stage.world.sent(social::T_PONG), pongs + 2, "Ben has no share to answer for");
    heard_through(inbox(&stage.world, &stage.owner.me())).await;
    let status = stage.social.status().await.expect("status");
    assert_eq!(status.people[1].health, Health::Delivered, "a week to answer");
    assert_eq!(status.alive, 2);
    stage.world.later(social::PONG_WAIT_SECS);
    let status = stage.social.status().await.expect("status");
    assert_eq!(status.people[1].health, Health::Unconfirmed);
    stage.social.check(false).await.expect("sent again");
    let s = stage.social.clone();
    until_async("Ben acks the share again", || async {
        s.status().await.map(|s| s.people[1].acked_at.is_some()).unwrap_or(false)
    })
    .await;
    assert_eq!(trustee::generation_of(ben.shares.as_ref(), &stage.owner.me()).await.expect("box"), Some(2));

    // «Заменить» one person: a fresh set with the newcomer, a revoke to Ben.
    let dan = Device::new(&stage.world, Some([0x66; 32]), "Dan");
    stage.world.befriend(&stage.owner.me(), &dan.me());
    serve_trustee(dan.clone()).await;
    let approved = stage.owner.approved().await.expect("approved");
    let mut people = stage.people.clone();
    people[1] = ApprovedContact { pubkey: dan.me(), name: "Dan".into() };
    let status = stage.social.setup(2, people, &approved).await.expect("replaced");
    assert_eq!(status.people[1].name, "Dan");
    assert_eq!(stage.world.sent(social::T_REVOKE), 1);
    let s = stage.social.clone();
    until_async("the new set acked", || async { s.status().await.map(|s| s.acked).unwrap_or(0) == 3 }).await;
    until_async("Ben forgot the share", || async {
        trustee::generation_of(ben.shares.as_ref(), &stage.owner.me()).await.expect("box").is_none()
    })
    .await;

    // «Выключить»: revokes to everyone, the config gone.
    let revoked = stage.social.disable().await.expect("disabled");
    assert_eq!(revoked, 3);
    assert!(stage.fake.config().is_none());
    assert!(!stage.social.status().await.expect("status").configured);
    assert_eq!(stage.social.disable().await.err().map(|e| e.code).as_deref(), Some(social::words::NOT_SET_UP));
    assert_eq!(stage.social.revoke_all().await.expect("nothing"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reissue_without_enough_acks_fails_in_time() {
    let stage = stage().await;
    // Two of three people go off: fewer than k acks within the patience.
    for t in &stage.trustees[..2] {
        guard(&stage.world.relay).inboxes.remove(&t.me());
    }
    let social = stage.social.clone().with(stage.world.clock(), Duration::from_millis(300));
    let rk2 = RecoveryKey::generate().expect("rk");
    let g2 = fresh(&stage).await;
    let e = social.deliver(&rk2, g2, recorded(&stage)).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::SHARES_NOT_ACKED));
    // The one person still there acks, in the patience or after it.
    let s = social.clone();
    until_async("Cid's ack", || async { s.status().await.map(|s| s.acked >= 1).unwrap_or(false) }).await;
    let status = social.status().await.expect("status");
    assert_eq!((status.generation, status.acked), (g2, 1));
}

/// Decision D25 at the one place a share is made: of a Recovery Key
/// under which an escrow with the post-quantum secret of the account ever
/// stood (this device wrote one, or read one) no share leaves — a first
/// setup, a setup over an older one and a share sent again alike send no
/// note, mark nothing and leave the set as it was. Such a key is of an
/// account with the protection, so people without a key record are named
/// first (`trustee_needs_update`, variant A); `recovery_reissue_first`
/// stands behind it where the messenger cannot tell the wrap.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_share_leaves_of_a_key_whose_escrow_carried_the_secret() {
    let stage = stage().await;
    let refused = |r: Result<social::TrusteesStatus, CloudError>| r.err().map(|e| e.code);

    // An account that never set the trusted people up; its escrow has
    // carried the secret since the protection was turned on.
    let eve = Device::new(&stage.world, Some([0x55; 32]), "Eve");
    for t in &stage.trustees {
        stage.world.befriend(&eve.me(), &t.me());
    }
    let rk = RecoveryKey::generate().expect("rk");
    let address = escrow::address_of_key(&rk).expect("address");
    escrow::save_rk(eve.boxed.as_ref(), &rk, 1).await.expect("rk kept");
    escrow::mark_shares(eve.boxed.as_ref(), &address, false).await.expect("made here");
    escrow::mark_carried(eve.boxed.as_ref(), &address).await.expect("carried");
    let social = serve_owner(eve.clone(), stage.api.clone()).await;
    let people = eve.approved().await.expect("approved");
    assert_eq!(people.len(), 3);
    let sent = stage.world.sent(social::T_SHARE);
    assert_eq!(refused(social.setup(2, people.clone(), &people).await).as_deref(), Some(social::words::TRUSTEE_NEEDS_UPDATE));
    // A messenger that cannot tell the wrap: D25 itself.
    eve.make_old();
    assert_eq!(refused(social.setup(2, people.clone(), &people).await).as_deref(), Some(escrow::words::REISSUE_FIRST));
    eve.make_new();
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "no share left");
    assert!(social::load(eve.boxed.as_ref()).await.expect("load").is_none(), "no set is kept");
    assert_eq!(escrow::shares_of(eve.boxed.as_ref(), &address).await.expect("shares"), escrow::Shares::Never);
    assert!(!escrow::exposed_to_shares(eve.boxed.as_ref(), &address).await.expect("exposed"));

    // New words for the trusted people (never carried): the setup goes.
    let rk2 = RecoveryKey::generate().expect("rk");
    escrow::save_rk(eve.boxed.as_ref(), &rk2, 2).await.expect("rk kept");
    escrow::mark_shares(eve.boxed.as_ref(), &escrow::address_of_key(&rk2).expect("address"), true).await.expect("for the people");
    // (The config of the fake is the first owner's: the notes are what is
    // looked at here.)
    let _ = social.setup(2, people.clone(), &people).await;
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 3);

    // The owner of the stage: shares are out, and another device then put
    // the secret under the same words (the case the status calls
    // `escrow_exposed_to_shares`). No share of that key leaves again.
    let address = escrow::address_of_key(&stage.rk).expect("address");
    escrow::mark_carried(stage.owner.boxed.as_ref(), &address).await.expect("carried");
    assert!(escrow::exposed_to_shares(stage.owner.boxed.as_ref(), &address).await.expect("exposed"));
    let sent = stage.world.sent(social::T_SHARE);
    let before = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set");
    let again = stage.social.setup(3, stage.people.clone(), &stage.people).await;
    assert_eq!(refused(again).as_deref(), Some(social::words::TRUSTEE_NEEDS_UPDATE));
    stage.owner.make_old();
    let again = stage.social.setup(3, stage.people.clone(), &stage.people).await;
    stage.owner.make_new();
    assert_eq!(refused(again).as_deref(), Some(escrow::words::REISSUE_FIRST));
    assert_eq!(stage.world.sent(social::T_SHARE), sent);
    let after = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set");
    assert_eq!((after.k, after.n, after.updated_at), (before.k, before.n, before.updated_at));
    assert_eq!(stage.fake.config().map(|c| c["k"].as_u64()), Some(Some(2)));
}

/// The data file, the lock and the vstore of the owner's device, for a
/// reissue through the real seven steps with the real [`Social`].
struct Issuing {
    db: sqlx::Pool<sqlx::Sqlite>,
    lock: veydan_lock::Lock,
    signer: Arc<dyn veydan_shell::seams::Signer>,
    store: escrow::HttpEscrowStore,
    _dir: tempfile::TempDir,
}

impl Issuing {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let lock_schema = veydan_core::Schema {
            module: "lock",
            steps: veydan_lock::SCHEMA_STEPS,
        };
        let db = veydan_core::db::open(&dir.path().join(veydan_core::db::DB_FILE), &[veydan_core::SCHEMA, lock_schema])
            .await
            .expect("db");
        let lock = veydan_lock::Lock::new(db.clone());
        lock.open_default().await.expect("open");
        veydan_sync_host::config::save_binding(
            &db,
            &veydan_sync_host::config::VaultBinding {
                vault_id: "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c".into(),
                vmk_b64: B64.encode([0x77; 32]),
            },
        )
        .await
        .expect("binding");
        let signer = escrow::testing::signer([0x3f; 32]);
        let vstore = Arc::new(escrow::testing::FakeVstore::default());
        *vstore.identity.lock().expect("identity") = Some(signer.pubkey().await.expect("pubkey"));
        let store = escrow::HttpEscrowStore::new(vstore, signer.clone());
        Self { db, lock, signer, store, _dir: dir }
    }

    fn env<'a>(&'a self, stage: &'a Stage, pq: &'a dyn PqAccount, shares: &'a dyn ShareDelivery) -> crate::reissue::Env<'a> {
        crate::reissue::Env {
            sources: escrow::Sources {
                lock: &self.lock,
                db: &self.db,
                signer: self.signer.as_ref(),
                pq: Some(pq),
                api: None,
                notes: None,
            },
            store: &self.store,
            boxed: stage.owner.boxed.as_ref(),
            shares,
        }
    }
}

/// Review of the branch, 1 (S16 on a reissue): every trusted person has a
/// key record, the account has no protection yet. The shares of the new
/// key leave hybrid and without the word; once the account has the secret
/// its escrow keeps it out (`set_before_protection`), as for a set sent by
/// a setup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reissue_before_the_protection_never_puts_the_secret_under_its_words() {
    let stage = stage_with([true; 3], false).await;
    let pq = Arc::new(escrow::testing::FakePq::default());
    let social = serve_owner_with(stage.owner.clone(), stage.api.clone(), Some(pq.clone() as Arc<dyn PqAccount>)).await;
    let device = Issuing::new().await;
    let env = device.env(&stage, pq.as_ref(), &social);
    let sent = stage.world.sent(social::T_SHARE);
    let issued = crate::reissue::reissue(&env, "", false).await.expect("reissue");
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 3);
    for t in &stage.trustees {
        assert_eq!(stage.world.wraps_to(social::T_SHARE, &t.me()).last(), Some(&true), "hybrid");
    }
    let rk = RecoveryKey::from_words(&issued.words).expect("rk");
    let address = escrow::address_of_key(&rk).expect("address");

    // The account gets the secret: none of it goes under these words.
    pq.hold(1, [0x51; 32]);
    assert_eq!(
        escrow::shares_withhold(stage.owner.boxed.as_ref(), &address).await.expect("withhold"),
        Some(escrow::WITHHELD_SET_BEFORE_PROTECTION)
    );
}

/// The lock of the owner's own device, closed: the words of its second
/// wrap, its account, the secrets it took.
struct LockedDevice {
    account: Option<String>,
    has_words: bool,
    words: String,
    opened: Mutex<Vec<(String, String)>>,
    /// The next open is refused with this word, as the lock refuses a
    /// secret it does not take.
    refuse: Mutex<Option<&'static str>>,
    /// The escrow addresses of the keys written down as classical ones
    /// after the lock opened.
    classical: Mutex<Vec<String>>,
    /// So many writes of the classical mark fail first, as a store that
    /// fails once.
    mark_fails: Mutex<u32>,
    /// What was handed to the retry in the background.
    later: Mutex<Vec<String>>,
}

impl LockedDevice {
    fn new(account: Option<String>, words: String) -> Self {
        Self {
            account,
            has_words: true,
            words,
            opened: Mutex::new(Vec::new()),
            refuse: Mutex::new(None),
            classical: Mutex::new(Vec::new()),
            mark_fails: Mutex::new(0),
            later: Mutex::new(Vec::new()),
        }
    }
}

impl LockOpener for LockedDevice {
    fn account(&self) -> SeamFuture<'_, Option<String>> {
        Box::pin(async move { Ok(self.account.clone()) })
    }
    fn has_words(&self) -> SeamFuture<'_, bool> {
        Box::pin(async move { Ok(self.has_words) })
    }
    fn open<'a>(&'a self, words: &'a str, secret: NewSecret) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            if let Some(word) = guard(&self.refuse).take() {
                return Err(CloudError::new(word, "refused"));
            }
            if words != self.words {
                return Err(CloudError::new(request::words::NOT_THIS_LOCK, "another key"));
            }
            guard(&self.opened).push((words.to_string(), secret.password));
            Ok(())
        })
    }
    fn answered_classically<'a>(&'a self, address: &'a str, answers: &'a request::ClassicalAnswers) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            assert!(!guard(&self.opened).is_empty(), "written down after the lock opened");
            assert!(answers.any() && answers.k == 2, "{answers:?}");
            {
                let mut fails = guard(&self.mark_fails);
                if *fails > 0 {
                    *fails -= 1;
                    return Err(CloudError::new(code::STORAGE, "the box failed once"));
                }
            }
            guard(&self.classical).push(address.to_string());
            Ok(())
        })
    }
    fn answered_classically_later(&self, address: &str, _answers: &request::ClassicalAnswers) {
        guard(&self.later).push(address.to_string());
    }
}

fn pin(password: &str) -> NewSecret {
    NewSecret {
        password: password.into(),
        kind: Some("pin".into()),
        hint: None,
        old: false,
    }
}

/// «Забыл пароль» → «Слов нет? Через доверенных людей» on the locked screen
/// of the owner's own device: the key typed is checked against the account
/// before anything goes, the request is the same, and at `k` answers the
/// words open the lock of this device — never the restore of §7.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_device_asks_and_the_words_open_its_own_lock() {
    let stage = stage().await;
    let device = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &device);
    let words = stage.rk.words().to_string();
    let lock = LockedDevice::new(Some(stage.owner.me()), words.clone());

    // Another key than the account of the device: refused before anything goes.
    let before = stage.fake.requests();
    let stranger = Device::new(&stage.world, Some([0x44; 32]), "Dan");
    let e = requester.start_for_lock(&stranger.me(), &lock).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(request::words::NOT_THIS_ACCOUNT));
    // A lock without the wrap of the 12 words: the same, nothing goes.
    let old_lock = LockedDevice { has_words: false, ..LockedDevice::new(Some(stage.owner.me()), words.clone()) };
    let e = requester.start_for_lock(&stage.owner.me(), &old_lock).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(request::words::NOT_THIS_LOCK));
    assert_eq!(stage.fake.requests(), before, "nothing reached the server");
    assert_eq!(stage.fake.request_state(), None);
    assert_eq!(requester.poll().phase, RequestPhase::Idle);
    let e = requester.unlock(pin("4821"), &lock).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(request::words::REQUEST_STATE));

    // The account of the device: the request goes, marked for the lock.
    let view = requester.start_for_lock(&stage.owner.me(), &lock).await.expect("request");
    assert_eq!(view.phase, RequestPhase::Waiting);
    assert!(view.for_lock && requester.poll().for_lock);
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"));
    let e = requester.unlock(pin("4821"), &lock).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(request::words::NOT_COLLECTED));

    for t in &stage.trustees[..2] {
        let h = helper(&stage, t);
        h.lookup(view.link.as_deref().expect("link")).await.expect("looked up");
        h.confirm(true).await.expect("sent");
    }
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;

    // Its words never go to the restore of §7 or out before the lock opens.
    assert_eq!(requester.collected_words().err().map(|e| e.code).as_deref(), Some(request::words::REQUEST_STATE));
    let recorder = Recorder::of(&stage);
    let e = requester.finish(pin("4821"), Vault::Join, &recorder).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(request::words::REQUEST_STATE));
    assert!(guard(&recorder.0).is_empty());

    // The lock refuses the secret: the key stays together, nothing closed.
    *guard(&lock.refuse) = Some(code::BAD_REQUEST);
    let e = requester.unlock(pin("12"), &lock).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(code::BAD_REQUEST));
    assert_eq!(requester.poll().phase, RequestPhase::Collected);
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"));
    // Words of another key: «не открывает замок», the same.
    let other = LockedDevice::new(Some(stage.owner.me()), RecoveryKey::generate().expect("rk").words().to_string());
    let e = requester.unlock(pin("4821"), &other).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(request::words::NOT_THIS_LOCK));
    assert_eq!(requester.poll().phase, RequestPhase::Collected);
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"));
    assert!(guard(&lock.opened).is_empty() && guard(&other.opened).is_empty());

    // The lock opens with the words, the request is closed by T, the
    // session and T are gone, the words come back once.
    let Unlocked { words: shown, closed, answers_classical } = requester.unlock(pin("4821"), &lock).await.expect("unlocked");
    assert!(!answers_classical && guard(&lock.classical).is_empty());
    assert_eq!(shown, words);
    assert!(closed);
    assert_eq!(*guard(&lock.opened), [(words.clone(), "4821".to_string())]);
    assert_eq!(stage.fake.request_state().as_deref(), Some("closed"));
    assert_eq!(requester.poll().phase, RequestPhase::Idle);
    let e = requester.unlock(pin("4821"), &lock).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(request::words::REQUEST_STATE));
    // The key did not change: the words are what the owner wrote down.
    assert_eq!(RecoveryKey::from_words(&shown).expect("rk"), stage.rk);
}

/// A device without an identity cannot say whose it is: the key typed goes
/// unchecked (words of another key would end in `not_this_lock`). Thirty
/// minutes without `k` answers: nothing to open. A request of a clean
/// install never opens the lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_request_that_expires_opens_nothing() {
    let stage = stage().await;
    let device = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &device);
    let lock = LockedDevice::new(None, stage.rk.words().to_string());
    let view = requester.start_for_lock(&stage.owner.me(), &lock).await.expect("request");
    stage.fake.expire_request();
    stage.world.clock.store(view.expires_at.expect("end") + 1, Ordering::SeqCst);
    assert_eq!(requester.poll().phase, RequestPhase::Expired);
    let e = requester.unlock(pin("4821"), &lock).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(request::words::REQUEST_EXPIRED));
    assert!(guard(&lock.opened).is_empty());
    // A request of a clean install is not one for the lock.
    let clean = requester_of(&stage, &device);
    stage.fake.expire_request();
    clean.start(&stage.owner.me()).await.expect("request");
    assert!(!clean.poll().for_lock);
    let e = clean.unlock(pin("4821"), &lock).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(request::words::REQUEST_STATE));
}

// ── Task 5б: the wraps of the shares and of the answers (cloud-recovery.md 8.7)

/// The wraps of the shares of the set as the status keeps them, in the
/// order of the trusted people of the stage (Ann, Ben, Cid).
async fn forms_of(stage: &Stage) -> Vec<Option<bool>> {
    let people = stage.social.status().await.expect("status").people;
    stage
        .trustees
        .iter()
        .map(|t| people.iter().find(|p| p.pubkey == t.me()).expect("in the set").hybrid)
        .collect()
}

/// Point 1. A share goes hybrid to every trusted person with a key record
/// and classically only to one without (D5) — a set dealt before the
/// protection came, as no other can be since variant A; the device keeps
/// how each left, and the key is marked by the set: all hybrid, or
/// classical.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_leaves_hybrid_to_whoever_has_a_key_record() {
    let stage = stage_with([true, true, false], true).await;
    let address = escrow::address_of_key(&stage.rk).expect("address");
    for (t, want) in stage.trustees.iter().zip([true, true, false]) {
        assert_eq!(stage.world.wraps_to(social::T_SHARE, &t.me()), [want], "{}", t.me());
    }
    assert_eq!(forms_of(&stage).await, [Some(true), Some(true), Some(false)]);
    assert!(!escrow::shares_hybrid(stage.owner.boxed.as_ref(), &address).await.expect("hybrid"));
    assert_eq!(
        escrow::shares_withhold(stage.owner.boxed.as_ref(), &address).await.expect("withhold"),
        Some(escrow::WITHHELD_SHARES)
    );

    let stage = stage_with([true; 3], true).await;
    let address = escrow::address_of_key(&stage.rk).expect("address");
    for t in &stage.trustees {
        assert_eq!(stage.world.wraps_to(social::T_SHARE, &t.me()), [true]);
    }
    assert_eq!(forms_of(&stage).await, [Some(true); 3]);
    assert!(escrow::shares_hybrid(stage.owner.boxed.as_ref(), &address).await.expect("hybrid"));
    assert_eq!(escrow::shares_withhold(stage.owner.boxed.as_ref(), &address).await.expect("withhold"), None);

    // A share sent again (a pong without it) goes the same way, to Ann
    // alone (round 7 of the review, 5).
    let ann = &stage.trustees[0];
    let mut pong = Map::new();
    pong.insert("npub".into(), Value::String(stage.owner.me()));
    pong.insert("generation".into(), Value::from(set_generation(&stage.owner).await));
    pong.insert("have".into(), Value::Bool(false));
    stage.social.on_pong(&ann.me(), &pong).await.expect("pong");
    for t in &stage.trustees {
        let want: &[bool] = if t.me() == ann.me() { &[true, true] } else { &[true] };
        assert_eq!(stage.world.wraps_to(social::T_SHARE, &t.me()), want);
    }
}

/// The set as a build before round 7 kept it: no share of anyone in it,
/// and vcloud's record as that build wrote it — without a deal (a record
/// with one is never the write of a set that kept no shares, row 123).
async fn as_released(stage: &Stage) {
    let mut set = serde_json::to_value(social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set")).expect("json");
    for p in set["people"].as_array_mut().expect("people") {
        p.as_object_mut().expect("person").remove("share");
    }
    let json = serde_json::to_vec(&set).expect("json");
    stage.owner.boxed.put(social::KEY_TRUSTEES, &json).await.expect("kept");
    stage.fake.forget_deal();
}

/// R1: the shares of a set made by a released build (no mark at all, the
/// people in the box) sent again all hybrid leave hybrid, and the key is a
/// classical one for good: the old NIP-44 shares still rebuild it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shares_of_a_released_set_sent_again_hybrid_leave_the_key_classical() {
    let stage = stage_with([true; 3], true).await;
    let address = escrow::address_of_key(&stage.rk).expect("address");
    veydan_shell::seams::LockBox::delete(stage.owner.boxed.as_ref(), escrow::KEY_SHARES)
        .await
        .expect("a released build kept no marks");
    // Nor the shares: one sent again is a deal anew to everyone, under a
    // generation never used (round 7 of the review).
    as_released(&stage).await;
    let ann = &stage.trustees[0];
    let mut pong = Map::new();
    pong.insert("npub".into(), Value::String(stage.owner.me()));
    pong.insert("generation".into(), Value::from(set_generation(&stage.owner).await));
    pong.insert("have".into(), Value::Bool(false));
    stage.social.on_pong(&ann.me(), &pong).await.expect("pong");
    for t in &stage.trustees {
        assert_eq!(stage.world.wraps_to(social::T_SHARE, &t.me()), [true, true]);
    }
    assert!(!escrow::shares_hybrid(stage.owner.boxed.as_ref(), &address).await.expect("hybrid"));
    assert_eq!(
        escrow::shares_withhold(stage.owner.boxed.as_ref(), &address).await.expect("withhold"),
        Some(escrow::WITHHELD_SHARES)
    );
}

/// R5: the form of the shares of a reissue waits on the relays as a set
/// does. Without the protection silent relays change nothing — the form is
/// what the messenger holds, no refusal; with it they refuse the reissue
/// before anything is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_form_of_a_reissue_waits_on_the_relays_only_for_an_account_with_the_protection() {
    for (held, want) in [(false, Ok(Some(false))), (true, Err(social::words::TRUSTEE_KEY_UNKNOWN.to_string()))] {
        let stage = stage_with([true, true, false], held).await;
        stage.world.silence(true);
        let sent = stage.world.sent(social::T_SHARE);
        let form = ShareDelivery::form(&stage.social).await.map_err(|e| e.code);
        assert_eq!(form, want, "held: {held}");
        assert_eq!(stage.world.sent(social::T_SHARE), sent, "nothing sent");
    }
}

/// Point 1, what is never sent. Under a key whose escrow carried the
/// secret a set with one person without a key record is refused before
/// any share leaves (D25; since variant A, naming them:
/// `trustee_needs_update`), and a set all hybrid goes. A share decided
/// hybrid whose seal fails, or whose person lost the record since, does
/// not leave at all — not in a NIP-44 wrap either. Relays that do not
/// answer whether someone has a record send nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_share_leaves_classically_to_someone_whose_key_is_held_and_a_failed_seal_sends_nothing() {
    let stage = stage_with([true; 3], true).await;
    let (ann, ben, cid) = (&stage.trustees[0], &stage.trustees[1], &stage.trustees[2]);
    let address = escrow::address_of_key(&stage.rk).expect("address");
    escrow::mark_carried(stage.owner.boxed.as_ref(), &address).await.expect("carried");
    let word = |r: Result<social::TrusteesStatus, CloudError>| r.err().map(|e| e.code);

    // All hybrid under a key that carried the secret: it goes.
    stage.social.setup(3, stage.people.clone(), &stage.people).await.expect("a hybrid set");
    assert!(escrow::shares_hybrid(stage.owner.boxed.as_ref(), &address).await.expect("hybrid"));
    assert!(!escrow::exposed_to_shares(stage.owner.boxed.as_ref(), &address).await.expect("exposed"));
    let sent = stage.world.sent(social::T_SHARE);

    // Ben's seal fails: his share does not leave, in no wrap; it is owed
    // and the others go (round 7 of the review, 4).
    guard(&stage.world.relay).seal_fails.insert(ben.me());
    let owed_by = |set: &social::Trustees| -> Vec<String> { set.people.iter().filter(|p| p.owed).map(|p| p.pubkey.clone()).collect() };
    stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("the others went");
    assert_eq!(stage.world.wraps_to(social::T_SHARE, &ben.me()), [true, true], "nothing more to Ben");
    assert!(
        guard(&stage.world.relay).wraps.iter().filter(|(t, _, _)| t == social::T_SHARE).all(|(_, _, hybrid)| *hybrid),
        "no share in a NIP-44 wrap"
    );
    let after = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("set");
    assert_eq!((after.k, owed_by(&after)), (2, vec![ben.me()]));
    guard(&stage.world.relay).seal_fails.clear();

    // Cid's record is gone after the wraps were decided: decided hybrid,
    // his share does not leave in a NIP-44 wrap; it is owed.
    let forms = stage.social.set_form(&stage.people).await.expect("forms");
    assert_eq!(forms, [true; 3]);
    guard(&stage.world.relay).records.remove(&cid.me());
    stage.social.setup_formed(2, stage.people.clone(), &stage.people, Some(forms)).await.expect("the others went");
    let after = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("set");
    assert_eq!(owed_by(&after), vec![cid.me()]);
    assert!(stage.world.wraps_to(social::T_SHARE, &cid.me()).iter().all(|h| *h), "never a NIP-44 wrap to Cid");
    assert!(stage.world.wraps_to(social::T_SHARE, &ann.me()).iter().all(|h| *h));
    // Nor by the pass.
    stage.social.settle().await.expect("settled");
    assert!(stage.world.wraps_to(social::T_SHARE, &cid.me()).iter().all(|h| *h), "never a NIP-44 wrap to Cid");

    // Without his record now: he is not made a trusted person of this
    // account (variant A), and is named; nothing sent.
    let sent_now = stage.world.sent(social::T_SHARE);
    let refused = stage.social.setup(2, stage.people.clone(), &stage.people).await;
    let e = refused.expect_err("refused");
    assert_eq!(e.code, social::words::TRUSTEE_NEEDS_UPDATE);
    assert!(e.message.contains(&cid.me()) && !e.message.contains(&ann.me()), "{e}");
    assert_eq!(stage.world.sent(social::T_SHARE), sent_now);
    assert!(sent_now > sent);

    // The relays are silent: nobody's wrap is known, nothing is sent.
    stage.world.silence(true);
    let silent = stage.social.setup(2, stage.people.clone(), &stage.people).await;
    assert_eq!(word(silent).as_deref(), Some(social::words::TRUSTEE_KEY_UNKNOWN));
    assert_eq!(stage.world.sent(social::T_SHARE), sent_now);
    assert!(escrow::shares_hybrid(stage.owner.boxed.as_ref(), &address).await.expect("hybrid"), "the key keeps its form");
}

/// Point 6, the sending side. An account without the protection: the
/// relays are not asked (silent relays change nothing), the shares go as
/// the messenger holds the keys, as before task 5б.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_protection_nothing_is_asked_of_the_relays() {
    let world_silent = stage().await;
    world_silent.world.silence(true);
    let status = world_silent
        .social
        .setup(3, world_silent.people.clone(), &world_silent.people)
        .await
        .expect("no question, no wait");
    assert_eq!(status.k, 3);
    assert_eq!(forms_of(&world_silent).await, [Some(false); 3]);
}

/// An owner beside the stage, under the account of the fake: words issued
/// here by this build (no share of them out yet), the three people of the
/// stage approved, the post-quantum secret of the account held when
/// `protected`.
async fn owner_beside(stage: &Stage, nsec: [u8; 32], protected: bool) -> (Arc<Device>, Social, String) {
    let eve = Device::new(&stage.world, Some(nsec), "Eve");
    for t in &stage.trustees {
        stage.world.befriend(&eve.me(), &t.me());
    }
    let rk = RecoveryKey::generate().expect("rk");
    let address = escrow::address_of_key(&rk).expect("address");
    escrow::save_rk(eve.boxed.as_ref(), &rk, 1).await.expect("rk kept");
    escrow::note_top(eve.boxed.as_ref(), 1).await.expect("top");
    escrow::mark_shares(eve.boxed.as_ref(), &address, false).await.expect("made here");
    let pq: Option<Arc<dyn PqAccount>> = protected.then(|| Arc::new(Held::on()) as Arc<dyn PqAccount>);
    let social = serve_owner_with(eve.clone(), stage.api.clone(), pq).await;
    (eve, social, address)
}

/// Row 262 of §11 of internal/pq-plan.md, the owner's variant A
/// (2026-12-12): on an account with the protection someone without a key
/// record — an app from before it — is not made a trusted person. The
/// setup, its forms asked or given (`set_form`, then `setup_formed`, as the
/// command goes), refuses with `trustee_needs_update` before anything is
/// taken or written: no share, no set, no mark of the key, no generation,
/// no config on vcloud. The screen names them by `need_update`, in the
/// order of the set, and only by the relays' answer «no record»: relays
/// that do not answer name nobody, and the setup says
/// `trustee_key_unknown` as before. Once the person updates, the set goes
/// with every share hybrid and nothing of the words within reach of the
/// shares. Through the real deal and the relay of the tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn someone_without_a_key_record_is_named_and_not_made_a_trusted_person_of_a_protected_account() {
    let stage = stage().await;
    let (ann, ben, cid) = (&stage.trustees[0], &stage.trustees[1], &stage.trustees[2]);
    stage.world.record(&ann.me());
    stage.world.record(&ben.me());
    let (eve, social, address) = owner_beside(&stage, [0x55; 32], true).await;
    let people = eve.approved().await.expect("approved");
    let keys: Vec<String> = people.iter().map(|p| p.pubkey.clone()).collect();
    let word = |r: Result<social::TrusteesStatus, CloudError>| r.err().map(|e| e.code);

    assert_eq!(social.need_update(&keys).await.expect("asked"), [cid.me()]);
    let (kept, config, sent) = (eve.boxed.kept(), stage.fake.config(), stage.world.sent(social::T_SHARE));
    let refused = social.setup(2, people.clone(), &people).await.expect_err("refused");
    assert_eq!(refused.code, social::words::TRUSTEE_NEEDS_UPDATE);
    assert!(refused.message.contains(&cid.me()) && !refused.message.contains(&ann.me()), "{refused}");
    // The first step of the command, and the forms it gives the setup.
    assert_eq!(social.set_form(&people).await.err().map(|e| e.code).as_deref(), Some(social::words::TRUSTEE_NEEDS_UPDATE));
    let given = Some(people.iter().map(|p| p.pubkey != cid.me()).collect());
    assert_eq!(word(social.setup_formed(2, people.clone(), &people, given).await).as_deref(), Some(social::words::TRUSTEE_NEEDS_UPDATE));
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "no share left");
    assert_eq!(eve.boxed.kept(), kept, "nothing written in the box: no set, no mark, no generation");
    assert_eq!(stage.fake.config(), config, "no config on vcloud");
    assert_eq!(escrow::shares_of(eve.boxed.as_ref(), &address).await.expect("shares"), escrow::Shares::Never);
    assert!(!escrow::shares_reach(eve.boxed.as_ref(), &address).await.expect("reach"));

    // Not known is not «none»: silent relays name nobody, and the setup
    // says that the wrap is not known, as before.
    stage.world.silence(true);
    assert_eq!(social.need_update(&keys).await.expect("asked"), Vec::<String>::new());
    assert_eq!(word(social.setup(2, people.clone(), &people).await).as_deref(), Some(social::words::TRUSTEE_KEY_UNKNOWN));
    stage.world.silence(false);
    assert_eq!(eve.boxed.kept(), kept);

    // Cid updates: his record is there, and the set goes, all hybrid.
    stage.world.record(&cid.me());
    assert_eq!(social.need_update(&keys).await.expect("asked"), Vec::<String>::new());
    let status = social.setup(2, people.clone(), &people).await.expect("everyone has a key");
    assert!(status.configured && status.people.iter().all(|p| p.hybrid == Some(true)));
    for t in [ann, ben, cid] {
        assert_eq!(stage.world.wraps_to(social::T_SHARE, &t.me()).last(), Some(&true), "hybrid to {}", t.me());
    }
    assert!(escrow::shares_hybrid(eve.boxed.as_ref(), &address).await.expect("hybrid"));
    assert!(!escrow::shares_reach(eve.boxed.as_ref(), &address).await.expect("reach"), "no share rebuilds the words");
}

/// Variant A touches the accounts with the protection alone: without it a
/// set with someone without a key record is dealt as before — their share
/// classical, nothing asked of the relays, nobody named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_protection_someone_without_a_key_record_is_dealt_as_before() {
    let stage = stage().await;
    let (ann, cid) = (&stage.trustees[0], &stage.trustees[2]);
    stage.world.record(&ann.me());
    let (eve, social, address) = owner_beside(&stage, [0x56; 32], false).await;
    let people = eve.approved().await.expect("approved");
    let keys: Vec<String> = people.iter().map(|p| p.pubkey.clone()).collect();
    assert_eq!(social.need_update(&keys).await.expect("nothing asked"), Vec::<String>::new());
    stage.world.silence(true);
    assert_eq!(social.need_update(&keys).await.expect("nothing asked"), Vec::<String>::new());
    stage.world.silence(false);
    let status = social.setup(2, people.clone(), &people).await.expect("dealt as before");
    assert!(status.configured);
    assert_eq!(stage.world.wraps_to(social::T_SHARE, &ann.me()).last(), Some(&true));
    assert_eq!(stage.world.wraps_to(social::T_SHARE, &cid.me()).last(), Some(&false), "classical, as before");
    assert_eq!(
        escrow::shares_withhold(eve.boxed.as_ref(), &address).await.expect("withhold"),
        Some(escrow::WITHHELD_SHARES)
    );
}

/// The command of the setup, as the screen calls it: on an account with
/// the protection the person without a key record is refused before the
/// escrow is looked at or written with the numbers of the set, and the
/// command the picker asks first names them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_command_of_the_setup_names_who_must_update_before_the_escrow() {
    let stage = stage().await;
    let cid = &stage.trustees[2];
    for t in &stage.trustees[..2] {
        stage.world.record(&t.me());
    }
    let app = tauri::test::mock_app();
    let handle = app.handle().clone();
    veydan_shell::provide::<dyn PeerNotes, _, _>(&handle, stage.owner.clone() as Arc<dyn PeerNotes>);
    veydan_shell::provide::<dyn Contacts, _, _>(&handle, stage.owner.clone() as Arc<dyn Contacts>);
    veydan_shell::provide::<dyn LockBox, _, _>(&handle, stage.owner.boxed.clone() as Arc<dyn LockBox>);
    veydan_shell::provide::<dyn CloudApi, _, _>(&handle, stage.api.clone());
    veydan_shell::provide::<dyn veydan_shell::seams::Signer, _, _>(&handle, escrow::testing::signer([0x3f; 32]));
    veydan_shell::provide::<dyn PqAccount, _, _>(&handle, Arc::new(Held::on()) as Arc<dyn PqAccount>);
    let keys: Vec<String> = stage.people.iter().map(|p| p.pubkey.clone()).collect();
    let named = social::cloud_trustees_need_update(keys, handle.clone()).await.expect("asked");
    assert_eq!(named, [cid.me()]);
    let (kept, config, sent) = (stage.owner.boxed.kept(), stage.fake.config(), stage.world.sent(social::T_SHARE));
    let e = social::cloud_trustees_setup(2, stage.people.clone(), handle.clone()).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::TRUSTEE_NEEDS_UPDATE));
    assert_eq!((stage.owner.boxed.kept(), stage.fake.config(), stage.world.sent(social::T_SHARE)), (kept, config, sent));
    let bad = social::cloud_trustees_need_update(vec!["not a key".into()], handle).await.err().map(|e| e.code);
    assert_eq!(bad.as_deref(), Some(code::BAD_REQUEST));
}

/// Answers forged by whoever reads the request: the owner's npub and the
/// right generation, shares of keys of their own — a whole set of `other`
/// cut as 2 of 3 and as 3 of 5, and six sets of yet another key cut as 2
/// of 5, from 33 senders. `other` is returned.
async fn forge(stage: &Stage) -> RecoveryKey {
    let open = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open");
    let t_pub = open.temp_pub.clone().expect("t");
    let npub = social::unhex32(&stage.owner.me()).expect("hex");
    let other = RecoveryKey::generate().expect("rk");
    let mut forged = veydan_recovery::shamir::split(&other, &npub, 1, 2, 3).expect("split");
    forged.extend(veydan_recovery::shamir::split(&other, &npub, 1, 3, 5).expect("split"));
    let many = RecoveryKey::generate().expect("rk");
    for _ in 0..6 {
        forged.extend(veydan_recovery::shamir::split(&many, &npub, 1, 2, 5).expect("split"));
    }
    for (i, share) in forged.iter().enumerate() {
        let mut fields = Map::new();
        fields.insert("request_id".into(), Value::String(open.request_id.clone()));
        fields.insert("t_pub".into(), Value::String(t_pub.clone()));
        fields.insert("generation".into(), Value::from(1));
        fields.insert("share".into(), Value::String(B64.encode(share.to_bytes().as_slice())));
        let mut note = Note::new(trustee::T_ANSWER, fields);
        note.from = Some(format!("{:064x}", i + 1));
        for tx in listeners_of(&stage.world, &t_pub) {
            tx.send(note.clone()).await.expect("heard");
        }
    }
    other
}

/// The first two trustees of `stage` answer, and are heard.
async fn two_confirm(stage: &Stage, requester: &Requester) {
    for person in &stage.trustees[..2] {
        let help = helper(stage, person);
        help.lookup(&stage.owner.me()).await.expect("seen");
        help.confirm(true).await.expect("sent");
    }
    let real: Vec<String> = stage.trustees[..2].iter().map(|t| t.me()).collect();
    until("the real answers are in", || {
        let view = requester.poll();
        real.iter().all(|r| view.confirmed.iter().any(|c| &c.npub == r && !c.forged))
    })
    .await;
    // An answer is confirmed before its group is put together outside the
    // lock of the session: the real key is a candidate only a moment later
    // (round 12 of the review, 7).
    let words = stage.rk.words().to_string();
    until("the real key is a candidate", || requester.holds_candidate(&words)).await;
}

/// N4 of the second re-review: `temp_pub` and `request_id` are public, so
/// anyone can answer a request with a share of the owner's npub and the
/// right generation but of another key (another commit, `k` or `n`). Such
/// answers — a few, more than a combine takes, a whole set of a key whose
/// escrow is of another account — never stand in the way of the `k` real
/// ones, and never restore another account.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forged_answers_never_veto_the_real_ones() {
    let stage = stage_with([false; 3], false).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let other = forge(&stage).await;
    two_confirm(&stage, &requester).await;
    // The forger keeps an escrow of an account of his own under his words.
    let recorder = Recorder::of(&stage).with(&other.words(), &"f".repeat(64));
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
    assert_eq!(guard(&recorder.0).as_slice(), [stage.rk.words().to_string()], "only the real key restores");
}

/// Third review, 1: a forger keeps bytes that do not open under the words
/// of his own key; that candidate is not the key either, and the real one
/// restores after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forged_key_over_garbage_never_vetoes_the_real_one() {
    let stage = stage_with([false; 3], false).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let other = forge(&stage).await;
    two_confirm(&stage, &requester).await;
    let recorder = Recorder::of(&stage).garbage(&other.words());
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
}

/// N4 from the locked screen: the forged keys do not open the lock, the
/// real one does after them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forged_answers_never_keep_a_lock_closed() {
    let stage = stage_with([false; 3], false).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let lock = LockedDevice::new(Some(stage.owner.me()), stage.rk.words().to_string());
    requester.start_for_lock(&stage.owner.me(), &lock).await.expect("request");
    forge(&stage).await;
    two_confirm(&stage, &requester).await;
    let unlocked = requester.unlock(pin("4821"), &lock).await.expect("unlocked");
    assert_eq!(unlocked.words, stage.rk.words().to_string());
}

/// N7 of the second re-review: the same share of one person again, now
/// without the post-quantum seal, makes the answer classical: the share
/// left classically once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_share_again_without_the_seal_is_counted_as_classical() {
    let stage = stage_with([false; 3], false).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let ann = &stage.trustees[0];
    let help = helper(&stage, ann);
    help.lookup(&stage.owner.me()).await.expect("seen");
    assert!(help.confirm(true).await.expect("sent").hybrid);
    until("Ann is heard", || requester.poll().confirmed.len() == 1).await;
    ann.make_old();
    let help = helper(&stage, ann);
    help.lookup(&stage.owner.me()).await.expect("seen");
    assert!(!help.confirm(true).await.expect("sent").hybrid);
    until("Ann is heard again", || requester.poll().confirmed.iter().all(|c| !c.hybrid)).await;
    let help = helper(&stage, &stage.trustees[1]);
    help.lookup(&stage.owner.me()).await.expect("seen");
    assert!(help.confirm(true).await.expect("sent").hybrid);
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let recorder = Recorder::of(&stage);
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert!(recovered.answers_classical);
    let index = trustee::share_of(ann.shares.as_ref(), &stage.owner.me()).await.expect("share").expect("kept").1.index;
    assert_eq!(*guard(&recorder.2), [request::ClassicalAnswers { indexes: vec![index], k: 2 }]);
}

/// Finding 12 of the re-review: a classical answer that comes after the
/// key is together, before the restore, is still counted — the share left
/// classically whether the key needed it or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_classical_answer_after_the_key_is_together_is_still_counted() {
    let stage = stage_with([false; 3], false).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let t_pub = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open").temp_pub.expect("t");
    for person in &stage.trustees[..2] {
        let help = helper(&stage, person);
        help.lookup(&stage.owner.me()).await.expect("seen");
        assert!(help.confirm(true).await.expect("sent").hybrid);
    }
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let cid = &stage.trustees[2];
    cid.make_old();
    let help = helper(&stage, cid);
    help.lookup(&stage.owner.me()).await.expect("seen");
    assert!(!help.confirm(true).await.expect("sent").hybrid);
    heard_through(listeners_of(&stage.world, &t_pub)).await;
    let recorder = Recorder::of(&stage);
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert!(recovered.answers_classical);
    let index = trustee::share_of(cid.shares.as_ref(), &stage.owner.me()).await.expect("share").expect("kept").1.index;
    assert_eq!(*guard(&recorder.2), [request::ClassicalAnswers { indexes: vec![index], k: 2 }]);
}

/// N8 of the second re-review: the key is put together at the `k` of the
/// shares, whatever the server says.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_key_comes_together_at_the_threshold_of_the_shares() {
    let stage = stage().await;
    stage.fake.set_config_k(3);
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    assert_eq!(requester.start(&stage.owner.me()).await.expect("request").k, 3);
    for person in &stage.trustees[..2] {
        let help = helper(&stage, person);
        help.lookup(&stage.owner.me()).await.expect("seen");
        help.confirm(true).await.expect("sent");
    }
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let recorder = Recorder::of(&stage);
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
}

/// Finding 5 of the re-review: the threshold the classical answers are
/// counted against is the one of the shares that were put together (the
/// least of it and the server's), and only the answers of that generation
/// count — a stale share of another generation is no share of this key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_classical_answers_are_counted_by_the_shares_that_were_put_together() {
    // The server says 3, the shares 2: all three answer classically.
    let stage = stage().await;
    stage.fake.set_config_k(3);
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    for person in &stage.trustees {
        person.make_old();
        let help = helper(&stage, person);
        help.lookup(&stage.owner.me()).await.expect("seen");
        assert!(!help.confirm(true).await.expect("sent").hybrid);
    }
    // Together at two (N8), the third counted as it comes after.
    until("the three answers are in", || {
        let view = requester.poll();
        view.phase == RequestPhase::Collected && view.confirmed.len() == 3
    })
    .await;
    let recorder = Recorder::of(&stage);
    requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    let answers = guard(&recorder.2).clone();
    assert_eq!((answers[0].indexes.len(), answers[0].k), (3, 2), "the threshold of the shares");

    // A stale classical share of another generation, then two hybrid
    // answers of the key: nothing of this key went classically.
    let stage = stage_with([false; 3], false).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let open = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open");
    let t_pub = open.temp_pub.clone().expect("t");
    let older = veydan_recovery::shamir::split(&stage.rk, &social::unhex32(&stage.owner.me()).expect("hex"), 0, 2, 3).expect("split");
    let mut fields = Map::new();
    fields.insert("request_id".into(), Value::String(open.request_id.clone()));
    fields.insert("t_pub".into(), Value::String(t_pub.clone()));
    fields.insert("generation".into(), Value::from(0));
    fields.insert("share".into(), Value::String(B64.encode(older[2].to_bytes().as_slice())));
    let mut stale = Note::new(trustee::T_ANSWER, fields);
    stale.from = Some(stage.trustees[2].me());
    for tx in listeners_of(&stage.world, &t_pub) {
        tx.send(stale.clone()).await.expect("heard");
    }
    heard_through(listeners_of(&stage.world, &t_pub)).await;
    for person in &stage.trustees[..2] {
        let help = helper(&stage, person);
        help.lookup(&stage.owner.me()).await.expect("seen");
        assert!(help.confirm(true).await.expect("sent").hybrid);
    }
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let recorder = Recorder::of(&stage);
    requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert_eq!(
        *guard(&recorder.2),
        [request::ClassicalAnswers { indexes: vec![], k: 2 }],
        "the stale share is not of this key"
    );
}

/// Finding 3 of the re-review: the request is made, but the key of the
/// answers is not offered again for its term, and the first offer ends
/// before the request does (the proof took more than the day the offer
/// outlives a request by, row 150; five minutes before it) — T is
/// dropped, and the request is closed with it, so that the person can ask
/// again at once (no `request_open` for half an hour).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_whose_key_is_not_offered_again_is_closed_at_once() {
    let stage = stage_with([true; 3], true).await;
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    guard(&stage.world.relay).offers_fail_after = Some(1);
    guard(&stage.world.relay).offer_takes = 13 * 3600;
    let failed = requester.start(&stage.owner.me()).await.err().map(|e| e.code);
    assert_eq!(failed.as_deref(), Some(code::TRANSPORT));
    assert_eq!(stage.fake.request_state().as_deref(), Some("expired"), "abandoned: nothing left open, no card");
    guard(&stage.world.relay).offers_fail_after = None;
    guard(&stage.world.relay).offer_takes = 0;
    let again = requester_of(&stage, &Device::new(&stage.world, None, ""));
    assert_eq!(again.start(&stage.owner.me()).await.expect("asked again").phase, RequestPhase::Waiting);
}

/// N5 of the second re-review: the key is not offered again, but the first
/// offer outlives the request — the request goes on under it, nothing is
/// closed (a close would tell the owner «восстановлен» of a request that
/// restored nothing), and the answers come hybrid.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_whose_first_key_outlives_it_goes_on_under_that_key() {
    let stage = stage_with([true; 3], true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    guard(&stage.world.relay).offers_fail_after = Some(1);
    let view = requester.start(&stage.owner.me()).await.expect("request");
    assert_eq!(view.phase, RequestPhase::Waiting);
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"));
    for person in &stage.trustees[..2] {
        let help = helper(&stage, person);
        help.lookup(&stage.owner.me()).await.expect("seen");
        assert!(help.confirm(true).await.expect("sent").hybrid);
    }
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
}

/// N6 of the second re-review: the request is made but T cannot listen —
/// the request is closed at once, as in finding 3, and may be made again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_whose_key_cannot_listen_is_closed_at_once() {
    let stage = stage_with([true; 3], true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    guard(&stage.world.relay).listen_fails = true;
    let failed = requester.start(&stage.owner.me()).await.err().map(|e| e.code);
    assert_eq!(failed.as_deref(), Some(code::TRANSPORT));
    assert_eq!(stage.fake.request_state().as_deref(), Some("expired"), "abandoned: nothing left open, no card");
    guard(&stage.world.relay).listen_fails = false;
    let again = requester_of(&stage, &Device::new(&stage.world, None, ""));
    assert_eq!(again.start(&stage.owner.me()).await.expect("asked again").phase, RequestPhase::Waiting);
}

/// Point 2. The asking device offers a one-time key of the answers; a
/// trusted device of this build seals its share to it, one of an older
/// build answers classically, and the asking side counts which. One
/// classical answer and the words are classical ones after the restore.
/// Relays that do not answer, or a key this build does not read: nothing
/// is sent. An asking device of an older build offers no key, and a share
/// that came hybrid does not answer it (R2).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_goes_hybrid_to_the_key_of_the_request_and_classically_from_an_old_build() {
    let stage = stage_with([true; 3], true).await;
    let (ann, ben) = (&stage.trustees[0], &stage.trustees[1]);
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    requester.start(&stage.owner.me()).await.expect("request");
    let t_pub = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open").temp_pub.expect("t");
    assert!(matches!(guard(&stage.world.relay).offers.get(&t_pub), Some(AnswerKey::Key(_))));

    // Ann, this build: the look-up says it, the answer is hybrid.
    let help = helper(&stage, ann);
    assert_eq!(help.lookup(&stage.owner.me()).await.expect("seen").sealed, Some(true));
    assert!(help.confirm(true).await.expect("sent").hybrid);

    // Silent relays at «Подтвердить»: nothing goes.
    let answers = stage.world.sent(trustee::T_ANSWER);
    let help = helper(&stage, ben);
    help.lookup(&stage.owner.me()).await.expect("seen");
    stage.world.silence(true);
    assert_eq!(help.confirm(true).await.err().map(|e| e.code).as_deref(), Some(code::TRANSPORT));
    stage.world.silence(false);
    assert_eq!(stage.world.sent(trustee::T_ANSWER), answers);

    // Ben, an older build: NIP-44, as before. It kept no word of the wrap
    // its share came in.
    ben.make_old();
    an_older_build(ben, &stage.owner.me()).await;
    let help = helper(&stage, ben);
    assert_eq!(help.lookup(&stage.owner.me()).await.expect("seen").sealed, Some(false));
    assert!(!help.confirm(true).await.expect("sent").hybrid);
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let mut confirmed = requester.poll().confirmed;
    confirmed.sort_by(|a, b| a.npub.cmp(&b.npub));
    let mut want = vec![(ann.me(), true), (ben.me(), false)];
    want.sort();
    assert_eq!(confirmed.iter().map(|c| (c.npub.clone(), c.hybrid)).collect::<Vec<_>>(), want);
    assert_eq!(stage.world.wraps_to(trustee::T_ANSWER, &t_pub).iter().filter(|h| !**h).count(), 1);

    let recorder = Recorder::of(&stage);
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert!(recovered.answers_classical);
    assert_eq!(*guard(&recorder.1), [true], "the restore writes the words down as classical ones");
    let index = trustee::share_of(ben.shares.as_ref(), &stage.owner.me()).await.expect("share").expect("kept").1.index;
    assert_eq!(
        *guard(&recorder.2),
        [request::ClassicalAnswers { indexes: vec![index], k: 2 }],
        "the share that came classically, with the threshold (R4)"
    );

    // A key of the answers this build does not read: Cid sends nothing.
    let stage = stage_with([true; 3], true).await;
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    requester.start(&stage.owner.me()).await.expect("request");
    let t_pub = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open").temp_pub.expect("t");
    guard(&stage.world.relay).offers.insert(t_pub.clone(), AnswerKey::Unreadable);
    let help = helper(&stage, &stage.trustees[2]);
    assert_eq!(help.lookup(&stage.owner.me()).await.expect("seen").sealed, None);
    let answers = stage.world.sent(trustee::T_ANSWER);
    assert_eq!(
        help.confirm(true).await.err().map(|e| e.code).as_deref(),
        Some(trustee::words::UPDATE_NEEDED)
    );
    assert_eq!(stage.world.sent(trustee::T_ANSWER), answers);
    requester.cancel().await;

    // An asking device of an older build: no key is offered, the request
    // goes, and the answers of this build go classically.
    stage.fake.expire_request();
    let old = Device::new(&stage.world, None, "");
    old.make_old();
    let requester = requester_of(&stage, &old);
    requester.start(&stage.owner.me()).await.expect("request");
    let t_pub = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open").temp_pub.expect("t");
    assert!(!guard(&stage.world.relay).offers.contains_key(&t_pub));
    // A share that came hybrid does not answer it classically (R2): such
    // an app cannot open the escrow of a set all hybrid anyway.
    let help = helper(&stage, &stage.trustees[0]);
    assert_eq!(help.lookup(&stage.owner.me()).await.expect("seen").sealed, None);
    assert_eq!(
        help.confirm(true).await.err().map(|e| e.code).as_deref(),
        Some(trustee::words::ANSWER_KEY_MISSING)
    );
    assert!(stage.world.wraps_to(trustee::T_ANSWER, &t_pub).is_empty());

    // An asking device whose relays take nothing: no request at all.
    requester.cancel().await;
    stage.fake.expire_request();
    let quiet = Device::new(&stage.world, None, "");
    let before = stage.fake.requests();
    stage.world.silence(true);
    let refused = requester_of(&stage, &quiet).start(&stage.owner.me()).await;
    assert_eq!(refused.err().map(|e| e.code).as_deref(), Some(code::TRANSPORT));
    assert_eq!(stage.fake.requests(), before, "the server heard nothing");
}

/// R3: the key event of the answers is offered before the request and
/// again once it is made, later, to the term of the request and a day
/// more. An event that expired is never «an old app»: whatever
/// wrap the share came in, nothing is sent (`recovery_answer_key_missing`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_key_of_the_answers_follows_the_request_and_an_expired_one_sends_nothing() {
    let stage = stage_with([true, true, false], true).await;
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    requester.start(&stage.owner.me()).await.expect("request");
    let request = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open");
    let t_pub = request.temp_pub.clone().expect("t");
    let offered: Vec<(u64, u64)> = guard(&stage.world.relay)
        .offered
        .iter()
        .filter(|(t, _, _)| *t == t_pub)
        .map(|(_, at, until)| (*at, *until))
        .collect();
    assert_eq!(offered.len(), 2, "{offered:?}");
    assert!(offered[1].0 > offered[0].0, "the later one replaces the first");
    assert_eq!(offered[1].1, request.expires_at + 24 * 3600, "a day past the request (row 150)");

    guard(&stage.world.relay).offers.insert(t_pub.clone(), AnswerKey::Expired);
    let answers = stage.world.sent(trustee::T_ANSWER);
    for t in [&stage.trustees[0], &stage.trustees[2]] {
        let help = helper(&stage, t);
        assert_eq!(help.lookup(&stage.owner.me()).await.expect("seen").sealed, None);
        assert_eq!(
            help.confirm(true).await.err().map(|e| e.code).as_deref(),
            Some(trustee::words::ANSWER_KEY_MISSING)
        );
    }
    assert_eq!(stage.world.sent(trustee::T_ANSWER), answers, "nothing sent");
}

/// The same share again in a wrap of unknown form (read again from the
/// archive, synced: not hybrid) never takes «came hybrid» back; another
/// share of the same generation writes its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_read_again_keeps_the_wrap_it_first_came_in() {
    let stage = stage_with([true; 3], true).await;
    let ann = &stage.trustees[0];
    let owner = stage.owner.me();
    let (g, share) = trustee::share_of(ann.shares.as_ref(), &owner).await.expect("share").expect("kept");
    assert_eq!(trustee::came_hybrid(ann.shares.as_ref(), &owner, g, &share).await.expect("came"), Some(true));
    let mut fields = Map::new();
    fields.insert("share".into(), Value::String(B64.encode(share.to_bytes().as_slice())));
    let side = TrusteeSide::new(ann.clone(), ann.shares.clone()).with_clock(stage.world.clock());
    side.on_share(&owner, &fields, false).await.expect("again");
    assert_eq!(trustee::came_hybrid(ann.shares.as_ref(), &owner, g, &share).await.expect("came"), Some(true));
}

/// Finding 4: what refuses a classical answer is the owner's word in the
/// share — set only for a set all hybrid of an account with the
/// protection — not the wrap it came in. A share that came hybrid of an
/// account without the protection, or of a set with someone classical,
/// answers an asking app of an older build as before: no lock-out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_set_all_hybrid_of_a_protected_account_refuses_an_old_asking_app() {
    for (records, held, refused) in [([true; 3], false, false), ([true, true, false], true, false), ([true; 3], true, true)] {
        let stage = stage_with(records, held).await;
        let ann = &stage.trustees[0];
        let old = Device::new(&stage.world, None, "");
        old.make_old();
        let requester = requester_of(&stage, &old);
        requester.start(&stage.owner.me()).await.expect("request");
        let help = helper(&stage, ann);
        let sealed = help.lookup(&stage.owner.me()).await.expect("seen").sealed;
        let sent = help.confirm(true).await;
        if refused {
            assert_eq!(sealed, None);
            assert_eq!(sent.err().map(|e| e.code).as_deref(), Some(trustee::words::ANSWER_KEY_MISSING));
        } else {
            assert_eq!(sealed, Some(false), "records {records:?}, held {held}");
            assert!(!sent.expect("answered").hybrid);
        }
    }
}

/// A box whose next `put` to a key that ends (or does not end) with
/// `:wrap` fails, as a store that fails between two writes.
struct Flaky {
    inner: MemoryBox,
    fail: Mutex<Option<bool>>,
}

impl veydan_shell::seams::LockBox for Flaky {
    fn get<'a>(&'a self, key: &'a str) -> SeamFuture<'a, Option<Zeroizing<Vec<u8>>>> {
        self.inner.get(key)
    }
    fn put<'a>(&'a self, key: &'a str, value: &'a [u8]) -> SeamFuture<'a, ()> {
        let wrap = key.ends_with(":wrap");
        let share = !wrap && key.contains(':');
        let fails = {
            let mut fail = guard(&self.fail);
            match *fail {
                Some(true) if wrap => fail.take().is_some(),
                Some(false) if share => fail.take().is_some(),
                _ => false,
            }
        };
        if fails {
            return Box::pin(async { Err(CloudError::new(code::STORAGE, "the box failed")) });
        }
        self.inner.put(key, value)
    }
    fn delete<'a>(&'a self, key: &'a str) -> SeamFuture<'a, ()> {
        self.inner.delete(key)
    }
}

/// Finding 8: a store that fails between the share and the word kept
/// beside it never leaves a share of a set all hybrid without its word,
/// whichever of the two writes fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_write_never_leaves_a_hybrid_share_without_its_word() {
    let stage = stage_with([true; 3], true).await;
    let ann = &stage.trustees[0];
    let owner = stage.owner.me();
    let npub = social::unhex32(&owner).expect("hex");
    let fields_of = |share: &veydan_recovery::Share| {
        let mut fields = Map::new();
        fields.insert("share".into(), Value::String(B64.encode(share.to_bytes().as_slice())));
        fields.insert("set".into(), Value::String(trustee::SET_HYBRID.into()));
        fields
    };
    for fail_the_word in [true, false] {
        let boxed = Arc::new(Flaky { inner: MemoryBox::default(), fail: Mutex::new(None) });
        let side = TrusteeSide::new(ann.clone(), boxed.clone()).with_clock(stage.world.clock());
        let first = veydan_recovery::shamir::split(&stage.rk, &npub, 1, 2, 3).expect("split");
        side.on_share(&owner, &fields_of(&first[0]), true).await.expect("kept");
        let again = veydan_recovery::shamir::split(&stage.rk, &npub, 1, 2, 3).expect("split");
        *guard(&boxed.fail) = Some(fail_the_word);
        assert!(side.on_share(&owner, &fields_of(&again[0]), true).await.is_err());
        let (_, kept) = trustee::share_of(boxed.as_ref(), &owner).await.expect("share").expect("kept");
        assert!(
            trustee::set_hybrid(boxed.as_ref(), &owner, 1, &kept).await.expect("set"),
            "the word fails: {fail_the_word}"
        );
    }
}

/// Third review (in place of N3): a set all hybrid sent while the account
/// had no protection went without `set: "hybrid"`; the secret never goes
/// into the escrow under that key, and the key is to be issued anew. A set
/// sent with the word carries it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_sent_before_the_protection_never_gets_the_secret() {
    for (held, withheld) in [(false, Some("set_before_protection")), (true, None)] {
        let stage = stage_with([true; 3], held).await;
        let address = escrow::address_of_key(&stage.rk).expect("address");
        let boxed = stage.owner.boxed.as_ref();
        assert!(escrow::shares_hybrid(boxed, &address).await.expect("hybrid"), "held: {held}");
        assert_eq!(escrow::shares_withhold(boxed, &address).await.expect("withhold"), withheld, "held: {held}");
        assert_eq!(escrow::needs_reissue(boxed, &address).await.expect("reissue"), !held, "held: {held}");
        // A send of the same key later, with the protection on, does not
        // change what the first one was.
        escrow::mark_sent_hybrid(boxed, &address).await.expect("again");
        assert_eq!(escrow::shares_withhold(boxed, &address).await.expect("withhold"), withheld, "held: {held}");
    }
}

/// Third review: the trusted person keeps the word by the commit of the
/// key — a share of the same key that comes later without the word (cut
/// anew, from the archive, from another device) is still one of a set all
/// hybrid.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_word_on_a_key_stays_with_every_share_of_it() {
    let stage = stage_with([true; 3], true).await;
    let ann = &stage.trustees[0];
    let owner = stage.owner.me();
    let npub = social::unhex32(&owner).expect("hex");
    let boxed = Arc::new(MemoryBox::default());
    let side = TrusteeSide::new(ann.clone(), boxed.clone()).with_clock(stage.world.clock());
    let fields_of = |share: &veydan_recovery::Share, word: bool| {
        let mut fields = Map::new();
        fields.insert("share".into(), Value::String(B64.encode(share.to_bytes().as_slice())));
        if word {
            fields.insert("set".into(), Value::String(trustee::SET_HYBRID.into()));
        }
        fields
    };
    let told = veydan_recovery::shamir::split(&stage.rk, &npub, 1, 2, 3).expect("split");
    side.on_share(&owner, &fields_of(&told[0], true), true).await.expect("kept");
    let late = veydan_recovery::shamir::split(&stage.rk, &npub, 1, 2, 3).expect("split");
    side.on_share(&owner, &fields_of(&late[0], false), true).await.expect("kept");
    let (_, kept) = trustee::share_of(boxed.as_ref(), &owner).await.expect("share").expect("kept");
    assert_eq!(kept, late[0], "the later share is the one kept");
    assert!(trustee::set_hybrid(boxed.as_ref(), &owner, 1, &kept).await.expect("set"), "the word stays with the key");
    // Another key of the same generation does not inherit it.
    let other = RecoveryKey::generate().expect("rk");
    let theirs = veydan_recovery::shamir::split(&other, &npub, 1, 2, 3).expect("split");
    side.on_share(&owner, &fields_of(&theirs[0], false), true).await.expect("kept");
    let (_, kept) = trustee::share_of(boxed.as_ref(), &owner).await.expect("share").expect("kept");
    assert!(!trustee::set_hybrid(boxed.as_ref(), &owner, 1, &kept).await.expect("set"));
}

/// N10 of the second re-review: a record beside a kept share that does
/// not read (cut, damaged) fails closed — the share is taken as one of a
/// set all hybrid, and no classical answer of it leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_beside_a_share_that_does_not_read_fails_closed() {
    let stage = stage_with([true; 3], true).await;
    let ann = &stage.trustees[0];
    let owner = stage.owner.me();
    let (generation, share) = trustee::share_of(ann.shares.as_ref(), &owner).await.expect("share").expect("kept");
    veydan_shell::seams::LockBox::put(ann.shares.as_ref(), &format!("{owner}:{generation}:wrap"), b"{\"sha256\":")
        .await
        .expect("damaged");
    assert!(trustee::set_hybrid(ann.shares.as_ref(), &owner, generation, &share).await.expect("set"));
}

/// R2: a share of a set all hybrid of a protected account never leaves in
/// a NIP-44 answer. A relay that hides the key event of the answers gets
/// nothing from Ann (`recovery_answer_key_missing`, the look-up says not
/// known), nor does a messenger that cannot ask. A later set in which
/// Ann's share comes classically does not inherit the word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_of_a_set_all_hybrid_never_answers_classically() {
    let stage = stage_with([true; 3], true).await;
    let ann = &stage.trustees[0];
    let (g, share) = trustee::share_of(ann.shares.as_ref(), &stage.owner.me()).await.expect("share").expect("kept");
    assert!(trustee::set_hybrid(ann.shares.as_ref(), &stage.owner.me(), g, &share).await.expect("set"));
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    requester.start(&stage.owner.me()).await.expect("request");
    let t_pub = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open").temp_pub.expect("t");
    // The relay hides the key event.
    guard(&stage.world.relay).offers.remove(&t_pub);

    let answers = stage.world.sent(trustee::T_ANSWER);
    let help = helper(&stage, ann);
    assert_eq!(help.lookup(&stage.owner.me()).await.expect("seen").sealed, None);
    assert_eq!(
        help.confirm(true).await.err().map(|e| e.code).as_deref(),
        Some(trustee::words::ANSWER_KEY_MISSING)
    );
    // Its messenger cannot ask: the same.
    ann.make_old();
    let help = helper(&stage, ann);
    help.lookup(&stage.owner.me()).await.expect("seen");
    assert_eq!(
        help.confirm(true).await.err().map(|e| e.code).as_deref(),
        Some(trustee::words::ANSWER_KEY_MISSING)
    );
    assert_eq!(stage.world.sent(trustee::T_ANSWER), answers, "nothing sent");
    assert!(stage.world.wraps_to(trustee::T_ANSWER, &t_pub).is_empty());
    requester.cancel().await;

    // A set in which Ann has no key record: her share comes classically,
    // and answers as one. (A classical set of a key once told the word is
    // still told: the word stays with the key, third review.)
    let stage = stage_with([false, true, true], true).await;
    let ann = &stage.trustees[0];
    let (g, share) = trustee::share_of(ann.shares.as_ref(), &stage.owner.me()).await.expect("share").expect("kept");
    assert_eq!(
        trustee::came_hybrid(ann.shares.as_ref(), &stage.owner.me(), g, &share).await.expect("came"),
        Some(false)
    );
    assert!(!trustee::set_hybrid(ann.shares.as_ref(), &stage.owner.me(), g, &share).await.expect("set"));
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    requester.start(&stage.owner.me()).await.expect("request");
    let t_pub = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open").temp_pub.expect("t");
    guard(&stage.world.relay).offers.remove(&t_pub);
    let help = helper(&stage, ann);
    help.lookup(&stage.owner.me()).await.expect("seen");
    assert!(!help.confirm(true).await.expect("sent").hybrid);
}

/// Point 2 on the locked screen: a classical answer is written down once
/// the lock is open, again when the store fails once (R8), and the screen
/// is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_classical_answer_to_the_locked_screen_is_written_down_after_the_lock_opens() {
    let stage = stage_with([true; 3], true).await;
    let device = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &device);
    let words = stage.rk.words().to_string();
    let lock = LockedDevice::new(Some(stage.owner.me()), words.clone());
    // R8: the store fails once; the mark is tried again and lands.
    *guard(&lock.mark_fails) = 1;
    requester.start_for_lock(&stage.owner.me(), &lock).await.expect("request");
    // An older build, which kept no word of the wrap its share came in.
    stage.trustees[0].make_old();
    an_older_build(&stage.trustees[0], &stage.owner.me()).await;
    for t in &stage.trustees[..2] {
        let help = helper(&stage, t);
        help.lookup(&stage.owner.me()).await.expect("seen");
        help.confirm(true).await.expect("sent");
    }
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let unlocked = requester.unlock(pin("4821"), &lock).await.expect("unlocked");
    assert!(unlocked.answers_classical);
    assert_eq!(*guard(&lock.classical), [escrow::address_of_key(&stage.rk).expect("address")]);
}

/// Finding 7 of the re-review: when the mark does not take at once, the
/// retry in the background is handed the address of the escrow and the
/// answers — never the twelve words, which would stay in memory across a
/// lock closed again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_retry_of_a_classical_answer_keeps_no_words() {
    let stage = stage_with([true; 3], true).await;
    let device = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &device);
    let words = stage.rk.words().to_string();
    let lock = LockedDevice::new(Some(stage.owner.me()), words.clone());
    *guard(&lock.mark_fails) = request::ANSWERED_TRIES;
    requester.start_for_lock(&stage.owner.me(), &lock).await.expect("request");
    stage.trustees[0].make_old();
    an_older_build(&stage.trustees[0], &stage.owner.me()).await;
    for t in &stage.trustees[..2] {
        let help = helper(&stage, t);
        help.lookup(&stage.owner.me()).await.expect("seen");
        help.confirm(true).await.expect("sent");
    }
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    assert!(requester.unlock(pin("4821"), &lock).await.expect("unlocked").answers_classical);
    assert!(guard(&lock.classical).is_empty());
    let address = escrow::address_of_key(&stage.rk).expect("address");
    assert_eq!(*guard(&lock.later), [address], "the address, not the words");
}


/// The hash of the set in force, as the owner writes it (cloud-api 5.1).
fn set_hash_of(rk: &RecoveryKey) -> String {
    use sha2::{Digest, Sha256};
    hex(&Sha256::digest(rk.share_commit()))
}

/// One `recovery.answer` with `share` to the open request, sealed by
/// `from`, hybrid or not.
async fn answer_with(stage: &Stage, share: &veydan_recovery::shamir::Share, from: &str, hybrid: bool) {
    let open = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open");
    let t_pub = open.temp_pub.clone().expect("t");
    let mut fields = Map::new();
    fields.insert("request_id".into(), Value::String(open.request_id.clone()));
    fields.insert("t_pub".into(), Value::String(t_pub.clone()));
    fields.insert("generation".into(), Value::from(share.generation));
    fields.insert("share".into(), Value::String(B64.encode(share.to_bytes().as_slice())));
    let mut note = Note::new(trustee::T_ANSWER, fields);
    note.from = Some(from.to_string());
    note.hybrid = hybrid;
    for tx in listeners_of(&stage.world, &t_pub) {
        tx.send(note.clone()).await.expect("heard");
    }
}

/// `count` answers from as many senders, each one share of a key of its
/// own (2 of 3): none of them ever comes together.
async fn flood(stage: &Stage, count: usize) {
    let npub = social::unhex32(&stage.owner.me()).expect("hex");
    for i in 0..count {
        let key = RecoveryKey::generate().expect("rk");
        let shares = veydan_recovery::shamir::split(&key, &npub, 1, 2, 3).expect("split");
        answer_with(stage, &shares[0], &format!("{:064x}", 0x1000 + i), true).await;
    }
}

/// Every answer sent so far was heard to its end.
async fn drained(stage: &Stage) {
    let t_pub = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open").temp_pub.expect("t");
    until("the queue is taken", || listeners_of(&stage.world, &t_pub).iter().all(|tx| tx.is_closed() || tx.capacity() == tx.max_capacity())).await;
    heard_through(listeners_of(&stage.world, &t_pub)).await;
}

/// The trusted people of `stage` in `who` answer through their app.
async fn confirm_by(stage: &Stage, who: &[Arc<Device>]) {
    for person in who {
        let help = helper(stage, person);
        help.lookup(&stage.owner.me()).await.expect("seen");
        help.confirm(true).await.expect("sent");
    }
}

/// Third review, 3: the owner writes the hash of the commit of the set in
/// force with the config; a set made on a vcloud before 0.4.2 gets it
/// written by the health round once the server takes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owner_writes_the_hash_of_the_set_in_force() {
    let stage = stage().await;
    let written = stage.fake.config().and_then(|c| c["set_hash"].as_str().map(str::to_string));
    assert_eq!(written, Some(set_hash_of(&stage.rk)));

    let stage = stage_on([false; 3], false, true).await;
    assert_eq!(stage.fake.config().and_then(|c| c["set_hash"].as_str().map(str::to_string)), None);
    stage.fake.upgrade();
    stage.social.check(false).await.expect("checked");
    let written = stage.fake.config().and_then(|c| c["set_hash"].as_str().map(str::to_string));
    assert_eq!(written, Some(set_hash_of(&stage.rk)));
}

/// Review of the branch, 7: «Отменить» gives the request up on the server
/// (abandon), and so does a new request over a running one: the next one
/// is not refused as `request_open`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_and_a_new_request_give_the_running_one_up() {
    let stage = stage().await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    requester.cancel().await;
    assert_eq!(stage.fake.request_state().as_deref(), Some("expired"));
    requester.start(&stage.owner.me()).await.expect("asked again");
    requester.start(&stage.owner.me()).await.expect("asked over the running one");
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"));
}

/// Round 7 of the review, 1 and 3: the share the deal after a rollback
/// sent, heard again after the next reissue took (an archive), never
/// replaces the new key: its generation is below the new one, which no
/// deal used before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_of_a_rollback_heard_again_never_replaces_a_newer_key() {
    let stage = stage().await;
    let ann = &stage.trustees[0];
    let rk2 = RecoveryKey::generate().expect("rk");
    let g2 = fresh(&stage).await;
    stage.social.deliver(&rk2, g2, recorded(&stage)).await.expect("delivered and acked");
    stage.social.revoke(g2).await.expect("rolled back");
    let after = escrow::load_generation(stage.owner.boxed.as_ref()).await.expect("box");
    until_async("Ann holds the share of the deal after the rollback", || async {
        trustee::generation_of(ann.shares.as_ref(), &stage.owner.me()).await.expect("box") == Some(after)
    })
    .await;
    let (_, rolled) = kept(ann, &stage.owner.me()).await;
    let rk3 = RecoveryKey::generate().expect("rk");
    let next = fresh(&stage).await;
    stage.social.deliver(&rk3, next, recorded(&stage)).await.expect("delivered and acked");
    let mut fields = Map::new();
    fields.insert("share".into(), Value::String(B64.encode(rolled.to_bytes().as_slice())));
    stage.owner.send(Note::new(social::T_SHARE, fields), &ann.me()).await.expect("sent");
    heard_through(inbox(&stage.world, &ann.me())).await;
    let (_, kept_now) = kept(ann, &stage.owner.me()).await;
    assert_eq!((kept_now.generation, kept_now.commit().to_vec()), (next, rk3.share_commit().to_vec()));
}

/// Second review of the branch, F6 (round 7, 2): who did not ack the share
/// dealt after a rollback gets it once more after six hours, once, alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_did_not_ack_a_rollback_gets_it_once_more() {
    let stage = stage().await;
    let ann = &stage.trustees[0];
    let rk2 = RecoveryKey::generate().expect("rk");
    let g2 = fresh(&stage).await;
    stage.social.deliver(&rk2, g2, recorded(&stage)).await.expect("delivered and acked");
    stage.world.away(&ann.me());
    stage.social.revoke(g2).await.expect("revoked");
    let s = stage.social.clone();
    until_async("everyone but Ann acked", || async {
        s.status().await.map(|s| s.people.iter().filter(|p| p.pubkey != ann.me()).all(|p| p.acked_at.is_some())).unwrap_or(false)
    })
    .await;
    let sent = stage.world.sent(social::T_SHARE);
    stage.social.settle().await.expect("settled");
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "not yet");
    stage.world.later(6 * 3600);
    stage.social.settle().await.expect("settled");
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 1, "to Ann alone (round 7, 2)");
    stage.world.later(6 * 3600);
    stage.social.settle().await.expect("settled");
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 1, "once");
}

/// Review of the branch, 5: a set made on a vcloud before 0.4.2 gets its
/// hash from the hourly pass (and after the lock opens), not only from the
/// daily health round.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hourly_pass_writes_the_hash_of_an_older_set() {
    let stage = stage_on([false; 3], false, true).await;
    stage.fake.upgrade();
    stage.social.settle().await.expect("settled");
    let written = stage.fake.config().and_then(|c| c["set_hash"].as_str().map(str::to_string));
    assert_eq!(written, Some(set_hash_of(&stage.rk)));
    assert!(social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set").hashed);
}

/// Second review of the branch, F9: a vcloud before 0.4.2 keeps no hash;
/// the hourly pass asks it once in a run, not every hour, and the daily
/// round still tries (and writes it once the server keeps it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_an_older_server_the_pass_asks_for_the_hash_once_a_run() {
    let stage = stage_on([false; 3], false, true).await;
    let puts = || stage.fake.log().iter().filter(|l| l.as_str() == "PUT /cloud/v1/recovery/config").count();
    let before = puts();
    stage.social.settle().await.expect("settled");
    stage.social.settle().await.expect("settled");
    assert_eq!(puts(), before + 1, "once in this run");
    stage.fake.upgrade();
    stage.social.check(false).await.expect("checked");
    assert!(social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set").hashed);
}

/// Round 7 of the review, 1, 3 and 4: Ann's devices are away while a
/// reissue reaches her alone (the seals to Ben and Cid fail) and is rolled
/// back at once, and while the next one takes. Whatever order her device
/// reads what waited in (wraps with tweaked times), it ends on the share
/// of the key in force, and that share comes together with Ben's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_away_device_ends_on_the_key_in_force_whatever_order_it_reads() {
    let stage = stage_with([true; 3], false).await;
    let pq = Arc::new(escrow::testing::FakePq::default());
    let social = serve_owner_with(stage.owner.clone(), stage.api.clone(), Some(pq.clone() as Arc<dyn PqAccount>)).await;
    let device = Issuing::new().await;
    let env = device.env(&stage, pq.as_ref(), &social);
    let (ann, ben, cid) = (&stage.trustees[0], &stage.trustees[1], &stage.trustees[2]);
    let before = ann.shares.snapshot();
    stage.world.away(&ann.me());
    guard(&stage.world.relay).seal_fails.extend([ben.me(), cid.me()]);
    assert!(crate::reissue::reissue(&env, "", false).await.is_err(), "fewer than k shares left");
    guard(&stage.world.relay).seal_fails.clear();
    social.settle().await.expect("settled");
    let issued = crate::reissue::reissue(&env, "", false).await.expect("reissue");
    let rk = RecoveryKey::from_words(&issued.words).expect("rk");
    assert_eq!(escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("box").map(|k| k.as_bytes().to_vec()), Some(rk.as_bytes().to_vec()));
    let generation = escrow::load_generation(stage.owner.boxed.as_ref()).await.expect("box");
    until_async("Ben holds the share of the key in force", || async {
        trustee::generation_of(ben.shares.as_ref(), &stage.owner.me()).await.expect("box") == Some(generation)
    })
    .await;
    let (_, ben_share) = kept(ben, &stage.owner.me()).await;
    let notes = stage.world.held_for(&ann.me());
    every_order_ends_in_force(&stage.owner, [0x11; 32], &before, &notes, &ben_share).await;
}

/// Round 7 of the review, 2 and 6: after a rollback Ann's devices are away;
/// six hours on the share goes to her once more — to her alone, the same
/// bytes — so whichever of the two her device reads last, her share comes
/// together with the others'.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_share_sent_again_after_a_rollback_is_the_same_share() {
    let stage = stage().await;
    let (ann, ben) = (&stage.trustees[0], &stage.trustees[1]);
    let before = ann.shares.snapshot();
    stage.world.away(&ann.me());
    let rk2 = RecoveryKey::generate().expect("rk");
    let g2 = fresh(&stage).await;
    stage.social.deliver(&rk2, g2, recorded(&stage)).await.expect("delivered and acked");
    stage.social.revoke(g2).await.expect("revoked");
    let s = stage.social.clone();
    until_async("Ben and Cid acked the deal after the rollback", || async {
        s.status().await.map(|s| s.people.iter().filter(|p| p.pubkey != ann.me()).all(|p| p.acked_at.is_some())).unwrap_or(false)
    })
    .await;
    let to_ben = stage.world.wraps_to(social::T_SHARE, &ben.me()).len();
    stage.world.later(social::CHASE_AFTER_SECS);
    stage.social.settle().await.expect("settled");
    assert_eq!(stage.world.wraps_to(social::T_SHARE, &ben.me()).len(), to_ben, "Ben acked: nothing more to him");
    let notes = stage.world.held_for(&ann.me());
    assert_eq!(notes.iter().filter(|n| n.t == social::T_SHARE).count(), 3, "the share of 2, the share after the rollback and once more: {:?}", notes.iter().map(label).collect::<Vec<_>>());
    let (_, ben_share) = kept(ben, &stage.owner.me()).await;
    every_order_ends_in_force(&stage.owner, [0x11; 32], &before, &notes, &ben_share).await;
}

/// Round 7 of the review, 4: a reissue whose share to Ben does not leave
/// still takes once `k` people acked; Ben's share is owed and the pass
/// sends it, and it comes together with the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_that_did_not_leave_is_owed_and_the_reissue_takes() {
    let stage = stage_with([true; 3], false).await;
    let pq = Arc::new(escrow::testing::FakePq::default());
    let social = serve_owner_with(stage.owner.clone(), stage.api.clone(), Some(pq.clone() as Arc<dyn PqAccount>)).await;
    let device = Issuing::new().await;
    let env = device.env(&stage, pq.as_ref(), &social);
    let (ann, ben) = (&stage.trustees[0], &stage.trustees[1]);
    guard(&stage.world.relay).seal_fails.insert(ben.me());
    let issued = crate::reissue::reissue(&env, "", false).await.expect("Ann and Cid acked");
    guard(&stage.world.relay).seal_fails.clear();
    social.settle().await.expect("settled");
    let generation = escrow::load_generation(stage.owner.boxed.as_ref()).await.expect("box");
    for t in &stage.trustees {
        until_async("everyone holds the share of the key in force", || async {
            trustee::generation_of(t.shares.as_ref(), &stage.owner.me()).await.expect("box") == Some(generation)
        })
        .await;
    }
    let (_, a) = kept(ann, &stage.owner.me()).await;
    let (_, b) = kept(ben, &stage.owner.me()).await;
    let together = veydan_recovery::shamir::combine(&[a, b]).expect("together");
    assert_eq!(together.rk.words().to_string(), issued.words.to_string());
}

/// Round 7 of the review, 5 and 6: a share lost on Ann's devices goes again
/// to her alone, the same bytes, and nothing chases it six hours on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_share_goes_again_to_that_person_alone_and_is_not_chased() {
    let stage = stage().await;
    let (ann, ben) = (&stage.trustees[0], &stage.trustees[1]);
    let before = ann.shares.snapshot();
    stage.world.away(&ann.me());
    stage.social.check(true).await.expect("pinged");
    let s = stage.social.clone();
    until_async("the pongs of Ben and Cid", || async { s.status().await.map(|s| s.alive).unwrap_or(0) == 2 }).await;
    stage.world.later(social::PONG_WAIT_SECS);
    let sent = stage.world.sent(social::T_SHARE);
    stage.social.check(false).await.expect("sent again");
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 1, "to Ann alone");
    stage.world.later(social::CHASE_AFTER_SECS);
    stage.social.settle().await.expect("settled");
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 1, "no chase after a share sent again for health");
    let (_, ben_share) = kept(ben, &stage.owner.me()).await;
    let notes: Vec<Note> = stage.world.held_for(&ann.me()).into_iter().filter(|n| n.t == social::T_SHARE).collect();
    every_order_ends_in_force(&stage.owner, [0x11; 32], &before, &notes, &ben_share).await;
}

/// Round 7 of the review, 7: the hourly pass of the app reaches the
/// trusted people through the seams of the app, and the memory that vcloud
/// keeps no hash lives in the app's state: two passes ask once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pass_of_the_app_asks_an_older_server_for_the_hash_once() {
    let stage = stage_on([false; 3], false, true).await;
    let app = tauri::test::mock_app();
    let handle = app.handle().clone();
    veydan_shell::provide::<dyn PeerNotes, _, _>(&handle, stage.owner.clone() as Arc<dyn PeerNotes>);
    veydan_shell::provide::<dyn LockBox, _, _>(&handle, stage.owner.boxed.clone() as Arc<dyn LockBox>);
    veydan_shell::provide::<dyn CloudApi, _, _>(&handle, stage.api.clone());
    veydan_shell::provide::<dyn veydan_shell::seams::Signer, _, _>(&handle, escrow::testing::signer([0x3f; 32]));
    let puts = || stage.fake.log().iter().filter(|l| l.as_str() == "PUT /cloud/v1/recovery/config").count();
    let before = puts();
    let _ = crate::recovery::settle(&handle).await;
    assert_eq!(puts(), before + 1, "the pass reached the trusted people without a lock or a data file");
    let _ = crate::recovery::settle(&handle).await;
    assert_eq!(puts(), before + 1, "once in this run");
}

/// Review of the branch, 9, with round 7, 4: a reissue rolled back deals
/// the key in force anew; a share that does not leave (Ann's seal fails)
/// is owed by Ann alone, the others go, and the hourly pass sends hers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_of_a_rollback_that_did_not_leave_is_owed_and_sent_by_the_pass() {
    let stage = stage_with([true; 3], false).await;
    let ann = &stage.trustees[0];
    let rk2 = RecoveryKey::generate().expect("rk");
    let g2 = fresh(&stage).await;
    stage.social.deliver(&rk2, g2, recorded(&stage)).await.expect("delivered and acked");
    guard(&stage.world.relay).seal_fails.insert(ann.me());
    stage.social.revoke(g2).await.expect("rolled back, the key dealt anew");
    let set = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set");
    let in_force = escrow::load_generation(stage.owner.boxed.as_ref()).await.expect("box");
    assert!(in_force > 2, "above the revoked generation");
    assert_eq!(set.generation, in_force);
    let owed: Vec<bool> = set.people.iter().map(|p| p.owed).collect();
    assert_eq!(owed.iter().filter(|o| **o).count(), 1, "Ann's alone");
    guard(&stage.world.relay).seal_fails.clear();
    let sent = stage.world.sent(social::T_SHARE);
    stage.social.settle().await.expect("settled");
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 1);
    until_async("Ann holds the key in force again", || async {
        trustee::generation_of(ann.shares.as_ref(), &stage.owner.me()).await.expect("box") == Some(in_force)
    })
    .await;
}

/// A rollback whose deal of the key in force could not be made (no relay
/// said how Cid's share would leave): the set owes the deal. Returns the
/// count of shares sent so far.
async fn rollback_owed(stage: &Stage) -> usize {
    let rk2 = RecoveryKey::generate().expect("rk");
    let g2 = fresh(stage).await;
    stage.social.deliver(&rk2, g2, recorded(stage)).await.expect("delivered and acked");
    stage.world.silence(true);
    assert!(stage.social.revoke(g2).await.is_err(), "the key in force was not dealt anew");
    assert!(social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set").resend_owed);
    stage.world.silence(false);
    stage.world.sent(social::T_SHARE)
}

/// Second review of the branch, F8: the shares of a new reissue take
/// over what a rollback owed — the pass sends no share of the old key
/// over them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_reissue_takes_over_what_a_rollback_owed() {
    let stage = stage_with([true, true, false], true).await;
    rollback_owed(&stage).await;
    let rk3 = RecoveryKey::generate().expect("rk");
    let next = fresh(&stage).await;
    stage.social.deliver(&rk3, next, recorded(&stage)).await.expect("delivered and acked");
    // Step 7: the new key in force (no reissue under way from here).
    escrow::save_rk(stage.owner.boxed.as_ref(), &rk3, next).await.expect("in force");
    let set = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set");
    assert!(!set.resend_owed, "nothing of the old key is owed");
    let sent = stage.world.sent(social::T_SHARE);
    stage.social.settle().await.expect("settled");
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "no share of the old key over the new");
}

/// Second review of the branch, F8: while a reissue is under way the pass
/// and the daily round send nothing owed; once it is gone, the pass does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pass_sends_nothing_owed_while_a_reissue_is_under_way() {
    let stage = stage_with([true, true, false], true).await;
    let sent = rollback_owed(&stage).await;
    let pending = reissue::Pending {
        rk_hex: Zeroizing::new("00".repeat(16)),
        generation: 3,
        address: "a".repeat(64),
        fingerprint: String::new(),
        base_fingerprint: None,
        sealed_sha256: String::new(),
        written_at: 0,
        started_at: 0,
        committed: false,
        pq_generation: 0,
        pq_withheld: None,
        stage: Default::default(),
        for_shares: false,
        wrap: None,
        stuck: None,
        no_room: false,
        anyway: false,
        kept: None,
        anchored: false,
        replacing: None,
        replaced: false,
        swept: false,
        stuck_since: None,
        people_since: None,
        people_last: None,
        over: None,
    };
    let json = serde_json::to_vec(&pending).expect("json");
    stage.owner.boxed.put(reissue::KEY_PENDING, &json).await.expect("kept");
    stage.social.settle().await.expect("settled");
    stage.social.check(false).await.expect("checked");
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "nothing while the reissue is under way");
    assert!(social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set").resend_owed);
    stage.owner.boxed.delete(reissue::KEY_PENDING).await.expect("gone");
    stage.social.settle().await.expect("settled");
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 3);
}

/// Third review, 3 (with the review of the branch, a preference): 64
/// answers of keys made up by whoever reads the request come first and
/// fill it; the answers of the set the owner wrote are never crowded out,
/// and the real key comes together. The view counts the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flood_of_other_keys_never_crowds_the_real_key_out() {
    let stage = stage().await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    flood(&stage, request::MAX_ANSWERS).await;
    drained(&stage).await;
    assert_eq!(requester.poll().other_sets, request::MAX_ANSWERS as u32, "answers of another set");
    two_confirm(&stage, &requester).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let recovered = requester.finish(pin("4821"), Vault::Join, &Recorder::of(&stage)).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
}

/// Third review, 3, on a vcloud before 0.4.2 (no hash): the same flood is
/// evicted group by group for the answers that come after, never refused
/// for the whole request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_an_older_server_a_flood_is_evicted_for_the_real_key() {
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    flood(&stage, request::MAX_ANSWERS).await;
    drained(&stage).await;
    confirm_by(&stage, &stage.trustees[..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let recovered = requester.finish(pin("4821"), Vault::Join, &Recorder::of(&stage)).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
}

/// Review of the branch, S: the hash vcloud answers is stale (a reissue
/// between its steps 5 and 7, a write of the hash that failed, a reissue
/// by a build before 0.4.2): the honest answers still come together, and
/// the view counts them as answers of another set.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_hash_of_the_set_never_drops_the_honest_answers() {
    let stage = stage().await;
    stage.fake.set_config_hash(Some(&"ab".repeat(32)));
    // The record is of another key: no statement of this set is with it.
    stage.fake.set_statement(None);
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    confirm_by(&stage, &stage.trustees[..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    assert_eq!(requester.poll().other_sets, 2);
    let recovered = requester.finish(pin("4821"), Vault::Join, &Recorder::of(&stage)).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
}

/// `count` complete groups 2 of 2, each from a pair of throwaway senders:
/// keys of their own that nobody's escrow stands under.
async fn pairs(stage: &Stage, count: usize, first: usize) {
    let npub = social::unhex32(&stage.owner.me()).expect("hex");
    for g in 0..count {
        let key = RecoveryKey::generate().expect("rk");
        let shares = veydan_recovery::shamir::split(&key, &npub, 1, 2, 2).expect("split");
        answer_with(stage, &shares[0], &format!("{:064x}", first + 2 * g), true).await;
        answer_with(stage, &shares[1], &format!("{:064x}", first + 2 * g + 1), true).await;
    }
}

/// Review of the branch, 4, on a vcloud before 0.4.2: complete groups of
/// throwaway pairs fill the request; the answers of new senders evict
/// them, and the real key, newer, is tried first — one look into vstore.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn complete_forged_pairs_never_keep_the_real_key_out() {
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    pairs(&stage, request::MAX_ANSWERS / 2, 0x2000).await;
    drained(&stage).await;
    confirm_by(&stage, &stage.trustees[..2]).await;
    let real: Vec<String> = stage.trustees[..2].iter().map(|t| t.me()).collect();
    until("the real key is shown", || {
        let view = requester.poll();
        view.phase == RequestPhase::Collected && real.iter().all(|r| view.confirmed.iter().any(|c| &c.npub == r))
    })
    .await;
    let recorder = Recorder::of(&stage);
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
    assert_eq!(*guard(&recorder.4), 1, "one look, at the real key");
}

/// `count` complete groups 2 of 2 from pairs of throwaway senders, as
/// [`pairs`]; the keys they put together.
async fn pairs_of(stage: &Stage, count: usize, first: usize) -> Vec<RecoveryKey> {
    let npub = social::unhex32(&stage.owner.me()).expect("hex");
    let mut keys = Vec::new();
    for g in 0..count {
        let key = RecoveryKey::generate().expect("rk");
        let shares = veydan_recovery::shamir::split(&key, &npub, 1, 2, 2).expect("split");
        answer_with(stage, &shares[0], &format!("{:064x}", first + 2 * g), true).await;
        answer_with(stage, &shares[1], &format!("{:064x}", first + 2 * g + 1), true).await;
        keys.push(key);
    }
    keys
}

/// Second review of the branch, F2: anyone can put an escrow of a «newer»
/// version under words of their own. Such a candidate goes behind the
/// others and the real key is restored; a second one of another set is
/// dropped, and `escrow_newer` is the answer only when nothing else is
/// left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forged_newer_escrow_never_stops_the_real_key() {
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    confirm_by(&stage, &stage.trustees[..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let forged = pairs_of(&stage, 1, 0x4000).await;
    drained(&stage).await;
    let recorder = Recorder::of(&stage).newer(&forged[0].words());
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
    assert_eq!(*guard(&recorder.4), 2, "the forged one first, then the real one");

    // Only forged «newer» ones: one stays, the next is dropped; while the
    // request is open the answer is «not together yet» (round 7 of the
    // review, 8).
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let forged = pairs_of(&stage, 2, 0x4100).await;
    drained(&stage).await;
    until("the forged keys are together", || requester.poll().phase == RequestPhase::Collected).await;
    let recorder = Recorder::of(&stage).newer(&forged[0].words()).newer(&forged[1].words());
    let answer = requester.finish(pin("4821"), Vault::Join, &recorder).await;
    assert_eq!(answer.err().map(|e| e.code).as_deref(), Some(request::words::NOT_COLLECTED));
    assert_eq!(requester.poll().tried, 1, "the second of another set is dropped");
    assert_eq!(requester.poll().phase, RequestPhase::Collected);
}

/// Round 7 of the review, 8: one forged «newer» escrow alone does not tell
/// the person to update while the request is open; the real key that
/// comes after it is restored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lone_newer_escrow_waits_for_the_real_key() {
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let forged = pairs_of(&stage, 1, 0x4200).await;
    drained(&stage).await;
    until("the forged key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let recorder = Recorder::of(&stage).newer(&forged[0].words());
    let answer = requester.finish(pin("4821"), Vault::Join, &recorder).await;
    assert_eq!(answer.err().map(|e| e.code).as_deref(), Some(request::words::NOT_COLLECTED));
    confirm_by(&stage, &stage.trustees[..2]).await;
    drained(&stage).await;
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
}

/// The look of the screen (`peek_with`), its own, counting the escrows it
/// reads; `real` is the only one that stands.
async fn look_counted(requester: &Requester, real: &str, looks: &AtomicU64) -> Result<(), CloudError> {
    requester
        .peek_with(|words, _| {
            looks.fetch_add(1, Ordering::SeqCst);
            let found = words.as_str() == real;
            async move {
                if found {
                    Ok(())
                } else {
                    Err(CloudError::new(escrow::words::NOT_FOUND, "nothing is at this address"))
                }
            }
        })
        .await
}

/// Second review of the branch, F3: the looks of the screen are bounded
/// per request, not per call — a stream of forged candidates gets ten
/// reads of vstore at most, and the restore on the person's word still
/// finds the real key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_looks_of_the_screen_are_bounded_per_request() {
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let real = stage.rk.words().to_string();
    let looks = AtomicU64::new(0);
    pairs(&stage, 15, 0x5000).await;
    drained(&stage).await;
    for _ in 0..12 {
        let _ = look_counted(&requester, &real, &looks).await;
    }
    assert_eq!(looks.load(Ordering::SeqCst), request::MAX_AUTO_MISSES as u64);
    confirm_by(&stage, &stage.trustees[..2]).await;
    drained(&stage).await;
    let stopped = look_counted(&requester, &real, &looks).await;
    assert_eq!(stopped.err().map(|e| e.code).as_deref(), Some(request::words::NOT_COLLECTED));
    assert_eq!(looks.load(Ordering::SeqCst), request::MAX_AUTO_MISSES as u64, "no more looks of its own");
    let recovered = requester.finish(pin("4821"), Vault::Join, &Recorder::of(&stage)).await.expect("restored");
    assert_eq!(recovered.words, real);
}

/// Second review of the branch, F3: with the hash of the set known, the
/// screen looks at no candidate of another set by itself; the set of the
/// owner, once together, is looked at first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_the_hash_known_the_screen_looks_only_at_the_set_of_the_owner() {
    let stage = stage().await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let real = stage.rk.words().to_string();
    let looks = AtomicU64::new(0);
    pairs(&stage, 3, 0x6000).await;
    drained(&stage).await;
    until("the forged keys are together", || requester.poll().phase == RequestPhase::Collected).await;
    let none = look_counted(&requester, &real, &looks).await;
    assert_eq!(none.err().map(|e| e.code).as_deref(), Some(request::words::NOT_COLLECTED));
    assert_eq!(looks.load(Ordering::SeqCst), 0);
    two_confirm(&stage, &requester).await;
    look_counted(&requester, &real, &looks).await.expect("the real key");
    assert_eq!(looks.load(Ordering::SeqCst), 1);
}

/// Review of the branch, 4: a try stops after three candidates without an
/// escrow (each look is a `GET` under the limit of vstore); the next try
/// goes on from there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_try_stops_after_three_candidates_without_an_escrow() {
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    confirm_by(&stage, &stage.trustees[..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    pairs(&stage, 5, 0x3000).await;
    drained(&stage).await;
    let recorder = Recorder::of(&stage);
    let first = requester.finish(pin("4821"), Vault::Join, &recorder).await;
    assert_eq!(first.err().map(|e| e.code).as_deref(), Some(escrow::words::NOT_FOUND));
    assert_eq!(*guard(&recorder.4), 3);
    assert_eq!(requester.poll().phase, RequestPhase::Collected);
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
    assert_eq!(*guard(&recorder.4), 6);
}

/// Third review, 6: with the request full, a classical answer that the
/// key put together vouches for is still counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vouched_classical_answer_passes_a_full_request() {
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    confirm_by(&stage, &stage.trustees[..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    flood(&stage, request::MAX_ANSWERS - 2).await;
    drained(&stage).await;
    let cid = &stage.trustees[2];
    cid.make_old();
    confirm_by(&stage, std::slice::from_ref(cid)).await;
    drained(&stage).await;
    let recorder = Recorder::of(&stage);
    requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    let index = trustee::share_of(cid.shares.as_ref(), &stage.owner.me()).await.expect("share").expect("kept").1.index;
    assert_eq!(*guard(&recorder.2), [request::ClassicalAnswers { indexes: vec![index], k: 2 }]);
}

/// Third review, 7: a group found not to be the key is remembered: its
/// answers go, and one more answer of it never makes it a candidate again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_found_not_the_key_is_not_tried_again() {
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let npub = social::unhex32(&stage.owner.me()).expect("hex");
    let other = RecoveryKey::generate().expect("rk");
    let shares = veydan_recovery::shamir::split(&other, &npub, 1, 2, 3).expect("split");
    answer_with(&stage, &shares[0], &format!("{:064x}", 0xa1), true).await;
    answer_with(&stage, &shares[1], &format!("{:064x}", 0xa2), true).await;
    until("the forged key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let peeked = requester
        .peek_with(|_, _| async { Err::<(), _>(CloudError::new(escrow::words::NOT_FOUND, "nothing there")) })
        .await;
    assert_eq!(peeked.err().map(|e| e.code).as_deref(), Some(escrow::words::NOT_FOUND));
    assert_eq!(requester.poll().phase, RequestPhase::Waiting);
    answer_with(&stage, &shares[2], &format!("{:064x}", 0xa3), true).await;
    drained(&stage).await;
    let view = requester.poll();
    assert_eq!(view.phase, RequestPhase::Waiting, "the refused group is not a candidate again");
    assert!(view.confirmed.is_empty(), "its answers went");
    assert_eq!(view.tried, 1, "the screen sees the candidate went");
}

/// Third review, 8: any classical answer of a sender in the group makes
/// that sender's answer classical, not only the same share again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn any_classical_answer_of_a_sender_in_the_group_makes_it_classical() {
    let stage = stage().await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    let ann = &stage.trustees[0];
    confirm_by(&stage, std::slice::from_ref(ann)).await;
    until("Ann is heard", || requester.poll().confirmed.len() == 1).await;
    let npub = social::unhex32(&stage.owner.me()).expect("hex");
    let g = set_generation(&stage.owner).await;
    let again = veydan_recovery::shamir::split(&stage.rk, &npub, g, 2, 3).expect("split");
    answer_with(&stage, &again[2], &ann.me(), false).await;
    drained(&stage).await;
    confirm_by(&stage, &stage.trustees[1..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let recorder = Recorder::of(&stage);
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert!(recovered.answers_classical);
    let index = trustee::share_of(ann.shares.as_ref(), &stage.owner.me()).await.expect("share").expect("kept").1.index;
    assert_eq!(*guard(&recorder.2), [request::ClassicalAnswers { indexes: vec![index], k: 2 }]);
}

/// Third review, 12: «Подтвердили n из k» counts the senders of the group
/// that is tried or leads, never everyone who answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_confirmed_are_the_senders_of_one_group() {
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    forge(&stage).await;
    drained(&stage).await;
    let shown = requester.poll().confirmed.len();
    assert!((1..=5).contains(&shown), "the senders of one group, not {shown}");
    confirm_by(&stage, &stage.trustees[..2]).await;
    drained(&stage).await;
    requester.finish(pin("4821"), Vault::Join, &Recorder::of(&stage)).await.expect("restored");
    let mut shown: Vec<String> = requester.poll().confirmed.iter().map(|c| c.npub.clone()).collect();
    shown.sort();
    let mut real: Vec<String> = stage.trustees[..2].iter().map(|t| t.me()).collect();
    real.sort();
    assert_eq!(shown, real);
}

/// Third review, 13: one unlock tries at most eight candidates; the next
/// one goes on from there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_unlock_tries_at_most_eight_candidates() {
    let stage = stage_on([false; 3], false, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let lock = LockedDevice::new(Some(stage.owner.me()), stage.rk.words().to_string());
    requester.start_for_lock(&stage.owner.me(), &lock).await.expect("request");
    // The real key first: the groups that came later are tried before it.
    confirm_by(&stage, &stage.trustees[..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let npub = social::unhex32(&stage.owner.me()).expect("hex");
    for g in 0..9u64 {
        let key = RecoveryKey::generate().expect("rk");
        let shares = veydan_recovery::shamir::split(&key, &npub, 1, 2, 3).expect("split");
        answer_with(&stage, &shares[0], &format!("{:064x}", 0xb00 + 2 * g), true).await;
        answer_with(&stage, &shares[1], &format!("{:064x}", 0xb01 + 2 * g), true).await;
    }
    drained(&stage).await;
    let first = requester.unlock(pin("4821"), &lock).await;
    assert_eq!(first.err().map(|e| e.code).as_deref(), Some(request::words::NOT_THIS_LOCK));
    assert!(guard(&lock.opened).is_empty());
    let unlocked = requester.unlock(pin("4821"), &lock).await.expect("unlocked");
    assert_eq!(unlocked.words, stage.rk.words().to_string());
}

/// Third review, 14, on a vcloud before 0.4.2: `abandon` is unknown, and
/// the request that cannot go on is left to expire — no `close`, no card
/// «восстановлен».
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_that_cannot_go_on_is_left_to_expire_on_an_older_server() {
    let stage = stage_on([true; 3], true, true).await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    guard(&stage.world.relay).listen_fails = true;
    let failed = requester.start(&stage.owner.me()).await.err().map(|e| e.code);
    assert_eq!(failed.as_deref(), Some(code::TRANSPORT));
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"), "not closed: no false card");
}

/// Third review, 3, through a reissue: vcloud keeps the hash of the key in
/// force — the new one once the reissue took (its old generation revoked),
/// the old one again when the reissue is rolled back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hash_follows_the_key_in_force_through_a_reissue() {
    let stage = stage().await;
    let hash = || stage.fake.config().and_then(|c| c["set_hash"].as_str().map(str::to_string));
    // Rolled back before step 6.
    let rk2 = RecoveryKey::generate().expect("rk");
    let g2 = fresh(&stage).await;
    stage.social.deliver(&rk2, g2, recorded(&stage)).await.expect("delivered and acked");
    stage.social.revoke(g2).await.expect("revoked");
    assert_eq!(hash(), Some(set_hash_of(&stage.rk)));
    // Taken: the new key in force (step 6), the old one revoked (step 7).
    let old = escrow::load_generation(stage.owner.boxed.as_ref()).await.expect("box");
    let rk3 = RecoveryKey::generate().expect("rk");
    let g3 = fresh(&stage).await;
    stage.social.deliver(&rk3, g3, recorded(&stage)).await.expect("delivered and acked");
    escrow::save_rk(stage.owner.boxed.as_ref(), &rk3, g3).await.expect("in force");
    stage.social.revoke(old).await.expect("revoked");
    assert_eq!(hash(), Some(set_hash_of(&rk3)));
    assert_eq!(stage.fake.config().and_then(|c| c["generation"].as_u64()), Some(u64::from(g3)));
}

// ── Round 8 of the review of the branch ─────────────────────────────────

/// The generation a reissue of this device takes now (no other device).
async fn fresh(stage: &Stage) -> u32 {
    escrow::take_generation(stage.owner.boxed.as_ref(), 0, 0).await.expect("box")
}

/// The generation of the set of this device.
async fn set_generation(device: &Device) -> u32 {
    social::load(device.boxed.as_ref()).await.expect("load").expect("a set").generation
}

/// The generation vcloud records for the owner.
fn recorded(stage: &Stage) -> u32 {
    stage.fake.config().and_then(|c| c["generation"].as_u64()).map_or(0, |g| g as u32)
}

/// The note of type `t` among `notes`.
fn note_of(notes: &[Note], t: &str) -> Note {
    notes.iter().find(|n| n.t == t).cloned().unwrap_or_else(|| panic!("no {t}"))
}

/// hex SHA-256 of the share a `recovery.share` carries.
fn digest_in(share: &Note) -> String {
    let bytes = B64.decode(share.fields["share"].as_str().expect("share")).expect("b64");
    escrow::sha256_hex(&bytes)
}

/// Round 8, 1 and 2: a device restored from the words (its box holds the
/// generation the escrow was written with, behind the deals made since)
/// sets the trusted people up above every generation used — vcloud's
/// record is the floor its own counter does not know.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_device_deals_above_what_the_server_records() {
    let stage = stage().await;
    let used = set_generation(&stage.owner).await.max(recorded(&stage));
    let restored = Device::new(&stage.world, Some([0x3f; 32]), "Owner");
    // As the restore leaves the box: the key and the escrow's generation.
    escrow::save_rk(restored.boxed.as_ref(), &stage.rk, 1).await.expect("rk kept");
    let social = serve_owner(restored.clone(), stage.api.clone()).await;
    let status = social.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    assert!(status.generation > used, "{} above {used}", status.generation);
    assert_eq!(recorded(&stage), status.generation);
}

/// Round 8, 1, 2 and 8: a second device with the same words sets the
/// people up anew; the first finds vcloud's record above everything it
/// knows at its daily round, and stops: no ping, no share sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_device_takes_over_and_the_first_stops_sending() {
    let stage = stage().await;
    let first = set_generation(&stage.owner).await;
    let second = Device::new(&stage.world, Some([0x3f; 32]), "Owner");
    escrow::save_rk(second.boxed.as_ref(), &stage.rk, first).await.expect("rk kept");
    let other = serve_owner(second.clone(), stage.api.clone()).await;
    let status = other.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    assert!(status.generation > first);
    until_async("everyone acked the second device's set", || async { other.status().await.map(|s| s.acked).unwrap_or(0) == 3 }).await;
    let shares = stage.world.sent(social::T_SHARE);
    let pings = stage.world.sent(social::T_PING);
    stage.social.check(true).await.expect("checked");
    stage.world.later(social::PONG_WAIT_SECS);
    stage.social.check(false).await.expect("checked");
    assert_eq!(stage.world.sent(social::T_SHARE), shares, "no share of the first device's set again");
    assert_eq!(stage.world.sent(social::T_PING), pings, "nor a ping");
    let status = stage.social.status().await.expect("status");
    assert_eq!(status.stale_reason, Some(social::StaleReason::Superseded), "round 11, 2: why");
}

/// Round 8, 1 and 8 (409 on the config), with round 9, 3: another device
/// that read the same floor and took the same generation writes the config
/// while this one sets up; vcloud's compare-and-set refuses this one, and
/// the deal is made once more above it before any share leaves. Twice in a
/// row: nothing leaves, the screen gets `generation_stale` and the set of
/// this device is stale.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_config_raced_once_is_dealt_again_and_twice_leaves_the_set_stale() {
    let stage = stage().await;
    let top = escrow::load_top(stage.owner.boxed.as_ref()).await.expect("top");
    stage.fake.race_config(1);
    let sent = stage.world.sent(social::T_SHARE);
    let status = stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("dealt once more");
    assert_eq!(recorded(&stage), status.generation);
    assert!(status.generation >= top + 2, "dealt above the generation the other device wrote");
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 3, "the shares of one deal alone");
    stage.fake.race_config(2);
    let sent = stage.world.sent(social::T_SHARE);
    let e = stage.social.setup(2, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some("generation_stale"));
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "nothing left");
    let set = serde_json::to_value(social::load(stage.owner.boxed.as_ref()).await.expect("load")).expect("json");
    assert_eq!(set["stale"], Value::Bool(true));
}

/// Round 8, 1: no deal without an answer of vcloud — its record is the
/// floor. The screen gets the error of the network; nothing left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_share_is_dealt_without_an_answer_of_the_server() {
    let stage = stage().await;
    let before = set_generation(&stage.owner).await;
    stage.fake.go_down();
    let sent = stage.world.sent(social::T_SHARE);
    let e = stage.social.setup(2, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    assert!(e.is_some(), "refused");
    eprintln!("the screen gets: {e:?}");
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "nothing left");
    assert_eq!(set_generation(&stage.owner).await, before, "the set as it was");
}

/// Round 8, 3: a rollback whose deal of the key in force could not be
/// made: the people hold nothing of it — the screen says «не доставлено»
/// for everyone, and a late ack of the revoked generation is not counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rollback_owed_shows_nothing_delivered_and_counts_no_ack() {
    let stage = stage_with([true, true, false], true).await;
    let g = fresh(&stage).await;
    let rk2 = RecoveryKey::generate().expect("rk");
    stage.social.deliver(&rk2, g, recorded(&stage)).await.expect("delivered and acked");
    stage.world.silence(true);
    assert!(stage.social.revoke(g).await.is_err(), "the key in force was not dealt anew");
    let status = stage.social.status().await.expect("status");
    assert_eq!(status.acked, 0);
    assert!(status.people.iter().all(|p| p.health == Health::NotDelivered), "{:?}", status.people);
    let ben = &stage.trustees[1];
    let index = status.people.iter().find(|p| p.pubkey == ben.me()).map(|p| p.index).expect("Ben");
    let mut fields = Map::new();
    fields.insert("npub".into(), Value::String(stage.owner.me()));
    fields.insert("generation".into(), Value::from(set_generation(&stage.owner).await));
    fields.insert("index".into(), Value::from(index));
    assert!(!stage.social.on_ack(&ben.me(), &fields).await.expect("heard"), "not counted");
}

/// A [`ShareDelivery`] whose revoke never reaches the set (the box closed
/// under it): the rest is the real side.
struct LostRevoke(Social);

impl ShareDelivery for LostRevoke {
    fn deliver<'a>(&'a self, rk: &'a RecoveryKey, generation: u32, floor: u32) -> SeamFuture<'a, ()> {
        self.0.deliver(rk, generation, floor)
    }
    fn revoke(&self, _generation: u32) -> SeamFuture<'_, ()> {
        Box::pin(async { Err(CloudError::new(code::LOCKED, "the lock closed")) })
    }
    fn form(&self) -> SeamFuture<'_, Option<bool>> {
        self.0.form()
    }
}

/// Round 8, 4: a reissue rolled back whose revoke never reached the set
/// leaves the set of the new generation with no reissue under way; the
/// pass deals the key in force anew and everyone holds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_orphan_set_of_a_rollback_is_dealt_anew_by_the_pass() {
    let stage = stage_with([true; 3], false).await;
    let pq = Arc::new(escrow::testing::FakePq::default());
    let social = serve_owner_with(stage.owner.clone(), stage.api.clone(), Some(pq.clone() as Arc<dyn PqAccount>)).await;
    let device = Issuing::new().await;
    let lost = LostRevoke(social.clone());
    let env = device.env(&stage, pq.as_ref(), &lost);
    let (ben, cid) = (&stage.trustees[1], &stage.trustees[2]);
    guard(&stage.world.relay).seal_fails.extend([ben.me(), cid.me()]);
    assert!(crate::reissue::reissue(&env, "", false).await.is_err(), "fewer than k shares left");
    guard(&stage.world.relay).seal_fails.clear();
    social.settle().await.expect("settled");
    let generation = escrow::load_generation(stage.owner.boxed.as_ref()).await.expect("box");
    assert_eq!(set_generation(&stage.owner).await, generation, "the set is of the key in force");
    for t in &stage.trustees {
        until_async("everyone holds the key in force", || async {
            trustee::generation_of(t.shares.as_ref(), &stage.owner.me()).await.expect("box") == Some(generation)
        })
        .await;
    }
}

/// Round 8, 7: the ack names the share by its digest; an ack of another
/// share of the generation is not counted, the right one is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ack_names_its_share_and_another_one_is_not_counted() {
    let stage = stage().await;
    let ann = &stage.trustees[0];
    stage.world.away(&ann.me());
    let g = fresh(&stage).await;
    let rk2 = RecoveryKey::generate().expect("rk");
    stage.social.deliver(&rk2, g, recorded(&stage)).await.expect("Ben and Cid acked");
    let share = note_of(&stage.world.held_for(&ann.me()), social::T_SHARE);
    let digest = digest_in(&share);
    // The trusted device answers with the digest of what it keeps.
    let elsewhere = World::new();
    let device = Device::new(&elsewhere, Some([0x11; 32]), "");
    elsewhere.befriend(&device.me(), &stage.owner.me());
    elsewhere.away(&stage.owner.me());
    let side = TrusteeSide::new(device, Arc::new(MemoryBox::default()));
    assert!(side.on_note(&share).await.expect("kept"));
    let ack = note_of(&elsewhere.held_for(&stage.owner.me()), social::T_ACK);
    assert_eq!(ack.fields.get("digest").and_then(Value::as_str), Some(digest.as_str()));
    let mut other = ack.fields.clone();
    other.insert("digest".into(), Value::String("0".repeat(64)));
    assert!(!stage.social.on_ack(&ann.me(), &other).await.expect("heard"), "another share");
    assert!(stage.social.on_ack(&ann.me(), &ack.fields).await.expect("heard"), "hers");
}

/// Round 8, 7 and 13: a revoke names the share by its digest — another
/// digest deletes nothing — and a revoke read before its share wins: the
/// share of the key in force stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoke_names_its_share_and_one_read_first_wins() {
    // Cid has no key record: the deal anew waits on the relays.
    let stage = stage_with([true, true, false], true).await;
    let ann = &stage.trustees[0];
    let (in_force, _) = kept(ann, &stage.owner.me()).await;
    let before = ann.shares.snapshot();
    stage.world.away(&ann.me());
    let g = fresh(&stage).await;
    let rk2 = RecoveryKey::generate().expect("rk");
    stage.social.deliver(&rk2, g, recorded(&stage)).await.expect("Ben and Cid acked");
    stage.world.silence(true);
    assert!(stage.social.revoke(g).await.is_err(), "no deal anew yet");
    let notes = stage.world.held_for(&ann.me());
    let (share, revoke) = (note_of(&notes, social::T_SHARE), note_of(&notes, social::T_REVOKE));
    assert_eq!(revoke.fields.get("digest").and_then(Value::as_str), Some(digest_in(&share).as_str()));
    let ends = replay([0x11; 32], &stage.owner.me(), &before, &[revoke.clone(), share.clone()]).await;
    assert_eq!(ends.map(|(g, s)| (g, s.commit().to_vec())), Some((in_force, stage.rk.share_commit().to_vec())));
    let mut other = revoke.clone();
    other.fields.insert("digest".into(), Value::String("0".repeat(64)));
    let ends = replay([0x11; 32], &stage.owner.me(), &before, &[share, other]).await;
    assert_eq!(ends.map(|(g, _)| g), Some(g), "another share's revoke deletes nothing");
}

/// Round 8, 9: no setup while a reissue is under way on this device.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_setup_waits_for_the_reissue_under_way() {
    let stage = stage().await;
    let pending = reissue::Pending {
        rk_hex: Zeroizing::new("00".repeat(16)),
        generation: 9,
        address: "a".repeat(64),
        fingerprint: String::new(),
        base_fingerprint: None,
        sealed_sha256: String::new(),
        written_at: 0,
        started_at: 0,
        committed: false,
        pq_generation: 0,
        pq_withheld: None,
        stage: Default::default(),
        for_shares: false,
        wrap: None,
        stuck: None,
        no_room: false,
        anyway: false,
        kept: None,
        anchored: false,
        replacing: None,
        replaced: false,
        swept: false,
        stuck_since: None,
        people_since: None,
        people_last: None,
        over: None,
    };
    let json = serde_json::to_vec(&pending).expect("json");
    stage.owner.boxed.put(reissue::KEY_PENDING, &json).await.expect("kept");
    let sent = stage.world.sent(social::T_SHARE);
    let e = stage.social.setup(2, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(escrow::words::REISSUE_PENDING));
    assert_eq!(stage.world.sent(social::T_SHARE), sent);
}

/// Round 8, 11: the screen learns whose share is still owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_screen_learns_whose_share_is_owed() {
    let stage = stage_with([true; 3], false).await;
    let ann = &stage.trustees[0];
    guard(&stage.world.relay).seal_fails.insert(ann.me());
    let status = stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    let json = serde_json::to_value(&status).expect("json");
    let people = json["people"].as_array().expect("people");
    for p in people {
        let owed = p["pubkey"].as_str() == Some(ann.me().as_str());
        assert_eq!(p["owed"], Value::Bool(owed), "{p}");
    }
}

/// Round 8 (the reviewer's sequence): a key issued, the people set up, a
/// reissue rolled back, the people turned off and set up again — every
/// deal under a generation of its own, above the one before, and vcloud
/// records the last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn issue_setup_rollback_disable_setup_never_reuse_a_generation() {
    let stage = stage_with([true; 3], false).await;
    let pq = Arc::new(escrow::testing::FakePq::default());
    let social = serve_owner_with(stage.owner.clone(), stage.api.clone(), Some(pq.clone() as Arc<dyn PqAccount>)).await;
    let device = Issuing::new().await;
    let env = device.env(&stage, pq.as_ref(), &social);
    let mut seen = vec![set_generation(&stage.owner).await];
    let issued = crate::reissue::reissue(&env, "", false).await.expect("reissue");
    seen.push(issued.generation);
    let (ben, cid) = (&stage.trustees[1], &stage.trustees[2]);
    guard(&stage.world.relay).seal_fails.extend([ben.me(), cid.me()]);
    assert!(crate::reissue::reissue(&env, "", false).await.is_err(), "rolled back");
    guard(&stage.world.relay).seal_fails.clear();
    social.settle().await.expect("settled");
    seen.push(set_generation(&stage.owner).await);
    assert_eq!(recorded(&stage), *seen.last().expect("one"));
    social.disable().await.expect("off");
    let status = social.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    seen.push(status.generation);
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "{seen:?}");
    assert_eq!(recorded(&stage), status.generation);
}

/// Round 9, 1 and 6: a revoke without a digest (a released owner build,
/// which uses a generation again after «Выключить» and a setup under the
/// same words) or with a digest that is not 64 lowercase hex is not
/// remembered: the share of that generation read after it is kept and
/// acked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoke_without_a_proper_digest_is_not_remembered_against_a_share() {
    let stage = stage_with([true, true, false], true).await;
    let ann = &stage.trustees[0];
    let owner = stage.owner.me();
    let before = ann.shares.snapshot();
    stage.world.away(&ann.me());
    let g = fresh(&stage).await;
    let rk2 = RecoveryKey::generate().expect("rk");
    stage.social.deliver(&rk2, g, recorded(&stage)).await.expect("Ben and Cid acked");
    stage.world.silence(true);
    assert!(stage.social.revoke(g).await.is_err(), "no deal anew yet");
    let notes = stage.world.held_for(&ann.me());
    let (share, revoke) = (note_of(&notes, social::T_SHARE), note_of(&notes, social::T_REVOKE));
    let digest = digest_in(&share);
    for (what, named) in [
        ("no digest", None),
        ("upper case", Some(digest.to_uppercase())),
        ("short", Some(digest[..62].to_string())),
    ] {
        let mut revoke = revoke.clone();
        match named {
            Some(named) => revoke.fields.insert("digest".into(), Value::String(named)),
            None => revoke.fields.remove("digest"),
        };
        let elsewhere = World::new();
        let device = Device::new(&elsewhere, Some([0x11; 32]), "");
        elsewhere.befriend(&device.me(), &owner);
        let boxed = Arc::new(before.snapshot());
        let side = TrusteeSide::new(device, boxed.clone());
        let _ = side.on_note(&revoke).await;
        let _ = side.on_note(&share).await;
        let kept = trustee::share_of(boxed.as_ref(), &owner).await.expect("box");
        assert_eq!(kept.map(|(g, _)| g), Some(g), "{what}: the share is kept");
        assert_eq!(elsewhere.sent(social::T_ACK), 1, "{what}: and acked");
        assert_eq!(boxed.get(&format!("{owner}:revoked")).await.expect("box"), None, "{what}: nothing remembered");
    }
}

/// Round 9, 2б: «Выключить» on a device whose set another device took over
/// is this device's alone — its own shares revoked by their digests, the
/// set forgotten; the other device's config stays on vcloud and so do the
/// shares it dealt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_off_a_set_taken_over_leaves_the_other_devices_config() {
    let stage = stage().await;
    let first = set_generation(&stage.owner).await;
    let second = Device::new(&stage.world, Some([0x3f; 32]), "Owner");
    escrow::save_rk(second.boxed.as_ref(), &stage.rk, first).await.expect("rk kept");
    let other = serve_owner(second.clone(), stage.api.clone()).await;
    let status = other.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    until_async("everyone acked the second device's set", || async { other.status().await.map(|s| s.acked).unwrap_or(0) == 3 }).await;
    let revokes = stage.world.sent(social::T_REVOKE);
    stage.social.disable().await.expect("turned off here");
    assert_eq!(recorded(&stage), status.generation, "the other device's config stays");
    assert!(social::load(stage.owner.boxed.as_ref()).await.expect("load").is_none(), "the set forgotten here");
    assert_eq!(stage.world.sent(social::T_REVOKE), revokes + 3);
    for t in &stage.trustees {
        let key = format!("{}:revoked", stage.owner.me());
        until_async("the revoke read", || async { t.shares.get(&key).await.ok().flatten().is_some() }).await;
        assert_eq!(kept(t, &stage.owner.me()).await.0, status.generation, "the other device's share stays");
    }
}

/// Round 9, 2б: the config gone from vcloud (another device turned the
/// recovery off) leaves the set of this device stale at its round: no ping
/// leaves, and the screen learns it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_whose_config_is_gone_is_stale() {
    let stage = stage().await;
    stage.api.recovery_config_delete(None).await.expect("deleted elsewhere");
    let pings = stage.world.sent(social::T_PING);
    let status = stage.social.check(true).await.expect("checked");
    assert!(status.stale, "the screen learns it");
    assert_eq!(status.stale_reason, Some(social::StaleReason::TurnedOff), "and why (round 11, 2)");
    assert_eq!(stage.world.sent(social::T_PING), pings, "no ping");
}

/// Round 9, 8: a config written whose answer was lost on both hosts: the
/// setup says so and nothing leaves; the next one finds vcloud's record at
/// this device's own top and deals above it, not stale.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_config_whose_answer_was_lost_is_dealt_above_next_time() {
    let stage = stage().await;
    stage.fake.lose_config_answers(2);
    let sent = stage.world.sent(social::T_SHARE);
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err());
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "nothing left");
    let lost = recorded(&stage);
    let status = stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    assert!(status.generation > lost && !status.stale);
    assert_eq!(recorded(&stage), status.generation);
}

/// Round 9, 10: the command of the setup refuses while a reissue is under
/// way before the escrow is written with the numbers of the new set.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_command_of_the_setup_waits_for_the_reissue_before_the_escrow() {
    let stage = stage().await;
    let pending = reissue::Pending {
        rk_hex: Zeroizing::new("00".repeat(16)),
        generation: 9,
        address: "a".repeat(64),
        fingerprint: String::new(),
        base_fingerprint: None,
        sealed_sha256: String::new(),
        written_at: 0,
        started_at: 0,
        committed: false,
        pq_generation: 0,
        pq_withheld: None,
        stage: Default::default(),
        for_shares: false,
        wrap: None,
        stuck: None,
        no_room: false,
        anyway: false,
        kept: None,
        anchored: false,
        replacing: None,
        replaced: false,
        swept: false,
        stuck_since: None,
        people_since: None,
        people_last: None,
        over: None,
    };
    stage.owner.boxed.put(reissue::KEY_PENDING, &serde_json::to_vec(&pending).expect("json")).await.expect("kept");
    let app = tauri::test::mock_app();
    let handle = app.handle().clone();
    veydan_shell::provide::<dyn PeerNotes, _, _>(&handle, stage.owner.clone() as Arc<dyn PeerNotes>);
    veydan_shell::provide::<dyn Contacts, _, _>(&handle, stage.owner.clone() as Arc<dyn Contacts>);
    veydan_shell::provide::<dyn LockBox, _, _>(&handle, stage.owner.boxed.clone() as Arc<dyn LockBox>);
    veydan_shell::provide::<dyn CloudApi, _, _>(&handle, stage.api.clone());
    veydan_shell::provide::<dyn veydan_shell::seams::Signer, _, _>(&handle, escrow::testing::signer([0x3f; 32]));
    let e = social::cloud_trustees_setup(2, stage.people.clone(), handle).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(escrow::words::REISSUE_PENDING));
}

/// Round 9, 3: a reissue whose config another device wrote a moment before
/// under the same generation: nothing leaves, the set of this device is
/// stale, and the rollback revokes nothing — no share of that generation
/// left here, and the other device's shares are of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reissue_raced_at_its_config_sends_nothing() {
    let stage = stage().await;
    let g = fresh(&stage).await;
    let rk2 = RecoveryKey::generate().expect("rk");
    stage.fake.race_config(1);
    let (shares, revokes) = (stage.world.sent(social::T_SHARE), stage.world.sent(social::T_REVOKE));
    let e = stage.social.deliver(&rk2, g, recorded(&stage)).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some("generation_stale"));
    stage.social.revoke(g).await.expect("rolled back");
    assert_eq!(stage.world.sent(social::T_SHARE), shares, "no share");
    assert_eq!(stage.world.sent(social::T_REVOKE), revokes, "no revoke");
    assert_eq!(recorded(&stage), g, "the other device's config stays");
    let set = serde_json::to_value(social::load(stage.owner.boxed.as_ref()).await.expect("load")).expect("json");
    assert_eq!(set["stale"], Value::Bool(true));
}

/// Round 9, 8: a reissue whose config was written and its answer lost on
/// both hosts is rolled back with vcloud's record at its generation and
/// the hash of a key dropped; the key in force is owed a deal, and the pass
/// makes it above that generation — the config names the key in force
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reissue_whose_config_answer_was_lost_is_dealt_anew_by_the_pass() {
    let stage = stage().await;
    let g = fresh(&stage).await;
    let rk2 = RecoveryKey::generate().expect("rk");
    stage.fake.lose_config_answers(2);
    let shares = stage.world.sent(social::T_SHARE);
    assert!(stage.social.deliver(&rk2, g, recorded(&stage)).await.is_err());
    assert_eq!(stage.world.sent(social::T_SHARE), shares, "nothing left");
    stage.social.revoke(g).await.expect("rolled back");
    assert_eq!(recorded(&stage), g, "the write whose answer was lost stands");
    stage.social.settle().await.expect("the pass");
    let set = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set");
    assert!(set.generation > g && !set.stale, "dealt above it");
    assert_eq!(recorded(&stage), set.generation);
    let hash = stage.fake.config().and_then(|c| c["set_hash"].as_str().map(str::to_string));
    assert_eq!(hash, Some(social::set_hash_of(&stage.rk)), "the config names the key in force");
}

/// Round 10, 1: the answer of the first host lost after the write, the
/// client asks the second: the same write is answered as written — the
/// setup deals under the generation it took, once, not stale.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_setup_whose_first_answer_was_lost_is_answered_by_the_next_host() {
    let stage = stage().await;
    let top = escrow::load_top(stage.owner.boxed.as_ref()).await.expect("top");
    stage.fake.lose_config_answers(1);
    let sent = stage.world.sent(social::T_SHARE);
    let status = stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    assert_eq!(status.generation, top + 1, "the generation it took, not one above its own write");
    assert!(!status.stale);
    assert_eq!(recorded(&stage), status.generation);
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 3, "one deal");
}

/// Round 10, 1: step 5 of a reissue whose first answer was lost: the next
/// host answers the same write, and the shares leave.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reissue_whose_first_answer_was_lost_delivers() {
    let stage = stage().await;
    let g = fresh(&stage).await;
    let rk2 = RecoveryKey::generate().expect("rk");
    stage.fake.lose_config_answers(1);
    stage.social.deliver(&rk2, g, recorded(&stage)).await.expect("delivered and acked");
    let set = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set");
    assert_eq!((set.generation, set.stale, set.resend_owed), (g, false, false));
    assert_eq!(recorded(&stage), g);
}

/// Round 10, 1: the deal anew after a rollback whose first answer was
/// lost is not stale: the pass deals it once and the people hold shares.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deal_anew_whose_first_answer_was_lost_is_made() {
    let stage = stage_with([true, true, false], true).await;
    rollback_owed(&stage).await;
    stage.fake.lose_config_answers(1);
    stage.social.settle().await.expect("the pass");
    let set = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set");
    assert!(!set.stale && !set.resend_owed, "dealt");
    assert_eq!(recorded(&stage), set.generation);
}

/// Round 10, 3: a set that owes a deal writes no hash of its own while the
/// deal cannot be made: vcloud's record may be this device's write whose
/// answer was lost, and the hash under the set's generation would be
/// refused as another device's — a false stale.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_owing_a_deal_writes_no_hash() {
    let stage = stage_with([true, true, false], true).await;
    let mut set = serde_json::to_value(social::load(stage.owner.boxed.as_ref()).await.expect("load")).expect("json");
    set["hashed"] = Value::Bool(false);
    stage.owner.boxed.put(social::KEY_TRUSTEES, &serde_json::to_vec(&set).expect("json")).await.expect("kept");
    // Cid updated: a setup on an account with the protection takes only
    // people with a key record (variant A); then no relay answers of him,
    // and the deal cannot be made.
    let cid = stage.trustees[2].me();
    stage.world.record(&cid);
    stage.fake.lose_config_answers(2);
    let refused = stage.social.setup(2, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    assert!(refused.is_some_and(|c| c != social::words::TRUSTEE_NEEDS_UPDATE), "no answer");
    guard(&stage.world.relay).records.remove(&cid);
    stage.world.silence(true);
    let _ = stage.social.check(true).await;
    let set = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set");
    assert!(set.resend_owed && !set.stale, "still owed, not stale");
    stage.world.silence(false);
    stage.social.settle().await.expect("the pass");
    let set = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set");
    assert!(!set.resend_owed && !set.stale, "dealt");
    assert_eq!(recorded(&stage), set.generation);
}

/// Round 10, 4: «Выключить» after this device's own write whose answer was
/// lost (vcloud's record above the set, not above what this device knows)
/// deletes the config: it is this device's, not another's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_off_after_an_own_write_whose_answer_was_lost_deletes_the_config() {
    let stage = stage().await;
    stage.fake.lose_config_answers(2);
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err(), "no answer");
    assert!(recorded(&stage) > set_generation(&stage.owner).await);
    stage.social.disable().await.expect("turned off");
    assert_eq!(stage.fake.config(), None, "the config deleted");
}

/// Round 10, 5: the config is deleted before any revoke: a DELETE that
/// fails leaves the set and its shares as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_off_deletes_the_config_before_the_revokes() {
    let stage = stage().await;
    stage.fake.refuse_config_deletes(true);
    let revokes = stage.world.sent(social::T_REVOKE);
    assert!(stage.social.disable().await.is_err());
    assert_eq!(stage.world.sent(social::T_REVOKE), revokes, "no revoke");
    assert!(social::load(stage.owner.boxed.as_ref()).await.expect("load").is_some(), "the set kept");
}

/// Row 123, m8: a `DELETE` vcloud refused deleted nothing — the record
/// read again is still there — so the mark of this device's deletion
/// goes with the refusal. A config another device removes afterwards is
/// then read as that device's turning off, not as this one's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_vcloud_refused_leaves_no_mark_of_a_deletion_here() {
    let stage = stage().await;
    stage.fake.refuse_config_deletes(true);
    assert!(stage.social.disable().await.is_err());
    let set = social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("the set kept");
    assert_eq!(set.delete_sent, None, "nothing was deleted, nothing is remembered");

    stage.fake.refuse_config_deletes(false);
    stage.api.recovery_config_delete(None).await.expect("deleted elsewhere");
    let status = stage.social.check(true).await.expect("checked");
    assert_eq!((status.stale, status.stale_reason), (true, Some(social::StaleReason::TurnedOff)), "another device's turning off");
}

/// Round 10, 6: a reissue for new words on a device whose set has no
/// config on vcloud (another device turned the recovery off) deals no
/// shares to that set: the words are new, the set is stale.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reissue_deals_nothing_to_a_set_whose_config_is_gone() {
    let stage = stage_with([true; 3], false).await;
    let pq = Arc::new(escrow::testing::FakePq::default());
    let social = serve_owner_with(stage.owner.clone(), stage.api.clone(), Some(pq.clone() as Arc<dyn PqAccount>)).await;
    let device = Issuing::new().await;
    let env = device.env(&stage, pq.as_ref(), &social);
    stage.api.recovery_config_delete(None).await.expect("deleted elsewhere");
    let sent = stage.world.sent(social::T_SHARE);
    let issued = crate::reissue::reissue(&env, "", false).await.expect("reissue");
    assert_eq!(issued.trustees_stale, Some(social::StaleReason::TurnedOff), "the result says so");
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "no share");
    assert_eq!(stage.fake.config(), None, "no config written");
    // Round 11, 2: stale at once, with why, before any pass.
    let set = serde_json::to_value(social::load(stage.owner.boxed.as_ref()).await.expect("load")).expect("json");
    assert_eq!((set["stale"].clone(), set["stale_reason"].clone()), (Value::Bool(true), Value::from("turned_off")));
}

/// Round 11, 1: this device took a generation and wrote nothing with it (a
/// reissue refused after it took one: a wrong PIN, a deal refused); another
/// device then writes that very generation. «Выключить» here is this
/// device's alone: the other device's config stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_off_leaves_a_config_another_device_wrote_under_a_generation_this_one_only_took() {
    let stage = stage().await;
    let first = set_generation(&stage.owner).await;
    let taken = fresh(&stage).await;
    let second = Device::new(&stage.world, Some([0x3f; 32]), "Owner");
    escrow::save_rk(second.boxed.as_ref(), &stage.rk, first).await.expect("rk kept");
    let other = serve_owner(second.clone(), stage.api.clone()).await;
    let status = other.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    assert_eq!(status.generation, taken, "the generation this device only took");
    stage.social.disable().await.expect("turned off here");
    assert_eq!(recorded(&stage), status.generation, "the other device's config stays");
}

/// Round 11, 4: a DELETE applied whose answer was lost on both hosts: the
/// set stays, and the next «Выключить» finds the config gone, knows the
/// deletion for its own and the escrow says 0 of 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_off_whose_answer_was_lost_ends_with_the_numbers_off() {
    let stage = stage().await;
    let boxed = stage.owner.boxed.as_ref();
    if escrow::load_state(boxed).await.expect("state").is_none() {
        let state = serde_json::from_value(serde_json::json!({
            "address": "a".repeat(64), "fingerprint": "f", "generation": 1, "written_at": 0, "recovery_k": 2, "recovery_n": 3
        }))
        .expect("state");
        escrow::save_state(boxed, &state).await.expect("saved");
    }
    stage.fake.lose_delete_answers(2);
    assert!(stage.social.disable().await.is_err(), "no answer");
    assert_eq!(stage.fake.config(), None, "the DELETE was applied");
    assert!(social::load(boxed).await.expect("load").is_some(), "the set waits");
    stage.social.disable().await.expect("turned off");
    assert!(social::load(boxed).await.expect("load").is_none());
    assert!(escrow::load_state(boxed).await.expect("state").expect("a state").numbers_off, "0 of 0");
}

/// Round 11, 3: vcloud answers the config under another generation than
/// written: not taken for a write of this deal — nothing leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_config_answered_under_another_generation_is_not_taken() {
    let stage = stage().await;
    stage.fake.answer_another_generation();
    let sent = stage.world.sent(social::T_SHARE);
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err());
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "nothing left");
}

/// The set of this device as it stands in the box.
async fn the_set(stage: &Stage) -> social::Trustees {
    social::load(stage.owner.boxed.as_ref()).await.expect("load").expect("a set")
}

/// Round 12 of the review, 1: two writes of the deal owed after a
/// rollback, neither answered — the first stood on vcloud, the second never
/// reached it. vcloud's record is this device's first write: the pass deals
/// above it, and the set is never stale for it (one mark of the last write
/// took the first for another device's, and nobody held the key in force).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_writes_without_an_answer_leave_the_record_this_devices_own() {
    let stage = stage_with([true, true, false], true).await;
    rollback_owed(&stage).await;
    let before = recorded(&stage);
    stage.fake.lose_config_answers(2);
    stage.social.settle().await.expect("the pass");
    let landed = recorded(&stage);
    assert!(landed > before, "the first write stands");
    stage.fake.drop_config_writes(2);
    stage.social.settle().await.expect("the pass");
    assert_eq!(recorded(&stage), landed, "the second never reached vcloud");
    let set = the_set(&stage).await;
    assert!(set.resend_owed && !set.stale, "still owed, not stale");
    stage.social.settle().await.expect("the pass");
    let set = the_set(&stage).await;
    assert!(!set.stale && !set.resend_owed, "dealt above its own write");
    assert!(set.generation > landed);
    assert_eq!(recorded(&stage), set.generation);
}

/// Round 12, 1: the same with a setup tried again after a lost answer: the
/// first write stood, the second never reached vcloud; the check finds the
/// first, this device's own, and the set is not stale.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_setup_tried_again_after_a_lost_answer_is_not_stale() {
    let stage = stage().await;
    stage.fake.lose_config_answers(2);
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err(), "no answer");
    stage.fake.drop_config_writes(2);
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err(), "no answer");
    let status = stage.social.check(true).await.expect("checked");
    assert!(!status.stale, "the record is this device's first write");
    let status = stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    assert!(!status.stale);
    assert_eq!(recorded(&stage), status.generation);
}

/// A setup of this device whose write never reached vcloud, then a second
/// device that sets the people up under that very generation; the status
/// of the second device's setup.
async fn another_device_writes_the_generation_left_unanswered(stage: &Stage) -> social::TrusteesStatus {
    let first = set_generation(&stage.owner).await;
    stage.fake.drop_config_writes(2);
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err(), "no answer");
    let second = Device::new(&stage.world, Some([0x3f; 32]), "Owner");
    escrow::save_rk(second.boxed.as_ref(), &stage.rk, first).await.expect("rk kept");
    let other = serve_owner(second.clone(), stage.api.clone()).await;
    let status = other.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    let top = escrow::load_top(stage.owner.boxed.as_ref()).await.expect("top");
    assert_eq!(status.generation, top, "the generation of this device's write that never came");
    status
}

/// Round 12, 3: «Выключить» after a write of this device that never
/// reached vcloud, whose generation another device then wrote: the record
/// is not this device's (another deal), the turning off is this device's
/// alone and the other device's config stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_off_leaves_another_devices_config_under_the_generation_of_a_write_that_never_landed() {
    let stage = stage().await;
    let status = another_device_writes_the_generation_left_unanswered(&stage).await;
    stage.social.disable().await.expect("turned off here");
    assert_eq!(recorded(&stage), status.generation, "the other device's config stays");
}

/// Round 12, 3: the same, and the pass of this device, which owes a deal
/// after that write: it never deals over the other device's config — the
/// set is stale, superseded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pass_never_deals_over_another_devices_config_under_the_generation_of_a_write_that_never_landed() {
    let stage = stage().await;
    let status = another_device_writes_the_generation_left_unanswered(&stage).await;
    let config = stage.fake.config();
    stage.social.settle().await.expect("the pass");
    assert_eq!(stage.fake.config(), config, "the other device's config stays as written");
    let set = the_set(&stage).await;
    assert_eq!((set.stale, set.stale_reason), (true, Some(social::StaleReason::Superseded)));
    assert_eq!(recorded(&stage), status.generation);
}

/// Round 12, 2: a set of a build that kept no shares, dealt anew for a
/// person who did not answer a ping, whose write of the config got no
/// answer: the set is kept owing the deal, and the pass makes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deal_anew_of_an_older_set_without_an_answer_is_kept_owed() {
    let stage = stage().await;
    as_released(&stage).await;
    // Ben was pinged and never answered; a week later his share is lost.
    let mut set = serde_json::to_value(the_set(&stage).await).expect("json");
    set["people"][1]["pinged_at"] = Value::from(stage.world.clock()());
    stage.owner.boxed.put(social::KEY_TRUSTEES, &serde_json::to_vec(&set).expect("json")).await.expect("kept");
    stage.world.later(social::PONG_WAIT_SECS);
    stage.fake.lose_config_answers(2);
    let sent = stage.world.sent(social::T_SHARE);
    let _ = stage.social.check(false).await;
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "nothing left");
    assert!(the_set(&stage).await.resend_owed, "the deal owed is kept");
    stage.social.settle().await.expect("the pass");
    let set = the_set(&stage).await;
    assert!(!set.resend_owed && !set.stale, "dealt");
    assert_eq!(recorded(&stage), set.generation);
}

/// Round 12, 4: this device's own DELETE whose answer was lost: the check
/// finds the config gone and tells it as this device's turning off, not
/// another device's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_off_whose_answer_was_lost_is_not_told_as_another_devices() {
    let stage = stage().await;
    stage.fake.lose_delete_answers(2);
    assert!(stage.social.disable().await.is_err(), "no answer");
    let status = stage.social.check(true).await.expect("checked");
    assert!(status.stale);
    assert_eq!(serde_json::to_value(status.stale_reason).expect("json"), Value::from("turned_off_here"));
}

/// Round 12, 4 and 5: a reissue that finds the config gone marks the set
/// stale and tells the screen at once; gone by this device's own DELETE
/// whose answer was lost, it says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_a_reissue_marks_stale_is_told_to_the_screen() {
    let stage = stage_with([true; 3], false).await;
    let pq = Arc::new(escrow::testing::FakePq::default());
    let told: Arc<Mutex<Vec<social::TrusteesStatus>>> = Arc::default();
    let heard = told.clone();
    let social = serve_owner_with(stage.owner.clone(), stage.api.clone(), Some(pq.clone() as Arc<dyn PqAccount>))
        .await
        .on_change(Arc::new(move |status| guard(&heard).push(status)));
    let device = Issuing::new().await;
    let env = device.env(&stage, pq.as_ref(), &social);
    stage.fake.lose_delete_answers(2);
    assert!(stage.social.disable().await.is_err(), "no answer");
    guard(&told).clear();
    let issued = crate::reissue::reissue(&env, "", false).await.expect("reissue");
    let told = guard(&told).clone();
    assert!(told.iter().any(|s| s.stale), "the screen learns it: {told:?}");
    assert_eq!(serde_json::to_value(issued.trustees_stale).expect("json"), Value::from("turned_off_here"));
}

/// Merge of 5б, Fable 2.3: «Удалить аккаунт» with the shares revoked sends
/// the revokes only once vcloud deleted the account. A deletion that fails
/// revokes nothing — the trusted people keep their shares and the set
/// stays whole; the deletion that goes through revokes them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_shares_are_revoked_only_after_the_account_is_deleted() {
    let stage = stage().await;
    let app = tauri::test::mock_app();
    let handle = app.handle().clone();
    veydan_shell::provide::<dyn PeerNotes, _, _>(&handle, stage.owner.clone() as Arc<dyn PeerNotes>);
    veydan_shell::provide::<dyn Contacts, _, _>(&handle, stage.owner.clone() as Arc<dyn Contacts>);
    veydan_shell::provide::<dyn LockBox, _, _>(&handle, stage.owner.boxed.clone() as Arc<dyn LockBox>);
    veydan_shell::provide::<dyn CloudApi, _, _>(&handle, stage.api.clone());
    veydan_shell::provide::<dyn veydan_shell::seams::Signer, _, _>(&handle, escrow::testing::signer([0x3f; 32]));
    let gate: Arc<dyn crate::delete::LockGate> = Arc::new(crate::fake::FakeLock(None));
    veydan_shell::provide::<dyn crate::delete::LockGate, _, _>(&handle, gate);
    tauri::Manager::manage(&app, crate::activate::Activation::default());
    let revokes = stage.world.sent(social::T_REVOKE);
    // vcloud out of reach: the deletion fails.
    stage.fake.go_down();
    let refused = crate::delete::cloud_delete_account(handle.clone(), "DELETE".into(), None, true).await;
    assert!(refused.is_err());
    assert_eq!(stage.world.sent(social::T_REVOKE), revokes, "no revoke");
    assert!(social::load(stage.owner.boxed.as_ref()).await.expect("load").is_some(), "the set stays");
    stage.fake.come_back();
    let receipt = crate::delete::cloud_delete_account(handle, "DELETE".into(), None, true).await.expect("deleted");
    assert_eq!(receipt.shares_revoked, 3);
    assert_eq!(stage.world.sent(social::T_REVOKE), revokes + 3);
}

/// Row 153 of the plan, through the asking side: the answer to the request
/// is lost on its way, the next host says `pow_replayed` — the request is
/// given up under its T and made again, and the person asks once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_answer_to_the_request_does_not_block_the_asker() {
    let stage = stage().await;
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    stage.fake.lose_request_answers(1);
    let view = requester.start(&stage.owner.me()).await.expect("the request is made all the same");
    assert_eq!(view.phase, RequestPhase::Waiting);
    assert_eq!((view.k, view.n), (2, 3));
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"));
    assert_eq!(stage.fake.request_id(), view.request_id, "the request that stands is the one of the session");
    // Its T answers for it: «Отменить» gives it up.
    requester.cancel().await;
    assert_eq!(stage.fake.request_state().as_deref(), Some("expired"));
}

/// Row 153, the answer lost on the last host the client has: no host is
/// left to say `pow_replayed`, the try fails, and the request stands open
/// under a T only this device holds. The T is kept: the next try reads
/// the request, gives it up under that T and makes its own — the person
/// is not told `request_open` for thirty minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_lost_on_the_last_host_is_given_up_by_the_next_try() {
    let stage = stage().await;
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    stage.fake.leave_requests_unserved(1);
    stage.fake.lose_request_answers(1);
    assert!(requester.start(&stage.owner.me()).await.is_err(), "no answer came");
    let lost = stage.fake.request_id().expect("the server opened it");
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"));

    let view = requester.start(&stage.owner.me()).await.expect("the next try is not blocked");
    assert_eq!(view.phase, RequestPhase::Waiting);
    assert_ne!(view.request_id.as_deref(), Some(lost.as_str()), "a request of its own");
    assert_eq!(stage.fake.request_id(), view.request_id);
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"));
    let abandons = stage.fake.log().iter().filter(|l| l.starts_with("POST /cloud/v1/recovery/abandon")).count();
    assert_eq!(abandons, 1, "the lost one was given up, once");
}

/// The restore of a request that starts another request of the same device
/// while it runs: the session in place is then a later one, with a T of its
/// own.
struct Restarting {
    inner: Recorder,
    requester: Requester,
    npub: String,
}

impl Restorer for Restarting {
    fn restore<'a>(
        &'a self,
        words: &'a str,
        account: &'a str,
        secret: NewSecret,
        vault: Vault,
        answers: request::ClassicalAnswers,
    ) -> SeamFuture<'a, Restored> {
        Box::pin(async move {
            self.requester.start(&self.npub).await.expect("a new request over the one being restored");
            self.inner.restore(words, account, secret, vault, answers).await
        })
    }
}

/// Row 153 of the plan: `finish` took the id of its request before the
/// restore and the T of whatever session was current after it. A request
/// started meanwhile was marked restored, lost its T and had its T sign the
/// close of the other request. The words of a round touch the session of
/// that round alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_leaves_a_request_started_meanwhile_alone() {
    let stage = stage().await;
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    let first = requester.start(&stage.owner.me()).await.expect("request");
    for who in [0, 1] {
        let person = helper(&stage, &stage.trustees[who]);
        person.lookup(&stage.owner.me()).await.expect("looked up");
        person.confirm(true).await.expect("sent");
    }
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let restorer = Restarting { inner: Recorder::of(&stage), requester: requester.clone(), npub: stage.owner.me() };
    let recovered = requester.finish(pin("4821"), Vault::Join, &restorer).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
    // Its own request went when the new one started; nothing closed it.
    assert!(!recovered.closed);
    let later = requester.poll();
    assert_ne!(later.request_id, first.request_id, "the session in place is the later request");
    assert_eq!(later.phase, RequestPhase::Waiting, "and it is still waiting for its answers");
    assert_eq!(stage.fake.request_id(), later.request_id);
    assert_eq!(stage.fake.request_state().as_deref(), Some("open"), "nothing closed the later request");
    assert!(!stage.fake.log().iter().any(|l| l.starts_with("POST /cloud/v1/recovery/close")), "no close under another T");
    // Its T is its own still: «Отменить» gives it up on the server.
    requester.cancel().await;
    assert_eq!(stage.fake.request_state().as_deref(), Some("expired"));
}

/// Row 150 of the plan: on our relay an expired key event is not handed
/// out to be told apart — it is gone, and «no event» reads as an asking app
/// of before the key, so a share of a set that is not all hybrid would
/// leave under NIP-44. The event therefore outlives its request by far: a
/// trusted person who answers in the last minutes of a request, on a relay
/// whose clock runs ahead of vcloud's, still finds the key and seals the
/// answer hybrid. The relay of this test is as vrelay: past its
/// `expiration` the event is simply absent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_key_of_the_answers_is_still_there_when_the_request_is_about_to_end() {
    // A set with someone classical: its shares answer an old asking app
    // under NIP-44, which is what a missing key event would look like.
    let stage = stage_with([true, true, false], true).await;
    // The clocks of the world agree with the fake's (it stamps the request
    // by the real one).
    let real = crate::api::now().expect("clock");
    stage.world.clock.store(real, Ordering::SeqCst);
    let clean = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &clean);
    requester.start(&stage.owner.me()).await.expect("request");
    let request = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open");
    let t_pub = request.temp_pub.clone().expect("t");
    // The relay's clock reads 36 minutes later: the last minutes of the
    // request for the trusted person and a relay some minutes ahead. The
    // request is open on the server still.
    stage.world.later(36 * 60);
    assert!(stage.world.clock.load(Ordering::SeqCst) > request.expires_at + 300, "past the term of before");
    let help = helper(&stage, &stage.trustees[2]);
    let seen = help.lookup(&stage.owner.me()).await.expect("seen");
    assert_eq!(seen.sealed, Some(true), "the key is found, not «an old app»");
    let sent = help.confirm(true).await.expect("answered");
    assert!(sent.hybrid);
    assert_eq!(stage.world.wraps_to(trustee::T_ANSWER, &t_pub), [true], "nothing left under NIP-44");

    // The second offer fails and the request goes on under the first (N5):
    // that one too outlives the request by a day.
    requester.cancel().await;
    let offered = guard(&stage.world.relay).offered.len();
    guard(&stage.world.relay).offers_fail_after = Some(offered + 1);
    let again = Device::new(&stage.world, None, "");
    let requester = requester_of(&stage, &again);
    requester.start(&stage.owner.me()).await.expect("request under the first offer");
    let request = stage.api.recovery_request_get(&stage.owner.me()).await.expect("get").expect("open");
    let t_pub = request.temp_pub.clone().expect("t");
    stage.world.later(36 * 60);
    let help = helper(&stage, &stage.trustees[2]);
    assert_eq!(help.lookup(&stage.owner.me()).await.expect("seen").sealed, Some(true));
    assert!(help.confirm(true).await.expect("answered").hybrid);
    assert_eq!(stage.world.wraps_to(trustee::T_ANSWER, &t_pub), [true]);
}

// ── Row 123 of the plan ──────────────────────────────────────────────────

/// The owner's `Social` of an app started again: the same box and relays,
/// its own client.
fn owner_social(stage: &Stage, api: Arc<dyn CloudApi>) -> Social {
    Social::new(stage.owner.clone(), stage.owner.boxed.clone(), api, stage.owner.me()).with(stage.world.clock(), WAIT)
}

/// The hash of the set vcloud keeps.
fn recorded_hash(stage: &Stage) -> Option<String> {
    stage.fake.config().and_then(|c| c["set_hash"].as_str().map(str::to_string))
}

/// Row 123, a: a vcloud that lies about the generation it records — a
/// number near `u32::MAX` — gets no deal above it: nothing is dealt,
/// written or sent, and the highest generation of this device, which is
/// kept through the deletion of the account, does not move. The lie gone,
/// the people are set up as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_generation_far_above_this_device_is_refused_and_spends_nothing() {
    let stage = stage().await;
    let boxed = stage.owner.boxed.as_ref();
    let top = escrow::load_top(boxed).await.expect("top");
    stage.fake.set_config(2, 3, u32::MAX - 1);
    let sent = stage.world.sent(social::T_SHARE);
    let refused = stage.social.setup(2, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    assert_eq!(refused.as_deref(), Some(escrow::words::GENERATION_UNREAL));
    assert_eq!(escrow::load_top(boxed).await, Ok(top), "nothing spent");
    assert_eq!(recorded(&stage), u32::MAX - 1, "nothing written");
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "nothing sent");
    // The edge of what is taken: the floor that far above, and one more.
    let known = top.max(set_generation(&stage.owner).await);
    let far = escrow::take_generation(boxed, known + escrow::FLOOR_JUMP + 1, 0).await.err().map(|e| e.code);
    assert_eq!(far.as_deref(), Some(escrow::words::GENERATION_UNREAL));
    assert_eq!(escrow::load_top(boxed).await, Ok(top));

    stage.fake.set_config(2, 3, set_generation(&stage.owner).await);
    let status = stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    assert_eq!(status.generation, top + 1);
    assert_eq!(escrow::load_top(boxed).await, Ok(top + 1));
}

/// Row 123, a: what vcloud's record raises the generation by is written
/// down only once vcloud took the write. A write that reached nobody
/// spends this device's own count, one, and the next deal takes the same
/// generation above the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_top_follows_the_record_only_once_vcloud_took_the_write() {
    let stage = stage().await;
    let boxed = stage.owner.boxed.as_ref();
    let top = escrow::load_top(boxed).await.expect("top");
    // Another device of the owner dealt up to 100.
    stage.fake.set_config(2, 3, 100);
    stage.fake.drop_config_writes(2);
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err(), "no host took it");
    assert_eq!(escrow::load_top(boxed).await, Ok(top + 1), "its own count, not the server's word");
    let status = stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    assert_eq!(status.generation, 101, "above the record");
    assert_eq!(escrow::load_top(boxed).await, Ok(101), "written down with the answer");
    assert_eq!(recorded(&stage), 101);
}

/// Row 123, b: the process dies while the config is written — vcloud took
/// it, the answer is never read. The write was written down before it was
/// asked: the app started again knows vcloud's record as its own, does not
/// call the set stale, and deals the key in force above it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_the_process_died_at_is_known_as_this_devices_own() {
    let stage = stage().await;
    let before = recorded(&stage);
    let dying = owner_social(&stage, Arc::new(stage.fake.client_dying_at("PUT", "/recovery/config")));
    let people = stage.people.clone();
    let setup = tokio::spawn(async move { dying.setup(2, people.clone(), &people).await.map(|_| ()) });
    until("vcloud took the write", || recorded(&stage) > before).await;
    setup.abort();
    let _ = setup.await;
    let orphan = recorded(&stage);
    assert_eq!(set_generation(&stage.owner).await, before, "the set in place stands");

    let status = stage.social.check(false).await.expect("the round of the app started again");
    assert!(!status.stale, "its own write, not another device's");
    let set = the_set(&stage).await;
    assert!(!set.resend_owed && set.generation > orphan, "the key in force dealt above it");
    assert_eq!(recorded(&stage), set.generation);
    assert_eq!(recorded_hash(&stage), Some(social::set_hash_of(&stage.rk)));
}

/// Row 123, b: the request was carried twice (a route changed under it):
/// the first copy was served, the answer of the second is `auth_replay`.
/// That is an answer unknown, not a refusal: the deal is owed, and the
/// pass makes it above this device's own write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_answered_as_a_replay_is_an_answer_unknown() {
    let stage = stage().await;
    let before = recorded(&stage);
    stage.fake.script_config([crate::fake::ConfigStep::Replayed]);
    let sent = stage.world.sent(social::T_SHARE);
    let e = stage.social.setup(2, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some("auth_replay"));
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "nothing left");
    assert!(recorded(&stage) > before, "the first copy was served");
    assert!(the_set(&stage).await.resend_owed, "the deal of the key in force is owed");
    stage.social.settle().await.expect("the pass");
    let set = the_set(&stage).await;
    assert!(!set.stale && !set.resend_owed, "dealt, not stale");
    assert_eq!(recorded(&stage), set.generation);
    assert_eq!(recorded_hash(&stage), Some(social::set_hash_of(&stage.rk)));
}

/// Row 123, b: the hosts fail differently — the first wrote and its
/// gateway timed out, the second refuses (`500`). The error read is the
/// second's, and says nothing of the first: the write is kept as this
/// device's, and the pass finds it standing and deals above it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_one_host_took_and_the_other_refused_is_found_by_the_pass() {
    let stage = stage().await;
    let before = recorded(&stage);
    stage.fake.script_config([crate::fake::ConfigStep::Lost, crate::fake::ConfigStep::Refused(500, "internal")]);
    let e = stage.social.setup(2, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some("internal"));
    let orphan = recorded(&stage);
    assert!(orphan > before, "the first host wrote");
    stage.social.settle().await.expect("the pass");
    let set = the_set(&stage).await;
    assert!(!set.stale && !set.resend_owed && set.generation > orphan, "dealt above it, not stale");
    assert_eq!(recorded(&stage), set.generation);
    assert_eq!(recorded_hash(&stage), Some(social::set_hash_of(&stage.rk)));
    // A refusal alone, nothing written: nothing is owed and nothing dealt.
    stage.fake.script_config([crate::fake::ConfigStep::Refused(500, "internal")]);
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err());
    let sent = stage.world.sent(social::T_SHARE);
    stage.social.settle().await.expect("the pass");
    assert_eq!(the_set(&stage).await.generation, set.generation, "no deal for a write that never stood");
    assert_eq!(stage.world.sent(social::T_SHARE), sent);
}

/// Row 123, b: a first setup — no set on this device yet — whose write
/// stands on vcloud while its answer was lost: no share left, no set is
/// kept, and vcloud would promise a recovery nobody can give. The write
/// was written down: the pass deletes this device's own config, and the
/// people are set up after it as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_setup_whose_answer_was_lost_leaves_no_config_behind() {
    let stage = stage().await;
    stage.social.disable().await.expect("turned off");
    assert_eq!(stage.fake.config(), None);
    stage.fake.lose_config_answers(2);
    let sent = stage.world.sent(social::T_SHARE);
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err(), "no answer");
    assert!(social::load(stage.owner.boxed.as_ref()).await.expect("load").is_none(), "no set");
    assert_eq!(stage.world.sent(social::T_SHARE), sent, "no share");
    let orphan = recorded(&stage);
    assert!(orphan > 0, "the write stands");
    stage.social.settle().await.expect("the pass");
    assert_eq!(stage.fake.config(), None, "this device's own config, deleted");
    assert_eq!(stage.owner.boxed.get(social::KEY_INTENTS).await.expect("box"), None);
    let status = stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("setup");
    assert!(status.generation > orphan && !status.stale);
}

/// Row 123, b: the same, and another device set its people up over the
/// write since: its config is left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_setup_whose_answer_was_lost_deletes_no_other_devices_config() {
    let stage = stage().await;
    stage.social.disable().await.expect("turned off");
    stage.fake.lose_config_answers(2);
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err(), "no answer");
    let orphan = recorded(&stage);
    stage
        .api
        .recovery_config_put(3, 5, orphan + 1, Some("c".repeat(64)), Some(orphan), Some("b".repeat(64)), None)
        .await
        .expect("another device's setup");
    let theirs = stage.fake.config();
    stage.social.settle().await.expect("the pass");
    assert_eq!(stage.fake.config(), theirs, "left as written");
}

/// Row 123, b: the process dies while «Выключить» deletes the config. The
/// deletion was written down before it was asked: the app started again
/// tells the config gone as this device's own turning off, and finishes
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_off_the_process_died_at_is_this_devices_own() {
    let stage = stage().await;
    let dying = owner_social(&stage, Arc::new(stage.fake.client_dying_at("DELETE", "/recovery/config")));
    let off = tokio::spawn(async move { dying.disable().await.map(|_| ()) });
    until("vcloud deleted the config", || stage.fake.config().is_none()).await;
    off.abort();
    let _ = off.await;
    let status = stage.social.check(false).await.expect("the round of the app started again");
    assert_eq!(
        (status.stale, status.stale_reason),
        (true, Some(social::StaleReason::TurnedOffHere)),
        "this device's turning off, not another device's"
    );
    stage.social.disable().await.expect("finished");
    assert!(social::load(stage.owner.boxed.as_ref()).await.expect("load").is_none());
}

/// Row 123, c: «Выключить» whose answer was lost deleted the config, and
/// with it vcloud's floor; another device then set its people up at the
/// generation of this set, or below it. A second «Выключить» here turns
/// the set off on this device alone: the record is the other device's by
/// its deal, whatever its generation, and is not deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_turn_off_leaves_the_config_another_device_made_since() {
    for below in [0, 1] {
        let stage = stage().await;
        let mine = set_generation(&stage.owner).await;
        stage.fake.lose_delete_answers(2);
        assert!(stage.social.disable().await.is_err(), "no answer");
        assert_eq!(stage.fake.config(), None, "deleted all the same");
        stage
            .api
            .recovery_config_put(3, 5, mine - below, Some("c".repeat(64)), Some(0), Some("b".repeat(64)), None)
            .await
            .expect("another device's setup");
        let theirs = stage.fake.config();
        stage.social.disable().await.expect("turned off here");
        assert_eq!(stage.fake.config(), theirs, "the other device's config stands");
        assert!(social::load(stage.owner.boxed.as_ref()).await.expect("load").is_none(), "the set forgotten here");
    }
}

/// Row 123, c: the hash of a set is written only over the record of that
/// very set. Another device's set made after a deletion stands at the
/// same generation: the pass of this device writes nothing over it and
/// its set is stale.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hash_is_not_written_over_another_devices_set_of_the_same_generation() {
    let stage = stage().await;
    let mine = set_generation(&stage.owner).await;
    let mut set = serde_json::to_value(the_set(&stage).await).expect("json");
    set["hashed"] = Value::Bool(false);
    stage.owner.boxed.put(social::KEY_TRUSTEES, &serde_json::to_vec(&set).expect("json")).await.expect("kept");
    stage.api.recovery_config_delete(None).await.expect("turned off elsewhere");
    stage
        .api
        .recovery_config_put(3, 5, mine, Some("c".repeat(64)), Some(0), Some("b".repeat(64)), None)
        .await
        .expect("another device's setup");
    let theirs = stage.fake.config();
    stage.social.settle().await.expect("the pass");
    assert_eq!(stage.fake.config(), theirs, "not written over");
    let set = the_set(&stage).await;
    assert_eq!((set.stale, set.stale_reason), (true, Some(social::StaleReason::Superseded)));
}

/// Row 123, d: a stale set says nothing of the numbers of the escrow. The
/// object at the address names the numbers of the set another device made
/// above this one; the write of this device keeps them, not its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_set_keeps_its_numbers_out_of_the_escrow() {
    let stage = stage().await;
    let device = Issuing::new().await;
    let pq = escrow::testing::FakePq::default();
    let env = device.env(&stage, &pq, &stage.social);
    // The numbers of the set made elsewhere, as its escrow names them.
    crate::overwritten::refresh_announcing(&env.sources, env.store, env.boxed, 3, 5, true).await.expect("their escrow");
    let auth = stage.rk.escrow_auth().expect("auth");
    let rk = &stage.rk;
    let numbers = |bytes: Vec<u8>| async move {
        let there = escrow::open_any(rk, bytes).await.expect("opens");
        (there.base.recovery.k, there.base.recovery.n)
    };
    assert_eq!(numbers(env.store.get(&auth).await.expect("there")).await, (3, 5));
    let mut set = the_set(&stage).await;
    assert_eq!((set.k, set.n), (2, 3));
    set.stale = true;
    set.stale_reason = Some(social::StaleReason::Superseded);
    stage.owner.boxed.put(social::KEY_TRUSTEES, &serde_json::to_vec(&set).expect("json")).await.expect("kept");
    crate::overwritten::refresh(&env.sources, env.store, env.boxed, true).await.expect("refresh");
    assert_eq!(numbers(env.store.get(&auth).await.expect("there")).await, (3, 5), "not the numbers of a stale set");
}

/// Row 134 of the plan, with trusted people in place and the real
/// [`Social`]: the first step of a reissue sends nothing and writes
/// nothing on vcloud — the people keep the shares of the key in force,
/// its config stands, the round goes on as ever. Only the confirmation
/// deals the new key to them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_people_keep_their_shares_until_the_new_words_are_confirmed() {
    let stage = stage().await;
    let pq = escrow::testing::FakePq::default();
    let device = Issuing::new().await;
    let env = device.env(&stage, &pq, &stage.social);
    let (shares, revokes) = (stage.world.sent(social::T_SHARE), stage.world.sent(social::T_REVOKE));
    let (generation, hash) = (recorded(&stage), recorded_hash(&stage));

    let shown = reissue::prepare(&env, "", false).await.expect("prepared");
    assert_eq!(stage.world.sent(social::T_SHARE), shares, "no share of the new key");
    assert_eq!(stage.world.sent(social::T_REVOKE), revokes, "no revoke of the old ones");
    assert_eq!((recorded(&stage), recorded_hash(&stage)), (generation, hash), "vcloud names the key in force");
    for t in &stage.trustees {
        assert_eq!(kept(t, &stage.owner.me()).await.0, generation, "their share of the key in force");
    }
    // The set in place is kept as ever while the words wait.
    let pings = stage.world.sent(social::T_PING);
    let status = stage.social.check(true).await.expect("the round");
    assert!(!status.stale);
    assert_eq!(stage.world.sent(social::T_PING), pings + 3);

    let confirmed = reissue::confirm(&env, &shown.token, None).await.expect("confirmed");
    assert_eq!(stage.world.sent(social::T_SHARE), shares + 3, "the new key dealt");
    assert_eq!(recorded(&stage), confirmed.generation);
    let rk = RecoveryKey::from_words(&shown.words).expect("rk");
    assert_eq!(recorded_hash(&stage), Some(social::set_hash_of(&rk)), "vcloud names the new key");
    for t in &stage.trustees {
        assert_eq!(kept(t, &stage.owner.me()).await.0, confirmed.generation);
    }
}

/// The devices of `who` are back: the notes the relay held for them come.
fn back(world: &World, who: &str) {
    let mut r = guard(&world.relay);
    r.away.remove(who);
    let (theirs, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut r.held).into_iter().partition(|(to, _)| to == who);
    r.held = rest;
    if let Some(inboxes) = r.inboxes.get_mut(who) {
        for (_, note) in theirs {
            inboxes.retain(|tx| tx.try_send(note.clone()).is_ok());
        }
    }
}

/// Row 134, M1 (b), through the real `Social`: the person confirmed the
/// new words while two of the three trusted people were away, so the acks
/// did not come in time. The confirmation is not taken back — no revoke,
/// no deal of the old key — and when the people are back and read what
/// the relay kept, the pass ends it: nothing is dealt or sent anew (the
/// generation the confirmation dealt is the one in force), and vcloud
/// names the new key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confirmation_that_waited_for_the_people_is_ended_by_the_pass_without_a_new_deal() {
    let stage = stage().await;
    let pq = escrow::testing::FakePq::default();
    let device = Issuing::new().await;
    let social = stage.social.clone().with(stage.world.clock(), Duration::from_millis(300));
    let env = device.env(&stage, &pq, &social);
    let shown = reissue::prepare(&env, "", false).await.expect("prepared");

    for t in &stage.trustees[..2] {
        stage.world.away(&t.me());
    }
    let revokes = stage.world.sent(social::T_REVOKE);
    let e = reissue::confirm(&env, &shown.token, None).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::SHARES_NOT_ACKED));
    let pending = reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").expect("under way");
    assert!(pending.confirmed(), "the person's word is kept");
    assert_eq!(stage.world.sent(social::T_REVOKE), revokes, "nothing is taken back");
    let dealt = pending.generation;
    let shares = stage.world.sent(social::T_SHARE);

    for t in &stage.trustees[..2] {
        back(&stage.world, &t.me());
    }
    // The pass waits for the acks as long as it takes them to come: the
    // short patience above is only for the people who are away.
    let patient = stage.social.clone().with(stage.world.clock(), Duration::from_secs(60));
    let env = device.env(&stage, &pq, &patient);
    assert!(reissue::resume(&env).await.expect("the pass ends it"));
    assert_eq!(stage.world.sent(social::T_SHARE), shares, "no share goes twice");
    assert!(reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").is_none());
    let rk = RecoveryKey::from_words(&shown.words).expect("rk");
    assert_eq!(escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk"), Some(rk.clone()), "the words confirmed are in force");
    assert_eq!(escrow::load_generation(stage.owner.boxed.as_ref()).await.expect("generation"), dealt, "no new deal");
    assert_eq!(recorded(&stage), dealt);
    assert_eq!(recorded_hash(&stage), Some(social::set_hash_of(&rk)));
    for t in &stage.trustees {
        let me = stage.owner.me();
        until_async("the share of the new key", || async { kept(t, &me).await.0 == dealt }).await;
    }
}

/// The same when the notes were lost for good (a relay keeps them for
/// days, the people were away for longer): a pass sends nothing more at
/// first, and six hours after the shares went they go again, the bytes
/// dealt, to those who did not ack — then the confirmation ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confirmation_whose_shares_were_lost_sends_them_again_after_six_hours() {
    let stage = stage().await;
    let pq = escrow::testing::FakePq::default();
    let device = Issuing::new().await;
    let social = stage.social.clone().with(stage.world.clock(), Duration::from_millis(300));
    let env = device.env(&stage, &pq, &social);
    let shown = reissue::prepare(&env, "", false).await.expect("prepared");

    let lost: Vec<_> = stage.trustees[..2]
        .iter()
        .map(|t| (t.me(), guard(&stage.world.relay).inboxes.remove(&t.me()).expect("an inbox")))
        .collect();
    let e = reissue::confirm(&env, &shown.token, None).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::SHARES_NOT_ACKED));
    let dealt = reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").expect("under way").generation;
    for (who, inbox) in lost {
        guard(&stage.world.relay).inboxes.insert(who, inbox);
    }
    let shares = stage.world.sent(social::T_SHARE);
    let e = reissue::resume(&env).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::SHARES_NOT_ACKED));
    assert_eq!(stage.world.sent(social::T_SHARE), shares, "not within six hours");

    stage.world.later(social::CHASE_AFTER_SECS);
    let patient = stage.social.clone().with(stage.world.clock(), Duration::from_secs(60));
    let env = device.env(&stage, &pq, &patient);
    assert!(reissue::resume(&env).await.expect("the pass ends it"));
    assert_eq!(stage.world.sent(social::T_SHARE), shares + 2, "to the two who did not ack");
    assert_eq!(escrow::load_generation(stage.owner.boxed.as_ref()).await.expect("generation"), dealt, "no new deal");
    assert_eq!(recorded(&stage), dealt);
}

/// Round 5 of the review of row 134, M1: the people may never answer —
/// fewer than k of them are left —, and a confirmation that waits for
/// their acks would wait for good. Nothing of the key in force is
/// touched meanwhile. The way on that needs none of them: the trusted
/// people are turned off (a confirmation under way does not refuse it),
/// and the next pass puts the words in force without shares.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confirmation_the_people_never_answer_ends_once_they_are_turned_off() {
    let stage = stage().await;
    let pq = escrow::testing::FakePq::default();
    let device = Issuing::new().await;
    let social = stage.social.clone().with(stage.world.clock(), Duration::from_millis(300));
    let env = device.env(&stage, &pq, &social);
    let in_force = escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk").expect("the key in force");
    let shown = reissue::prepare(&env, "", false).await.expect("prepared");
    for t in &stage.trustees[..2] {
        stage.world.away(&t.me());
    }
    let e = reissue::confirm(&env, &shown.token, None).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::SHARES_NOT_ACKED));
    let e = reissue::resume(&env).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::SHARES_NOT_ACKED), "pass after pass");
    let pending = reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").expect("under way");
    assert!(pending.confirmed() && !pending.replaces() && pending.stuck_since.is_some());
    assert_eq!(escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk"), Some(in_force), "the old words are in force");

    social.disable().await.expect("the trusted people are turned off");
    assert!(reissue::resume(&env).await.expect("the pass ends it"));
    assert!(reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").is_none());
    let rk = RecoveryKey::from_words(&shown.words).expect("rk");
    assert_eq!(escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk"), Some(rk), "the words confirmed are in force");
}

/// Round 6 of the review of row 134: the same for words issued anew
/// («Issue anew», whatever stands for the account — here the escrow of
/// the words of another device). While the people do not answer nothing
/// is replaced — that escrow stands, the words of this device are in
/// force —; once the trusted people are turned off, the next pass makes
/// the replace and puts the new words in force without shares: one set
/// of words is left in the storage.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn words_issued_anew_the_people_never_answer_end_once_they_are_turned_off() {
    let stage = stage().await;
    let pq = escrow::testing::FakePq::default();
    let device = Issuing::new().await;
    let social = stage.social.clone().with(stage.world.clock(), Duration::from_millis(300));
    let env = device.env(&stage, &pq, &social);
    let in_force = escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk").expect("the key in force");
    let other = "ab".repeat(32);
    escrow::EscrowStore::put(&device.store, &other, &[1; 300]).await.expect("the escrow of another device");
    let shown = reissue::prepare_anyway(&env, "", false).await.expect("issued anew");
    for t in &stage.trustees[..2] {
        stage.world.away(&t.me());
    }
    let e = reissue::confirm(&env, &shown.token, None).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::SHARES_NOT_ACKED));
    let e = reissue::resume(&env).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::SHARES_NOT_ACKED), "pass after pass");
    let pending = reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").expect("under way");
    assert!(pending.confirmed() && pending.anyway && !pending.replaces() && pending.stuck_since.is_some());
    assert_eq!(escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk"), Some(in_force), "the old words are in force");
    let stands = escrow::EscrowStore::head(&device.store, &other).await.expect("head").is_some();
    assert!(stands, "and nothing of another set is replaced");

    social.disable().await.expect("the trusted people are turned off");
    assert!(reissue::resume(&env).await.expect("the pass ends it"));
    assert!(reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").is_none());
    let rk = RecoveryKey::from_words(&shown.words).expect("rk");
    assert!(escrow::EscrowStore::get(&device.store, &rk.escrow_auth().expect("auth")).await.is_ok());
    let stands = escrow::EscrowStore::head(&device.store, &other).await.expect("head").is_some();
    assert!(!stands, "the replace was made: one set of words");
    assert_eq!(escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk"), Some(rk), "the words confirmed are in force");
}

/// The app of an owner, for the commands: its data file, lock and box,
/// the seams of the messenger, vstore and vcloud. The first words are in
/// force (`first` is their token) and three trusted people acked their
/// shares.
struct OwnerApp {
    world: World,
    _fake: Fake,
    trustees: Vec<Arc<Device>>,
    app: tauri::App<tauri::test::MockRuntime>,
    pool: sqlx::Pool<sqlx::Sqlite>,
    signer: Arc<dyn veydan_shell::seams::Signer>,
    vstore: Arc<escrow::testing::FakeVstore>,
    store: escrow::HttpEscrowStore,
    first: String,
    _dir: tempfile::TempDir,
}

impl OwnerApp {
    const PIN: &'static str = "4821";

    async fn new() -> Self {
        use tauri::Manager;
        let world = World::new();
        let fake = Fake::start(2).await;
        fake.add_account();
        fake.require_config();
        let api: Arc<dyn CloudApi> = Arc::new(fake.client());
        let owner = Device::new(&world, Some([0x3f; 32]), "Owner");
        let trustees: Vec<Arc<Device>> = [([0x11; 32], "Ann"), ([0x22; 32], "Ben"), ([0x33; 32], "Cid")]
            .into_iter()
            .map(|(nsec, name)| Device::new(&world, Some(nsec), name))
            .collect();
        for t in &trustees {
            world.befriend(&owner.me(), &t.me());
            serve_trustee(t.clone()).await;
        }
        let dir = tempfile::tempdir().expect("dir");
        let lock_schema = veydan_core::Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let pool = veydan_core::db::open(&dir.path().join(veydan_core::db::DB_FILE), &[veydan_core::SCHEMA, lock_schema])
            .await
            .expect("db");
        let lock = veydan_lock::Lock::new(pool.clone());
        lock.open_default().await.expect("open");
        lock.set(Some(Self::PIN.into()), None, Some("pin".into()), None).await.expect("set");
        veydan_sync_host::config::save_binding(
            &pool,
            &veydan_sync_host::config::VaultBinding {
                vault_id: "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c".into(),
                vmk_b64: B64.encode([0x77; 32]),
            },
        )
        .await
        .expect("binding");
        let signer = escrow::testing::signer([0x3f; 32]);
        let vstore = Arc::new(escrow::testing::FakeVstore::default());
        *vstore.identity.lock().expect("identity") = Some(signer.pubkey().await.expect("pubkey"));
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        handle.manage(lock);
        handle.manage(crate::recovery::Lane::default());
        handle.manage(veydan_core::Core::new(pool.clone(), dir.path().to_owned(), veydan_core::Directory::default()));
        veydan_shell::provide::<dyn veydan_shell::seams::Signer, _, _>(&handle, signer.clone());
        veydan_shell::provide::<dyn veydan_shell::seams::VaultHosts, _, _>(&handle, vstore.clone() as Arc<dyn veydan_shell::seams::VaultHosts>);
        veydan_shell::provide::<dyn PeerNotes, _, _>(&handle, owner.clone() as Arc<dyn PeerNotes>);
        veydan_shell::provide::<dyn Contacts, _, _>(&handle, owner.clone() as Arc<dyn Contacts>);
        veydan_shell::provide::<dyn CloudApi, _, _>(&handle, api.clone());
        social::listen(handle.clone());

        let first = crate::recovery::cloud_recovery_key_show_once(Some(Self::PIN.into()), None, None, None, handle.clone())
            .await
            .expect("shown");
        crate::recovery::cloud_recovery_key_confirm(first.token.clone(), None, handle.clone()).await.expect("confirmed");
        let people = owner.approved().await.expect("approved");
        social::cloud_trustees_setup(2, people, handle.clone()).await.expect("the people are set up");
        let h = handle.clone();
        until_async("every trusted person acked", || async {
            social::cloud_trustees_status(h.clone()).await.map(|s| s.acked).unwrap_or(0) == 3
        })
        .await;
        let store = escrow::HttpEscrowStore::new(vstore.clone(), signer.clone());
        Self { world, _fake: fake, trustees, app, pool, signer, vstore, store, first: first.token, _dir: dir }
    }

    fn handle(&self) -> tauri::AppHandle<tauri::test::MockRuntime> {
        self.app.handle().clone()
    }

    /// What vstore holds of the account.
    fn stored(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.vstore.objects.lock().expect("objects").keys().cloned().collect();
        keys.sort();
        keys
    }

    /// Two of the three trusted people stop answering.
    fn people_away(&self) {
        for t in &self.trustees[..2] {
            self.world.away(&t.me());
        }
    }

    /// The person's «Done» for the words of `token`, as the command makes
    /// it, but without its wait for the acks of the trusted people (a
    /// minute and a half): the code it ended with.
    async fn confirm_impatient(&self, token: &str) -> Option<String> {
        use tauri::Manager;
        let handle = self.handle();
        let lock = handle.state::<veydan_lock::Lock>();
        let boxed = veydan_shell::seams::lock_box(&handle, escrow::BOX);
        let shares = social::social_of(&handle).await.expect("social").impatient();
        let env = reissue::Env {
            sources: escrow::Sources { lock: lock.inner(), db: &self.pool, signer: self.signer.as_ref(), pq: None, api: None, notes: None },
            store: &self.store,
            boxed: boxed.as_ref(),
            shares: &shares,
        };
        reissue::confirm(&env, token, None).await.err().map(|e| e.code)
    }
}

/// Round 7 of the review of row 134, m2, through the commands of the app.
/// The account holds two escrows — the one in force of this device and
/// one of another device —, so words issued anew find no room: their
/// escrow never stood. The person confirms them and the trusted people
/// do not answer; the status says since when. «Turn off» of the trusted
/// people (`cloud_trustees_disable`) then carries the confirmation on at
/// once, in the background, not at the next hourly pass: the shares are
/// no longer waited for, and — the escrow of these words never having
/// stood — the pass replaces nothing and asks for the person's word
/// again (`reissue_confirm_again`); the count of the people is
/// forgotten. That word puts the words in force as the account's only
/// set.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_the_people_off_carries_the_confirmed_words_on_at_once() {
    use crate::recovery::{cloud_recovery_key_confirm, cloud_recovery_key_reissue, cloud_recovery_status};
    let owner = OwnerApp::new().await;
    let handle = owner.handle();
    // The escrow of another device beside the one in force.
    let other = "ab".repeat(32);
    escrow::EscrowStore::put(&owner.store, &other, &[1; 300]).await.expect("the escrow of another device");
    let mut two = vec![owner.first.clone(), other.clone()];
    two.sort();
    assert_eq!(owner.stored(), two);

    // Issued anew: no room, nothing written. Confirmed: the people do
    // not answer.
    let anew = cloud_recovery_key_reissue(Some(OwnerApp::PIN.into()), Some(true), None, None, handle.clone()).await.expect("issued anew");
    assert_eq!(owner.stored(), two, "nothing is written before the person's word");
    owner.people_away();
    assert_eq!(owner.confirm_impatient(&anew.token).await.as_deref(), Some(social::words::SHARES_NOT_ACKED));
    let status = cloud_recovery_status(handle.clone()).await.expect("status");
    assert!(status.words_confirmed && !status.words_final);
    assert_eq!(status.words_confirmed_stuck.as_deref(), Some(social::words::SHARES_NOT_ACKED));
    assert!(status.words_confirmed_people_since.is_some() && status.words_confirmed_people_last.is_some());
    assert_eq!(owner.stored(), two, "nothing is replaced while the people are waited for");

    // «Turn off»: the confirmation is carried on now.
    social::cloud_trustees_disable(handle.clone()).await.expect("the trusted people are turned off");
    let h = handle.clone();
    until_async("the pass after the turn-off", || async {
        let stuck = cloud_recovery_status(h.clone()).await.ok().and_then(|s| s.words_confirmed_stuck);
        stuck.as_deref() == Some(escrow::words::REISSUE_CONFIRM_AGAIN)
    })
    .await;
    let status = cloud_recovery_status(handle.clone()).await.expect("status");
    assert!(status.words_confirmed && !status.words_final, "the person's word is asked, and a cancel still loses nothing");
    assert_eq!((status.words_confirmed_people_since, status.words_confirmed_people_last), (None, None));
    assert_eq!(owner.stored(), two, "a pass replaces nothing for an escrow that never stood");

    // The person's word again: the account's only set.
    cloud_recovery_key_confirm(anew.token.clone(), None, handle.clone()).await.expect("confirmed again");
    let status = cloud_recovery_status(handle.clone()).await.expect("status");
    assert!(status.issued && !status.words_confirmed && !status.words_prepared);
    let h = handle.clone();
    let only = vec![anew.token.clone()];
    until_async("the escrow of the old words is retired", || async {
        let _ = crate::recovery::settle(&h).await;
        owner.stored() == only
    })
    .await;
    owner.pool.close().await;
}

/// Round 8 of the review of row 134, m1, through the commands of the app.
/// The row of the screen may be older than the box: the person confirmed
/// new words, the trusted people did not answer, they were turned off —
/// and while the row still says «confirmed, the people do not answer»
/// the pass in the background puts the words in force. «Show words» of
/// that row names the words it means (`again`, their token of the
/// status). While they wait, those very words come back. Once they are
/// in force — or for a token of other words — the answer is
/// `reissue_not_prepared`: no other words are made in their place and
/// shown as the same ones, and the status the screen reads then says the
/// words are in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn words_shown_again_are_those_very_words_or_none() {
    use crate::recovery::{cloud_recovery_key_reissue, cloud_recovery_status};
    use tauri::Manager;
    let owner = OwnerApp::new().await;
    let handle = owner.handle();
    let pin = || Some(OwnerApp::PIN.to_string());
    let shown = cloud_recovery_key_reissue(pin(), None, None, None, handle.clone()).await.expect("new words");
    owner.people_away();
    assert_eq!(owner.confirm_impatient(&shown.token).await.as_deref(), Some(social::words::SHARES_NOT_ACKED));
    let stale = cloud_recovery_status(handle.clone()).await.expect("status");
    assert!(stale.words_confirmed);
    assert_eq!(stale.words_token.as_deref(), Some(shown.token.as_str()), "the row knows which words it offers");

    // While they wait: the same words, and none for another token.
    let again = cloud_recovery_key_reissue(pin(), None, None, stale.words_token.clone(), handle.clone()).await.expect("again");
    assert_eq!((again.words.as_str(), again.token.as_str()), (shown.words.as_str(), shown.token.as_str()));
    let other = cloud_recovery_key_reissue(pin(), None, None, Some("ab".repeat(32)), handle.clone()).await.err().map(|e| e.code);
    assert_eq!(other.as_deref(), Some(escrow::words::REISSUE_NOT_PREPARED));
    assert_eq!(cloud_recovery_status(handle.clone()).await.expect("status").words_token, stale.words_token, "they still wait");

    // The people are turned off, and the pass puts the words in force.
    social::cloud_trustees_disable(handle.clone()).await.expect("the trusted people are turned off");
    let h = handle.clone();
    until_async("the pass put the words in force", || async {
        cloud_recovery_status(h.clone()).await.is_ok_and(|s| s.issued && !s.words_prepared)
    })
    .await;
    let stored = owner.stored();
    assert!(stored.contains(&shown.token));

    // «Show words» of the row that is behind: nothing is made.
    for call in ["reissue", "show_once"] {
        let refused = if call == "reissue" {
            cloud_recovery_key_reissue(pin(), None, None, stale.words_token.clone(), handle.clone()).await
        } else {
            crate::recovery::cloud_recovery_key_show_once(pin(), None, None, stale.words_token.clone(), handle.clone()).await
        };
        assert_eq!(refused.err().map(|e| e.code).as_deref(), Some(escrow::words::REISSUE_NOT_PREPARED), "{call}");
    }
    let status = cloud_recovery_status(handle.clone()).await.expect("status");
    assert!(status.issued && !status.words_prepared && !status.words_confirmed && status.words_token.is_none());
    let boxed = veydan_shell::seams::lock_box(&handle, escrow::BOX);
    assert!(reissue::load_pending(boxed.as_ref()).await.expect("pending").is_none(), "no other words were prepared");
    let rk = RecoveryKey::from_words(&shown.words).expect("rk");
    assert_eq!(escrow::load_rk(boxed.as_ref()).await.expect("rk"), Some(rk), "the words confirmed are in force");
    assert!(handle.state::<veydan_lock::Lock>().recovery_check(&shown.words).await.is_ok(), "and the lock is under them");
    assert!(owner.stored().iter().all(|id| stored.contains(id)), "no escrow of other words was written");
    owner.pool.close().await;
}

/// Row 134, M1 (a): words that only wait for the person's word — the card
/// was left — never stand in the way of a setup of the trusted people.
/// The setup gives them up: the set is made of the key in force, the old
/// words stay what they were, and a confirmation that still names the
/// words given up puts nothing in force. A reissue the person confirmed
/// is not given up: the setup waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_setup_of_the_people_gives_up_words_that_only_wait() {
    let stage = stage().await;
    let pq = escrow::testing::FakePq::default();
    let device = Issuing::new().await;
    let env = device.env(&stage, &pq, &stage.social);
    let in_force = escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk").expect("the key in force");

    let shown = reissue::prepare(&env, "", false).await.expect("prepared");
    stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("the set is made");
    assert!(reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").is_none(), "the words are given up");
    assert_eq!(escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk"), Some(in_force.clone()));
    assert_eq!(recorded_hash(&stage), Some(social::set_hash_of(&in_force)), "the set is of the key in force");
    let gone = reissue::confirm(&env, &shown.token, None).await.err().map(|e| e.code);
    assert_eq!(gone.as_deref(), Some(escrow::words::REISSUE_NOT_PREPARED));
    // Their escrow goes with the next pass.
    assert_eq!(reissue::retire(&env).await.expect("the pass"), 0);
    let rk = RecoveryKey::from_words(&shown.words).expect("rk");
    assert!(escrow::EscrowStore::get(&device.store, &rk.escrow_auth().expect("auth")).await.is_err());

    // Words the person confirmed are not given up by a setup.
    let next = reissue::prepare(&env, "", false).await.expect("prepared");
    let mut pending = reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").expect("waits");
    pending.stage = reissue::Stage::Confirming;
    veydan_shell::seams::LockBox::put(stage.owner.boxed.as_ref(), reissue::KEY_PENDING, &serde_json::to_vec(&pending).expect("json")).await.expect("put");
    let e = stage.social.setup(2, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(escrow::words::REISSUE_PENDING));
    reissue::confirm(&env, &next.token, None).await.expect("confirmed");
}

/// Round 3 of the review, M2: a setup of the people that fails before its
/// write — vcloud does not answer, someone has no key record on an account
/// with the protection (variant A), the key is one whose escrow carried the
/// secret (D25) — gives up nothing: the words that wait still wait, and
/// their confirmation puts them in force. Only a setup that reaches its
/// write gives them up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_setup_that_fails_before_its_write_leaves_the_words_that_wait() {
    let stage = stage().await;
    let pq = escrow::testing::FakePq::default();
    let device = Issuing::new().await;
    let env = device.env(&stage, &pq, &stage.social);
    let shown = reissue::prepare(&env, "", false).await.expect("prepared");
    let waits = || async {
        reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").is_some_and(|p| p.waits() && p.address == shown.token)
    };

    stage.fake.go_down();
    assert!(stage.social.setup(2, stage.people.clone(), &stage.people).await.is_err(), "vcloud is away");
    assert!(waits().await, "a setup that asked nothing of anybody gave nothing up");
    stage.fake.come_back();

    let address = escrow::address_of_key(&stage.rk).expect("address");
    let marks = stage.owner.boxed.get(escrow::KEY_SHARES).await.expect("marks");
    escrow::mark_carried(stage.owner.boxed.as_ref(), &address).await.expect("carried");
    let e = stage.social.setup(3, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::TRUSTEE_NEEDS_UPDATE));
    assert!(waits().await, "a setup refused for people without a key record gave nothing up");
    // A messenger that cannot tell the wrap: D25 itself refuses.
    stage.owner.make_old();
    let e = stage.social.setup(3, stage.people.clone(), &stage.people).await.err().map(|e| e.code);
    stage.owner.make_new();
    assert_eq!(e.as_deref(), Some(escrow::words::REISSUE_FIRST));
    assert!(waits().await, "a setup refused for its key gave nothing up");
    match marks {
        Some(marks) => stage.owner.boxed.put(escrow::KEY_SHARES, &marks).await.expect("marks"),
        None => stage.owner.boxed.delete(escrow::KEY_SHARES).await.expect("marks"),
    }

    reissue::confirm(&env, &shown.token, None).await.expect("the words that waited are confirmed");
    let rk = RecoveryKey::from_words(&shown.words).expect("rk");
    assert_eq!(escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk"), Some(rk));
}

/// Round 3 of the review, m6: the pass of the start and of every hour
/// holds the lane of the commands, so it waits for no ack
/// ([`Social::impatient`]): it sends what is owed, counts the acks that
/// came and leaves the rest to the next pass, which ends the confirmation
/// once the people answered. The person's own command waits as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pass_waits_for_no_ack() {
    let stage = stage().await;
    let pq = escrow::testing::FakePq::default();
    let device = Issuing::new().await;
    // The patience of a command, longer than any test may run.
    let command = stage.social.clone().with(stage.world.clock(), Duration::from_secs(24 * 3600));
    let pass = command.clone().impatient();
    let env = device.env(&stage, &pq, &pass);
    let shown = reissue::prepare(&env, "", false).await.expect("prepared");
    for t in &stage.trustees[..2] {
        stage.world.away(&t.me());
    }
    // The person's word, as `confirm` writes it before anything is made.
    let mut pending = reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").expect("waits");
    pending.stage = reissue::Stage::Confirming;
    veydan_shell::seams::LockBox::put(stage.owner.boxed.as_ref(), reissue::KEY_PENDING, &serde_json::to_vec(&pending).expect("json")).await.expect("put");

    // It comes back although two of the three never answer (the bound is
    // only there so that a pass that waits fails instead of hanging).
    let e = tokio::time::timeout(Duration::from_secs(120), reissue::resume(&env))
        .await
        .expect("the pass waits for no ack")
        .err()
        .map(|e| e.code);
    assert_eq!(e.as_deref(), Some(social::words::SHARES_NOT_ACKED));
    let shares = stage.world.sent(social::T_SHARE);
    let pending = reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").expect("under way");
    assert!(pending.confirmed());
    assert_eq!(pending.stuck.as_deref(), Some(social::words::SHARES_NOT_ACKED));

    for t in &stage.trustees[..2] {
        back(&stage.world, &t.me());
    }
    until_async("a later pass ends it", || async { reissue::resume(&env).await.is_ok() }).await;
    assert!(reissue::load_pending(stage.owner.boxed.as_ref()).await.expect("pending").is_none());
    assert_eq!(stage.world.sent(social::T_SHARE), shares, "no share goes twice");
    let rk = RecoveryKey::from_words(&shown.words).expect("rk");
    assert_eq!(escrow::load_rk(stage.owner.boxed.as_ref()).await.expect("rk"), Some(rk));
}

/// Round 3 of the review, B2 (3), by vcloud's record: another device dealt
/// the trusted people anew above this one's set (the pass marked it stale
/// as superseded), and the escrow of this device's words is gone. It is
/// not written again — although the storage holds no other escrow, so
/// that even a storage that knows no word of a `PUT` is left alone — and
/// the device knows its words were replaced.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_whose_people_were_dealt_anew_elsewhere_does_not_write_its_vanished_escrow_again() {
    let stage = stage().await;
    let device = Issuing::new().await;
    let pq = escrow::testing::FakePq::default();
    let env = device.env(&stage, &pq, &stage.social);
    crate::overwritten::refresh(&env.sources, env.store, env.boxed, true).await.expect("the escrow of the words in force");
    let auth = stage.rk.escrow_auth().expect("auth");
    env.store.get(&auth).await.expect("it stands");
    assert!(!escrow::replaced_elsewhere(env.boxed).await.expect("state"));

    let mut set = serde_json::to_value(the_set(&stage).await).expect("json");
    set["stale"] = Value::Bool(true);
    set["stale_reason"] = serde_json::to_value(social::StaleReason::Superseded).expect("json");
    stage.owner.boxed.put(social::KEY_TRUSTEES, &serde_json::to_vec(&set).expect("json")).await.expect("kept");
    env.store.delete(&auth.escrow_address()).await.expect("deleted by the device that reissued");

    assert!(!crate::overwritten::check(&env.sources, env.store, env.boxed).await.expect("the look"), "nothing is written");
    assert!(env.store.get(&auth).await.is_err());
    assert!(escrow::replaced_elsewhere(env.boxed).await.expect("state"));
}

// ── The statement of the set (row 122 of the plan, cloud-recovery.md §8.5) ──

/// What a trusted person who turned against the owner can make: shares
/// under the very header of the set in force — its generation, commit, `k`
/// and `n`, read from their own share — with every index and bytes of
/// their own.
async fn forged_in_the_set(stage: &Stage) -> Vec<veydan_recovery::shamir::Share> {
    let cid = &stage.trustees[2];
    let (_, own) = trustee::share_of(cid.shares.as_ref(), &stage.owner.me()).await.expect("box").expect("a share");
    (1..=own.n)
        .map(|index| {
            let mut bytes = *own.to_bytes();
            bytes[39] = index;
            for (at, b) in bytes[40..56].iter_mut().enumerate() {
                *b = 0xa5 ^ index ^ at as u8;
            }
            veydan_recovery::shamir::Share::from_bytes(&bytes).expect("a share")
        })
        .collect()
}

/// The forged shares of [`forged_in_the_set`] reach the request, each from
/// a key made for it, and are heard to the end.
async fn forge_in_the_set(stage: &Stage) -> usize {
    let forged = forged_in_the_set(stage).await;
    for (i, share) in forged.iter().enumerate() {
        answer_with(stage, share, &format!("{:064x}", 0x2000 + i), true).await;
    }
    drained(stage).await;
    forged.len()
}

/// The statement vcloud keeps, as the app reads it.
fn kept_statement(stage: &Stage) -> crate::statement::SetStatement {
    serde_json::from_value(stage.fake.statement().expect("a statement is kept")).expect("a statement")
}

/// Row 122: `n` forged shares under the header of the set, from new keys,
/// came before the honest ones and filled the group of the set — every
/// honest answer after them was refused and no recovery ended. With the
/// statement of the account the shares it lists are a group of their own:
/// the forged ones never sit with them, a listed share sent again from
/// other keys takes no place either, and the key comes together.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forged_shares_under_the_header_of_the_set_never_keep_the_real_ones_out() {
    let stage = stage().await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let view = requester.start(&stage.owner.me()).await.expect("request");
    assert!(view.stated, "the statement of the account is in hand");
    let forged = forge_in_the_set(&stage).await;
    assert_eq!(forged, 3);
    // The one who forges holds a share of the set too: sent from three
    // keys more, it is one share.
    let cid = &stage.trustees[2];
    let (_, own) = trustee::share_of(cid.shares.as_ref(), &stage.owner.me()).await.expect("box").expect("a share");
    for i in 0..3 {
        answer_with(&stage, &own, &format!("{:064x}", 0x3000 + i), true).await;
    }
    drained(&stage).await;
    let view = requester.poll();
    // The forged ones are of the commit whose hash vcloud keeps: counted
    // of the set as before the statement, and kept apart from the listed.
    assert_eq!(view.other_sets, 0);
    assert_eq!(view.phase, RequestPhase::Waiting);
    assert_eq!(view.confirmed.len(), 1, "one place for the one listed share, whoever sent it");

    // One honest answer beside that share is the key (2 of 3); the second
    // honest person finds it together already.
    confirm_by(&stage, &stage.trustees[..2]).await;
    let words = stage.rk.words().to_string();
    until("the real key is a candidate", || requester.holds_candidate(&words)).await;
    let recorder = Recorder::of(&stage);
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
    assert_eq!(*guard(&recorder.4), 1, "the set of the owner is the first key tried");
}

/// The same from the locked screen of the owner's device.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forged_shares_under_the_header_of_the_set_never_keep_a_lock_closed() {
    let stage = stage().await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let lock = LockedDevice::new(Some(stage.owner.me()), stage.rk.words().to_string());
    let view = requester.start_for_lock(&stage.owner.me(), &lock).await.expect("request");
    assert!(view.stated && view.for_lock);
    forge_in_the_set(&stage).await;
    two_confirm(&stage, &requester).await;
    let unlocked = requester.unlock(pin("4821"), &lock).await.expect("unlocked");
    assert_eq!(unlocked.words, stage.rk.words().to_string());
    assert_eq!(guard(&lock.opened).len(), 1, "the lock was asked once, with the key of the owner");
}

/// A set without a statement — dealt by a build before it, or on a vcloud
/// that keeps none or withholds it — is asked for as before: the hash is a
/// preference, the honest answers come together, and the forged shares of
/// row 122 still fill the group of the set when they come first. That is
/// what the statement is for; without it nothing is worse than it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_without_a_statement_is_asked_for_as_before() {
    let stage = stage().await;
    stage.fake.set_statement(None);
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let view = requester.start(&stage.owner.me()).await.expect("request");
    assert!(!view.stated);
    confirm_by(&stage, &stage.trustees[..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    assert_eq!(requester.poll().other_sets, 0, "the hash of the set is the server's, as before");
    let recovered = requester.finish(pin("4821"), Vault::Join, &Recorder::of(&stage)).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());

    // The forged shares first: the group of the set is full of them.
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    requester.start(&stage.owner.me()).await.expect("request");
    forge_in_the_set(&stage).await;
    confirm_by(&stage, &stage.trustees[..2]).await;
    drained(&stage).await;
    let view = requester.poll();
    assert_eq!(view.phase, RequestPhase::Waiting, "as before the statement");
    let honest: Vec<String> = stage.trustees[..2].iter().map(|t| t.me()).collect();
    assert!(view.confirmed.iter().all(|c| !honest.contains(&c.npub)), "the honest answers found no place");
}

/// The server is not trusted with the statement: one it changed (a
/// fingerprint of a forged share put among the listed), one it signed with
/// a key of its own, and one of another account are not believed — the
/// request goes on as without a statement, the server's list accepted
/// nowhere, and the honest answers restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_the_server_changed_or_signed_itself_is_not_believed() {
    use sha2::{Digest, Sha256};
    let stage = stage().await;
    let honest = kept_statement(&stage);
    let forged = forged_in_the_set(&stage).await;
    let mut stated: crate::statement::Stated = serde_json::from_str(&honest.set).expect("json");
    stated.shares[0] = hex(&crate::statement::fingerprint(&forged[0]));
    let text = stated.text().expect("text");

    // The text changed under the owner's signature.
    let mut changed = honest.clone();
    changed.set = text.clone();
    // The changed text signed anew by a key the server made, naming the owner.
    let server = TempKey::generate().expect("a key");
    let payload: [u8; 32] = Sha256::digest(text.as_bytes()).into();
    let event = crate::nip98::event_by(&server, crate::statement::SET_METHOD, crate::statement::SET_URL, Some(payload), NOW)
        .expect("event");
    let resigned = crate::statement::SetStatement { set: text.clone(), event: event.clone() };
    // The same with the server's key as the account of the text too.
    stated.npub = event.pubkey.clone();
    let text = stated.text().expect("text");
    let payload: [u8; 32] = Sha256::digest(text.as_bytes()).into();
    let event = crate::nip98::event_by(&server, crate::statement::SET_METHOD, crate::statement::SET_URL, Some(payload), NOW)
        .expect("event");
    let of_the_server = crate::statement::SetStatement { set: text, event };

    let as_json = |statement: &crate::statement::SetStatement| serde_json::to_value(statement).expect("json");
    // Not the form of a statement at all: the answer is read all the same.
    let mut eventless = as_json(&honest);
    eventless["event"] = serde_json::json!("an event");
    for (what, statement) in [
        ("changed", as_json(&changed)),
        ("signed anew", as_json(&resigned)),
        ("of the server", as_json(&of_the_server)),
        ("no event", eventless),
        ("a word", serde_json::json!("statement")),
    ] {
        stage.fake.set_statement(Some(statement));
        let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
        let view = requester.start(&stage.owner.me()).await.expect("request");
        assert!(!view.stated, "{what}: not the account's");
        // The share the server listed is no share of the owner's set: with
        // the two honest ones it makes no key they do not make themselves.
        answer_with(&stage, &forged[0], &format!("{:064x}", 0x2000), true).await;
        drained(&stage).await;
        two_confirm(&stage, &requester).await;
        let recorder = Recorder::of(&stage);
        let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
        assert_eq!(recovered.words, stage.rk.words().to_string(), "{what}");
        assert_eq!(guard(&recorder.0).as_slice(), [stage.rk.words().to_string()], "{what}");
    }
}

/// The owner's device signs the statement of every deal with the account
/// and vcloud keeps it with the config; a deal anew replaces it — the new
/// one lists the shares of the new deal and none of the deal before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deal_anew_replaces_the_statement_of_the_set() {
    let stage = stage().await;
    let owner = stage.owner.me();
    let first = kept_statement(&stage);
    let listed = crate::statement::verify(&first, &owner).expect("the account's");
    assert_eq!((listed.generation, listed.k, listed.n), (2, 2, 3));
    assert_eq!(hex(&listed.set_hash), set_hash_of(&stage.rk));
    let mut before = Vec::new();
    for t in &stage.trustees {
        let (_, share) = trustee::share_of(t.shares.as_ref(), &owner).await.expect("box").expect("a share");
        assert!(listed.lists(&share), "what each person holds is listed");
        before.push(share);
    }
    assert!(the_set(&stage).await.stated);

    stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("dealt anew");
    let s = stage.social.clone();
    until_async("every trusted person acked", || async { s.status().await.map(|s| s.acked).unwrap_or(0) == 3 }).await;
    let second = kept_statement(&stage);
    assert_ne!(second, first);
    let listed = crate::statement::verify(&second, &owner).expect("the account's");
    assert_eq!(listed.generation, 3);
    assert!(before.iter().all(|share| !listed.lists(share)), "nothing of the deal before");
    for t in &stage.trustees {
        let (_, share) = trustee::share_of(t.shares.as_ref(), &owner).await.expect("box").expect("a share");
        assert!(listed.lists(&share));
    }
    assert!(the_set(&stage).await.stated);
}

/// Rollback: the server serves the statement of the deal before (it is
/// the account's own, so its signature holds) while the people hold the
/// shares of the deal in force. The statement refuses nothing: the shares
/// it does not list are kept by the rules of before, and the key comes
/// together — a stale statement is no worse than a stale hash, and no
/// worse than a fresh one either: the deal in force is of the same key,
/// so of the commit whose hash vcloud keeps, and its answers are of the
/// set of the owner as they were before the statement. (What it cannot do
/// then is keep forged shares out of the group of the deal in force: the
/// server chose to withhold that.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_of_the_deal_before_never_drops_the_honest_answers() {
    let stage = stage().await;
    let before = stage.fake.statement().expect("a statement");
    stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("dealt anew");
    let s = stage.social.clone();
    until_async("every trusted person acked", || async { s.status().await.map(|s| s.acked).unwrap_or(0) == 3 }).await;
    stage.fake.set_statement(Some(before));

    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let view = requester.start(&stage.owner.me()).await.expect("request");
    assert!(view.stated, "the older statement is the account's too");
    confirm_by(&stage, &stage.trustees[..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    assert_eq!(requester.poll().other_sets, 0, "not listed, and of the set by the hash all the same");
    let recovered = requester.finish(pin("4821"), Vault::Join, &Recorder::of(&stage)).await.expect("restored");
    assert_eq!(recovered.words, stage.rk.words().to_string());
}

/// Review of the branch of row 122, 1: beside a statement that does not
/// list them — the one of the deal before, served by the server or still
/// there while the people are dealt to anew — the answers of the deal in
/// force keep what the hash of the set alone gave them. One honest answer
/// came, then a flood of other keys filled the request: the honest one is
/// not evicted for it (it was, as the oldest group not put together), the
/// second passes the full request, the key comes together and the screen
/// may look at it by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hash_keeps_the_set_in_force_beside_a_statement_of_the_deal_before() {
    let stage = stage().await;
    let before = stage.fake.statement().expect("a statement");
    stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("dealt anew");
    let s = stage.social.clone();
    until_async("every trusted person acked", || async { s.status().await.map(|s| s.acked).unwrap_or(0) == 3 }).await;
    stage.fake.set_statement(Some(before));

    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let view = requester.start(&stage.owner.me()).await.expect("request");
    assert!(view.stated, "the older statement is the account's too");
    let ann = stage.trustees[0].me();
    confirm_by(&stage, &stage.trustees[..1]).await;
    until("the first honest answer is in", || requester.poll().confirmed.iter().any(|c| c.npub == ann)).await;
    flood(&stage, request::MAX_ANSWERS).await;
    drained(&stage).await;
    let view = requester.poll();
    assert!(view.confirmed.iter().any(|c| c.npub == ann), "the flood evicted no answer of the set");
    assert_eq!(view.other_sets, request::MAX_ANSWERS as u32, "the flood alone is of other sets");
    confirm_by(&stage, &stage.trustees[1..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    assert_eq!(requester.poll().other_sets, request::MAX_ANSWERS as u32);
    let (words, looks) = (stage.rk.words().to_string(), AtomicU64::new(0));
    look_counted(&requester, &words, &looks).await.expect("the screen looks at a key of the set by itself");
    assert_eq!(looks.load(Ordering::SeqCst), 1);
    let recovered = requester.finish(pin("4821"), Vault::Join, &Recorder::of(&stage)).await.expect("restored");
    assert_eq!(recovered.words, words);
}

/// The hash of the set a verified statement names is the account's word,
/// signed: it counts as the hash vcloud serves does, when vcloud serves
/// none. A server that hands the statement of the deal before and
/// withholds the hash — the same key dealt anew, so the same commit —
/// left the answers of the deal in force with no standing at all: evicted
/// by a flood, refused by a full request, not looked at by the screen.
/// They are of the set by the statement's own hash, and what passes the
/// limit for it is under the same bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hash_a_statement_names_keeps_the_set_in_force_when_the_server_withholds_its_own() {
    let stage = stage().await;
    let before = stage.fake.statement().expect("a statement");
    stage.social.setup(2, stage.people.clone(), &stage.people).await.expect("dealt anew");
    let s = stage.social.clone();
    until_async("every trusted person acked", || async { s.status().await.map(|s| s.acked).unwrap_or(0) == 3 }).await;
    stage.fake.set_statement(Some(before));
    stage.fake.set_config_hash(None);

    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let view = requester.start(&stage.owner.me()).await.expect("request");
    assert!(view.stated, "the older statement is the account's too");
    let ann = stage.trustees[0].me();
    confirm_by(&stage, &stage.trustees[..1]).await;
    until("the first honest answer is in", || requester.poll().confirmed.iter().any(|c| c.npub == ann)).await;
    flood(&stage, request::MAX_ANSWERS).await;
    drained(&stage).await;
    let view = requester.poll();
    assert!(view.confirmed.iter().any(|c| c.npub == ann), "the flood evicted no answer of the set");
    assert_eq!(view.other_sets, request::MAX_ANSWERS as u32, "the flood alone is of other sets");
    confirm_by(&stage, &stage.trustees[1..2]).await;
    until("the key is together", || requester.poll().phase == RequestPhase::Collected).await;
    let (words, looks) = (stage.rk.words().to_string(), AtomicU64::new(0));
    look_counted(&requester, &words, &looks).await.expect("the screen looks at a key of the set by itself");
    assert_eq!(looks.load(Ordering::SeqCst), 1);
    let recovered = requester.finish(pin("4821"), Vault::Join, &Recorder::of(&stage)).await.expect("restored");
    assert_eq!(recovered.words, words);

    // The bound is the same as for the hash the server serves.
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    assert!(requester.start(&stage.owner.me()).await.expect("request").stated);
    flood_of_the_commit(&stage, 3 * request::MAX_ANSWERS).await;
    assert_eq!(requester.kept(), request::MAX_ANSWERS + request::MAX_SET_ANSWERS, "one set past the limit, no more");
}

/// `count` shares of the commit of the set under generations nobody
/// dealt, each from a key made for it and heard to the end: what any
/// trusted person, a former one too, can make of the share they hold.
/// Each is a group of its own, of the set by the hash vcloud keeps.
async fn flood_of_the_commit(stage: &Stage, count: usize) {
    let cid = &stage.trustees[2];
    let (_, own) = trustee::share_of(cid.shares.as_ref(), &stage.owner.me()).await.expect("box").expect("a share");
    for i in 0..count {
        let mut bytes = *own.to_bytes();
        bytes[33..37].copy_from_slice(&(1_000 + i as u32).to_be_bytes());
        let share = veydan_recovery::shamir::Share::from_bytes(&bytes).expect("a share");
        answer_with(stage, &share, &format!("{:064x}", 0x3000 + i), true).await;
    }
    drained(stage).await;
}

/// Review of the branch of row 122, 2: the hash vcloud keeps is of the
/// commit alone, which every trusted person knows. Shares of it under
/// made-up generations were each a group of the set: they passed the limit
/// of the request and nothing evicted them, without end. Now the request
/// keeps one set more than its limit of them and no further, and the
/// shares the account listed still find their place and restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flood_of_groups_of_the_commit_is_bounded_and_the_listed_shares_restore() {
    let stage = stage().await;
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let view = requester.start(&stage.owner.me()).await.expect("request");
    assert!(view.stated);
    flood_of_the_commit(&stage, 3 * request::MAX_ANSWERS).await;
    assert_eq!(requester.kept(), request::MAX_ANSWERS + request::MAX_SET_ANSWERS, "one set past the limit, no more");
    assert_eq!(requester.poll().other_sets, 0, "each of them is of the commit of the set");
    // A flood of other keys on top finds no room and makes none.
    flood(&stage, 8).await;
    drained(&stage).await;
    assert_eq!(requester.kept(), request::MAX_ANSWERS + request::MAX_SET_ANSWERS);
    // The listed shares have their place whatever came before.
    two_confirm(&stage, &requester).await;
    assert_eq!(requester.kept(), request::MAX_ANSWERS + request::MAX_SET_ANSWERS + 2);
    let words = stage.rk.words().to_string();
    until("the real key is a candidate", || requester.holds_candidate(&words)).await;
    let recorder = Recorder::of(&stage);
    let recovered = requester.finish(pin("4821"), Vault::Join, &recorder).await.expect("restored");
    assert_eq!(recovered.words, words);
    assert_eq!(*guard(&recorder.4), 1, "the listed shares are the first key tried");

    // Without a statement the bound is the same; the honest answers then
    // find no room — as they found none when the same person filled the
    // group of the set with forged shares (the test of a set without a
    // statement): no more is lost, and nothing grows without end.
    stage.fake.set_statement(None);
    let requester = requester_of(&stage, &Device::new(&stage.world, None, ""));
    let view = requester.start(&stage.owner.me()).await.expect("request");
    assert!(!view.stated);
    flood_of_the_commit(&stage, 3 * request::MAX_ANSWERS).await;
    assert_eq!(requester.kept(), request::MAX_ANSWERS + request::MAX_SET_ANSWERS);
}

/// A set dealt before the statement — by a build before it, or on a vcloud
/// that kept none — gets it from the hourly pass: the shares were kept as
/// dealt, so the fingerprints are theirs and nothing is dealt anew.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hourly_pass_writes_the_statement_of_a_set_dealt_before_it() {
    let stage = stage().await;
    let generation = set_generation(&stage.owner).await;
    let sent = stage.world.sent(social::T_SHARE);
    // As a build before the statement left it: none on vcloud, none noted.
    stage.fake.set_statement(None);
    let mut set = serde_json::to_value(the_set(&stage).await).expect("json");
    set.as_object_mut().expect("a set").remove("stated");
    stage.owner.boxed.put(social::KEY_TRUSTEES, &serde_json::to_vec(&set).expect("json")).await.expect("kept");
    assert!(!the_set(&stage).await.stated);

    stage.social.settle().await.expect("settled");
    let listed = crate::statement::verify(&kept_statement(&stage), &stage.owner.me()).expect("the account's");
    assert_eq!(listed.generation, generation);
    for t in &stage.trustees {
        let (_, share) = trustee::share_of(t.shares.as_ref(), &stage.owner.me()).await.expect("box").expect("a share");
        assert!(listed.lists(&share), "the shares out there are the listed ones");
    }
    let after = the_set(&stage).await;
    assert!(after.stated && after.hashed);
    assert_eq!((after.generation, stage.world.sent(social::T_SHARE)), (generation, sent), "nothing dealt, nothing sent");
    // Written: the pass asks no more.
    let puts = || stage.fake.log().iter().filter(|l| l.as_str() == "PUT /cloud/v1/recovery/config").count();
    let before = puts();
    stage.social.settle().await.expect("settled");
    assert_eq!(puts(), before);
}

/// A statement vcloud refuses never keeps the people from being set up:
/// the config is written without it and the shares leave. (The owner here
/// is not the identity the client of the stage signs with, so the
/// statement of its shares is not that account's.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_vcloud_refuses_never_keeps_a_set_from_being_written() {
    let stage = stage().await;
    let eve = Device::new(&stage.world, Some([0x55; 32]), "Eve");
    for t in &stage.trustees {
        stage.world.befriend(&eve.me(), &t.me());
    }
    let rk = RecoveryKey::generate().expect("rk");
    escrow::save_rk(eve.boxed.as_ref(), &rk, 1).await.expect("rk kept");
    escrow::note_top(eve.boxed.as_ref(), 1).await.expect("top");
    escrow::mark_shares(eve.boxed.as_ref(), &escrow::address_of_key(&rk).expect("address"), false).await.expect("never");
    let social = serve_owner(eve.clone(), stage.api.clone()).await;
    let people = eve.approved().await.expect("approved");
    let sent = stage.world.sent(social::T_SHARE);
    let status = social.setup(2, people.clone(), &people).await.expect("set up all the same");
    assert!(status.configured);
    assert_eq!(stage.world.sent(social::T_SHARE), sent + 3, "the shares left");
    assert_eq!(stage.fake.statement(), None, "no statement of another account is kept");
    let set = social::load(eve.boxed.as_ref()).await.expect("load").expect("a set");
    assert!(set.hashed && !set.stated);
}

/// Review of the branch of row 122, 5: a statement vcloud refuses while it
/// keeps another beside the record — an older one of the same numbers and
/// hash, which a write without a statement leaves in place — is asked for
/// once in a run, not every hour: the pass read "no statement at all" as
/// the refusal and took another one for "ask again", a read of the
/// account and two `PUT` each time. (Eve as in the test above: her statement is not the
/// account's of the client.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_refused_beside_another_one_kept_is_not_written_every_hour() {
    let stage = stage().await;
    let another = stage.fake.statement().expect("a statement");
    let eve = Device::new(&stage.world, Some([0x55; 32]), "Eve");
    for t in &stage.trustees {
        stage.world.befriend(&eve.me(), &t.me());
    }
    let rk = RecoveryKey::generate().expect("rk");
    escrow::save_rk(eve.boxed.as_ref(), &rk, 1).await.expect("rk kept");
    escrow::note_top(eve.boxed.as_ref(), 1).await.expect("top");
    escrow::mark_shares(eve.boxed.as_ref(), &escrow::address_of_key(&rk).expect("address"), false).await.expect("never");
    let social = serve_owner(eve.clone(), stage.api.clone()).await;
    let people = eve.approved().await.expect("approved");
    social.setup(2, people.clone(), &people).await.expect("set up");
    stage.fake.set_statement(Some(another.clone()));

    let asked = |line: &str| stage.fake.log().iter().filter(|l| l.as_str() == line).count();
    let calls = || (asked("GET /cloud/v1/account"), asked("PUT /cloud/v1/recovery/config"));
    let (gets, puts) = calls();
    social.settle().await.expect("settled");
    assert_eq!(calls(), (gets + 1, puts + 2), "asked once: the record read, the statement refused, the config without it");
    assert_eq!(stage.fake.statement(), Some(another), "the other one stays where it was");
    let set = social::load(eve.boxed.as_ref()).await.expect("load").expect("a set");
    assert!(set.hashed && !set.stated, "another statement is not this set's");
    for _ in 0..3 {
        social.settle().await.expect("settled");
    }
    assert_eq!(calls(), (gets + 1, puts + 2), "and no more in this run");
}
