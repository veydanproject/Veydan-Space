// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The whole link between two devices over a relay in memory: the notes,
//! the codes, the deletions and the expiration of the relay are modelled
//! here, the crypto of both wraps' inner layer is the real one (the outer
//! wrap, NIP-44 or hybrid, and the relay itself are the messenger's, tested
//! on a local relay in `messenger-runtime::tempkey` and
//! `messenger-runtime::pqkeys::tests::account`). What the model keeps of the
//! outer wrap is what the module depends on: a wrap sealed to a one-time
//! key reaches only the listener that holds it and comes marked `hybrid`,
//! and a note of my own devices sealed to the key of the account is read
//! only by a device that holds the secret of the account. The record of
//! the account's key is modelled as the relay holding the generation and
//! the secret itself: what the messenger checks a secret against.

use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use veydan_shell::seams::{LinkCodeFound, TakenOver};

const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};
const NOW: u64 = 1_791_000_000;

/// A note on the relay.
struct Wrap {
    to: String,
    /// The one-time key the wrap is sealed to; `None`: NIP-44.
    sealed_to: Option<String>,
    note: Note,
    expires_at: u64,
    deleted: bool,
}

/// A code on the relay.
struct Code {
    id: String,
    d: String,
    t_pub: String,
    /// What its content says.
    offer: LinkOffer,
    created_at: u64,
    expires_at: u64,
    deleted: bool,
}

/// Who listens as a temporary key: where its notes go and the one-time
/// key it opens hybrid wraps with.
#[derive(Clone)]
struct Listener {
    tx: mpsc::Sender<Note>,
    kem: Option<String>,
}

impl Listener {
    /// The note of a wrap, as this listener reads it: nothing when the
    /// wrap is sealed to a key it does not hold.
    fn reads(&self, sealed_to: &Option<String>, note: &Note) -> Option<Note> {
        if sealed_to.is_some() && *sealed_to != self.kem {
            return None;
        }
        let mut note = note.clone();
        note.hybrid = sealed_to.is_some();
        Some(note)
    }
}

/// A note of my own devices.
struct OwnNote {
    me: String,
    note: Note,
    /// Sealed to the post-quantum key of the account.
    sealed: bool,
}

#[derive(Default)]
struct Relay {
    wraps: Vec<Wrap>,
    codes: Vec<Code>,
    own: Vec<OwnNote>,
    listeners: HashMap<String, Listener>,
    /// The record of the key of an account: its generation and, in this
    /// model, the secret the key comes from.
    records: HashMap<String, (u32, [u8; 32])>,
    ids: u64,
}

/// The one-time public key of a seed, in this model.
fn kem_of(seed: &[u8; 32]) -> String {
    B64.encode(seed.map(|b| b ^ 0x5a))
}

/// The relay and the clock both devices share.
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
    fn now(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }
    fn later(&self, secs: u64) {
        self.clock.fetch_add(secs, Ordering::SeqCst);
    }
    fn clock(&self) -> Clock {
        let c = self.clock.clone();
        Arc::new(move || c.load(Ordering::SeqCst))
    }
    fn relay(&self) -> MutexGuard<'_, Relay> {
        guard(&self.relay)
    }
    /// Live wraps to `to`.
    fn wraps_to(&self, to: &str) -> usize {
        let now = self.now();
        self.relay()
            .wraps
            .iter()
            .filter(|w| w.to == to && !w.deleted && w.expires_at > now)
            .count()
    }
}

/// One device: its identity, its lock, its messenger on the relay.
struct Device {
    world: World,
    nsec: Mutex<Option<[u8; 32]>>,
    lock: Mutex<Option<String>>,
    unlocked: AtomicBool,
    offline: AtomicBool,
    /// The post-quantum secret of the account on this device.
    pq: Mutex<Option<(u32, [u8; 32])>>,
    /// An app from before the hybrid wrap: it reads no note sealed to the
    /// key of the account.
    old_app: AtomicBool,
    /// The device has not heard of the record of the account as it is
    /// now (a reset made elsewhere): it goes by what it holds.
    unaware: AtomicBool,
    /// The relays do not answer this device: a take-over that brought no
    /// secret cannot tell whether the account has a record (S17).
    silent: AtomicBool,
    changes: Mutex<Vec<mpsc::Sender<()>>>,
}

fn fail<T>(c: &str, m: &str) -> Result<T, CloudError> {
    Err(CloudError::new(c, m))
}

impl Device {
    fn new(world: &World, nsec: Option<[u8; 32]>, lock: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            world: world.clone(),
            nsec: Mutex::new(nsec),
            lock: Mutex::new(lock.map(str::to_string)),
            unlocked: AtomicBool::new(false),
            offline: AtomicBool::new(false),
            pq: Mutex::new(None),
            old_app: AtomicBool::new(false),
            unaware: AtomicBool::new(false),
            silent: AtomicBool::new(false),
            changes: Mutex::default(),
        })
    }
    /// The device holds this secret of its account, and its record is on
    /// the relays unless a greater one is.
    fn hold(&self, generation: u32, secret: [u8; 32]) {
        *guard(&self.pq) = Some((generation, secret));
        let me = self.me().expect("an account");
        let mut relay = self.world.relay();
        if relay.records.get(&me).is_none_or(|(g, _)| *g < generation) {
            relay.records.insert(me, (generation, secret));
        }
    }
    fn secret(&self) -> Option<(u32, [u8; 32])> {
        *guard(&self.pq)
    }
    /// The generation of the record of an account whose secret this
    /// device does not hold.
    fn unconfirmed(&self) -> Option<u32> {
        if self.unaware.load(Ordering::SeqCst) {
            return None;
        }
        let record = self.world.relay().records.get(&self.me()?).copied();
        match (self.secret(), record) {
            (None, Some((g, _))) => Some(g),
            (Some((mine, s)), Some((g, r))) if g > mine || (g == mine && s != r) => Some(g),
            _ => None,
        }
    }
    /// What the messenger does with a secret that came: taken unless the
    /// record of the account says otherwise.
    fn take(&self, pq: &PqCarried) -> PqAdopted {
        let me = self.me().expect("an account");
        let record = self.world.relay().records.get(&me).copied();
        match record {
            Some((g, _)) if g > pq.generation => PqAdopted::Refused(pq_code::STALE.into()),
            Some((g, s)) if g == pq.generation && s != *pq.secret => {
                PqAdopted::Refused(pq_code::CONFLICT.into())
            }
            _ => {
                self.hold(pq.generation, *pq.secret);
                PqAdopted::Installed
            }
        }
    }
    fn me(&self) -> Option<String> {
        guard(&self.nsec)
            .and_then(|n| rk::npub_of(&n))
            .map(|p| hex(&p))
    }
    fn online(&self) -> Result<(), CloudError> {
        if self.offline.load(Ordering::SeqCst) {
            return fail(code::NO_RELAY, "no relay connected");
        }
        Ok(())
    }
    /// The secret of the lock, counted as an unlock.
    fn check(&self, password: Option<&str>, missing: &str) -> Result<(), CloudError> {
        let lock = guard(&self.lock).clone();
        match (lock, password) {
            (None, _) => Ok(()),
            (Some(_), None) => fail(missing, "the secret of the lock is needed"),
            (Some(l), Some(p)) if l == p => {
                self.unlocked.store(true, Ordering::SeqCst);
                Ok(())
            }
            (Some(_), Some(_)) => fail(code::WRONG_PASSWORD, "wrong"),
        }
    }
    fn linker(self: &Arc<Self>) -> Linker {
        Linker::new(self.clone(), self.clone(), None, Arc::default())
            .with_pq(Some(self.clone()))
            .with(FAST, self.world.clock())
    }
}

impl PeerNotes for Device {
    fn send<'a>(&'a self, _: Note, _: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async { fail(code::NOT_SUPPORTED, "not here") })
    }
    fn send_own(&self, _: Note) -> SeamFuture<'_, ()> {
        Box::pin(async { fail(code::NOT_SUPPORTED, "a link ends by send_done") })
    }
    fn send_to_key<'a>(&'a self, note: Note, pubkey: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(self.post(note, pubkey, None))
    }
    fn send_to_key_sealed<'a>(
        &'a self,
        note: Note,
        pubkey: &'a str,
        kem: &'a str,
    ) -> SeamFuture<'a, ()> {
        Box::pin(self.post(note, pubkey, Some(kem.to_string())))
    }
    fn listen_as(&self, t: TempKey) -> SeamFuture<'_, mpsc::Receiver<Note>> {
        Box::pin(async move {
            self.online()?;
            let t_pub = hex(&rk::npub_of(t.secret_bytes()).expect("key"));
            let (tx, rx) = mpsc::channel(8);
            let listener = Listener {
                tx,
                kem: t.kem_seed().map(kem_of),
            };
            let now = self.world.now();
            let mut relay = self.world.relay();
            for w in relay
                .wraps
                .iter()
                .filter(|w| w.to == t_pub && !w.deleted && w.expires_at > now)
            {
                if let Some(note) = listener.reads(&w.sealed_to, &w.note) {
                    let _ = listener.tx.try_send(note);
                }
            }
            relay.listeners.insert(t_pub, listener);
            Ok(rx)
        })
    }
}

impl Device {
    /// A note to a temporary key, in a NIP-44 wrap or sealed to `kem`.
    async fn post(&self, mut note: Note, pubkey: &str, kem: Option<String>) -> Result<(), CloudError> {
        {
            self.online()?;
            assert_eq!(note.t, T_DEVICE_LINK);
            note.from = self.me();
            let expires_at = note.expires_at.unwrap_or(0);
            assert!(
                expires_at <= self.world.now() + LINK_TTL_SECS,
                "a link expires within ten minutes"
            );
            if expires_at <= self.world.now() {
                return fail(code::NO_RELAY, "the relay refuses what expired");
            }
            let mut relay = self.world.relay();
            if let Some(l) = relay.listeners.get(pubkey) {
                if let Some(note) = l.reads(&kem, &note) {
                    let _ = l.tx.try_send(note);
                }
            }
            relay.wraps.push(Wrap {
                to: pubkey.to_string(),
                sealed_to: kem,
                note,
                expires_at,
                deleted: false,
            });
            Ok(())
        }
    }
}

impl DeviceLink for Device {
    fn hand_over<'a>(&'a self, password: Option<&'a str>) -> SeamFuture<'a, Zeroizing<[u8; 32]>> {
        Box::pin(async move {
            self.check(password, code::WRONG_PASSWORD)?;
            let nsec =
                guard(&self.nsec).ok_or_else(|| CloudError::new(code::NO_IDENTITY, "none"))?;
            Ok(Zeroizing::new(nsec))
        })
    }
    fn take_over<'a>(
        &'a self,
        nsec: Zeroizing<[u8; 32]>,
        pq: Option<PqCarried>,
        password: Option<&'a str>,
    ) -> SeamFuture<'a, TakenOver> {
        Box::pin(async move {
            let key = hex(&rk::npub_of(&nsec).expect("key"));
            match self.me() {
                Some(me) if me != key => return fail(code::IDENTITY_EXISTS, "another"),
                Some(_) => {}
                None => {
                    if !self.unlocked.load(Ordering::SeqCst) {
                        self.check(password, code::LOCKED)?;
                    }
                    *guard(&self.nsec) = Some(*nsec);
                }
            }
            // The secret after the key, as the messenger takes it.
            let pq = pq.map(|pq| self.take(&pq));
            // Silent relays: nothing is known of a record when no secret
            // came, as the messenger answers.
            let unknown = pq.is_none() && self.silent.load(Ordering::SeqCst);
            Ok(TakenOver {
                pubkey: key,
                pq,
                unconfirmed: if unknown { None } else { self.unconfirmed() },
                unconfirmed_unknown: unknown,
            })
        })
    }
    fn one_time_key(&self, t: &TempKey) -> Option<String> {
        t.kem_seed().map(kem_of)
    }
    fn publish_code<'a>(
        &'a self,
        t: &'a TempKey,
        d: &'a str,
        expires_at: u64,
        purpose: LinkPurpose,
        mac: Option<&'a [u8; 32]>,
    ) -> SeamFuture<'a, String> {
        Box::pin(async move {
            self.online()?;
            let t_pub = hex(&rk::npub_of(t.secret_bytes()).expect("key"));
            let mut relay = self.world.relay();
            relay.ids += 1;
            let id = format!("{:064x}", relay.ids);
            let created_at = self.world.now();
            let offer = match t.kem_seed() {
                Some(seed) => LinkOffer::Key {
                    kem: kem_of(seed),
                    purpose,
                    mac: *mac.expect("a key is published with its proof"),
                },
                None => LinkOffer::Old,
            };
            relay.codes.push(Code {
                id: id.clone(),
                d: d.into(),
                t_pub,
                offer,
                created_at,
                expires_at,
                deleted: false,
            });
            Ok(id)
        })
    }
    fn find_code<'a>(
        &'a self,
        d: &'a str,
        t_pub: Option<&'a str>,
    ) -> SeamFuture<'a, Option<LinkCodeFound>> {
        Box::pin(async move {
            self.online()?;
            let now = self.world.now();
            Ok(self
                .world
                .relay()
                .codes
                .iter()
                .filter(|c| c.d == d && !c.deleted && c.expires_at > now)
                .filter(|c| t_pub.is_none_or(|t| t == c.t_pub))
                .max_by_key(|c| c.created_at)
                .map(|c| LinkCodeFound {
                    t_pub: c.t_pub.clone(),
                    expires_at: Some(c.expires_at),
                    offer: c.offer.clone(),
                }))
        })
    }
    fn send_done<'a>(&'a self, t_pub: &'a str, sealed: bool) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.online()?;
            let me = self
                .me()
                .ok_or_else(|| CloudError::new(code::NO_IDENTITY, "none"))?;
            let mut fields = Map::new();
            fields.insert("t_pub".into(), Value::String(t_pub.to_string()));
            let mut note = Note::new(T_DEVICE_LINK_DONE, fields);
            note.from = Some(me.clone());
            self.world.relay().own.push(OwnNote { me, note, sealed });
            Ok(())
        })
    }
    fn delete_code<'a>(&'a self, t: &'a TempKey, event_id: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let t_pub = hex(&rk::npub_of(t.secret_bytes()).expect("key"));
            for c in self.world.relay().codes.iter_mut() {
                if c.id == event_id && c.t_pub == t_pub {
                    c.deleted = true;
                }
            }
            Ok(())
        })
    }
    fn await_done<'a>(&'a self, t_pub: &'a str, until: u64) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            let me = self.me().unwrap_or_default();
            // A relay that never brings the note: given up at the deadline of
            // the tests, as the real one gives up when the link ends.
            let deadline = tokio::time::Instant::now() + WAIT;
            while tokio::time::Instant::now() < deadline {
                // A note sealed to the key of the account opens only where
                // the secret of the account is.
                let reads_sealed =
                    self.secret().is_some() && !self.old_app.load(Ordering::SeqCst);
                let came = self.world.relay().own.iter().any(|o| {
                    o.me == me
                        && (!o.sealed || reads_sealed)
                        && o.note.t == T_DEVICE_LINK_DONE
                        && o.note.fields.get("t_pub").and_then(Value::as_str) == Some(t_pub)
                });
                if came {
                    return Ok(true);
                }
                if self.world.now() >= until {
                    return Ok(false);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(false)
        })
    }
    fn withdraw<'a>(&'a self, t_pub: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let me = self.me();
            for w in self.world.relay().wraps.iter_mut() {
                if w.to == t_pub && w.note.from == me {
                    w.deleted = true;
                }
            }
            Ok(())
        })
    }
    fn qr_svg<'a>(&'a self, text: &'a str) -> SeamFuture<'a, String> {
        Box::pin(async move { Ok(format!("<svg data-text=\"{text}\"/>")) })
    }
}

impl PqAccount for Device {
    fn account(&self) -> SeamFuture<'_, String> {
        Box::pin(async move {
            self.me()
                .ok_or_else(|| CloudError::new(code::NO_IDENTITY, "none"))
        })
    }
    fn held(&self) -> SeamFuture<'_, PqHeld> {
        Box::pin(async move {
            let Some(me) = self.me() else {
                return Ok(PqHeld::None);
            };
            let _ = me;
            Ok(match (self.unconfirmed(), self.secret()) {
                (Some(record_generation), _) => PqHeld::Unconfirmed { record_generation },
                (None, Some((generation, secret))) => PqHeld::Secret(PqCarried {
                    generation,
                    secret: Zeroizing::new(secret),
                }),
                (None, None) => PqHeld::None,
            })
        })
    }
    fn look(&self) -> SeamFuture<'_, PqHeld> {
        self.held()
    }
    fn escrow_noted<'a>(&'a self, _: u32, _: Option<&'a str>) -> SeamFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn escrow_replaced(&self) -> SeamFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn adopt(&self, pq: PqCarried) -> SeamFuture<'_, PqAdopted> {
        Box::pin(async move { Ok(self.take(&pq)) })
    }
    fn changes(&self) -> SeamFuture<'_, mpsc::Receiver<()>> {
        Box::pin(async move {
            let (tx, rx) = mpsc::channel(1);
            guard(&self.changes).push(tx);
            Ok(rx)
        })
    }
    // It gives no marks: answered as `settled`.
    fn settled_as<'a>(&'a self, _mark: &'a str) -> SeamFuture<'a, bool> {
        self.settled()
    }
}

const NSEC: [u8; 32] = [0x42; 32];
/// Another account.
const OTHER: [u8; 32] = [0x43; 32];
/// Two secrets of an account.
const PQS: [u8; 32] = [0x51; 32];
const PQS_NEXT: [u8; 32] = [0x52; 32];

/// How long a test waits for what it awaits; past it the test fails.
const WAIT: Duration = Duration::from_secs(30);

async fn until_state(b: &Linker, want: LinkState) -> LinkPoll {
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        let poll = b.poll().await;
        if poll.state == want {
            return poll;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the link never reached {want:?}: {:?}", b.poll().await);
}

async fn until<F: Fn() -> bool>(what: &str, f: F) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} never happened");
}

/// Waits until T heard every note sent to it so far. B hears the notes one
/// by one and stops listening at the first that opens: a note it cannot
/// take (not of a link) is sent after them, and once T took it out of the
/// queue, the notes before it were heard to their end and none opened.
async fn heard_through(world: &World, t_pub: &str) {
    let tx = world.relay().listeners.get(t_pub).cloned().expect("T listens").tx;
    tx.send(Note::new("test.marker", Map::new()))
        .await
        .expect("T still listens");
    until("T took every note", || tx.capacity() == tx.max_capacity()).await;
    assert!(!tx.is_closed(), "T still listens");
}

/// Without a camera: B shows the words, A types them, both see the same
/// fingerprint, the nsec comes over, B takes the identity, A deletes its
/// wrap on B's word and B its code; nothing of the link stays.
#[tokio::test]
async fn a_device_is_linked_by_the_words() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), Some("4821")),
        Device::new(&world, None, None),
    );
    let (a, b) = (old.linker(), new.linker());

    let shown = b.start(LinkPurpose::Account).await.expect("start");
    assert_eq!(shown.words.len(), 8);
    assert_eq!(shown.fingerprint.len(), 4);
    assert_eq!(shown.expires_at, NOW + LINK_TTL_SECS);
    assert!(shown.uri.starts_with("veydan://link/") && shown.qr_svg.contains(&shown.uri));
    assert_eq!(b.poll().await.state, LinkState::Waiting);

    let typed = shown.words.join("  ").to_uppercase();
    let found = a.resolve(&typed).await.expect("resolve");
    assert_eq!(found.t_pub, shown.t_pub);
    assert_eq!(
        found.fingerprint, shown.fingerprint,
        "both screens show the same 4 words"
    );

    let sent = a.approve(Some("4821")).await.expect("approve");
    assert_eq!(sent.t_pub, shown.t_pub);
    assert_eq!(world.wraps_to(&shown.t_pub), 1);
    let got = until_state(&b, LinkState::Received).await;
    let me = hex(&rk::npub_of(&NSEC).expect("key"));
    assert_eq!(got.npub.as_deref(), Some(me.as_str()));

    let woken = crate::vault::signer_changes();
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert_eq!(done.npub, me);
    assert!(done.done_sent && !done.vault_joined);
    assert_eq!(
        new.me().as_deref(),
        Some(me.as_str()),
        "the new device holds the identity"
    );
    // The messenger says no word of a change on this road: the module
    // wakes the look of the vault and the course of a re-creation itself
    // (row 116 of §11 of internal/pq-plan.md).
    assert!(crate::vault::signer_changes() > woken, "the watchers of the vault are woken");
    assert_eq!(b.poll().await.state, LinkState::Idle, "T is gone");

    // A heard `device.link.done` and deleted the wrap with the nsec.
    until("the wrap deleted", || world.wraps_to(&shown.t_pub) == 0).await;
    // B deleted its code: the words lead nowhere now.
    let again = a
        .resolve(&shown.words.join(" "))
        .await
        .err()
        .map(|e| e.code);
    assert_eq!(again.as_deref(), Some(link_code::LINK_NOT_FOUND));
    assert!(world.relay().codes.iter().all(|c| c.deleted));
}

/// With a camera: the QR carries T, and the event of the code is read all
/// the same: it says what the new device waits for and names its one-time
/// key. Without the event nothing can be sent.
#[tokio::test]
async fn a_device_is_linked_by_the_qr() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    let found = a.resolve(&shown.uri).await.expect("resolve");
    assert_eq!(found.fingerprint, shown.fingerprint);
    assert_eq!((found.purpose, found.sealed), (LinkPurpose::Account, true));
    // A device without a lock gives the identity without a secret.
    a.approve(None).await.expect("approve");
    until_state(&b, LinkState::Received).await;
    assert_eq!(
        b.receive(None, Vault::Join).await.expect("receive").npub,
        hex(&rk::npub_of(&NSEC).expect("key"))
    );
}

/// The event of the code is not on the relays (deleted, or never reached
/// them): after a QR, which carries T by itself, the old device still
/// sends nothing, since it cannot tell which blob the new one reads.
#[tokio::test]
async fn without_the_event_of_the_code_nothing_is_sent() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    old.hold(1, PQS);
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    for c in world.relay().codes.iter_mut() {
        c.deleted = true;
    }
    for input in [shown.uri.clone(), shown.words.join(" ")] {
        assert_eq!(
            a.resolve(&input).await.err().map(|e| e.code).as_deref(),
            Some(link_code::LINK_NOT_FOUND)
        );
        assert_eq!(
            a.approve(None).await.err().map(|e| e.code).as_deref(),
            Some(link_code::LINK_STATE),
            "nothing was found, nothing can be approved"
        );
    }
    // The relays out of reach: the same, by its own word.
    for c in world.relay().codes.iter_mut() {
        c.deleted = false;
    }
    old.offline.store(true, Ordering::SeqCst);
    assert_eq!(
        a.resolve(&shown.uri).await.err().map(|e| e.code).as_deref(),
        Some(code::NO_RELAY)
    );
    assert_eq!(
        a.approve(None).await.err().map(|e| e.code).as_deref(),
        Some(link_code::LINK_STATE)
    );
    assert_eq!(world.wraps_to(&shown.t_pub), 0, "nothing went");
}

/// A scanned link names T: an event of another key under the same words
/// (somebody who saw the screen) is not taken for the device's.
#[tokio::test]
async fn a_scanned_link_takes_only_the_event_of_its_t() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    let (d, end) = {
        let relay = world.relay();
        (relay.codes[0].d.clone(), relay.codes[0].expires_at)
    };
    let theirs = hex(&rk::npub_of(&[0x66; 32]).expect("key"));
    world.relay().codes.push(Code {
        id: "ff".repeat(32),
        d,
        t_pub: theirs.clone(),
        offer: LinkOffer::Key {
            kem: kem_of(&[0x67; 32]),
            purpose: LinkPurpose::Account,
            mac: [0x68; 32],
        },
        created_at: NOW + 1,
        expires_at: end,
        deleted: false,
    });
    let found = a.resolve(&shown.uri).await.expect("resolve");
    assert_eq!(found.t_pub, shown.t_pub);
    a.approve(None).await.expect("approve");
    {
        let relay = world.relay();
        assert_eq!(relay.wraps.len(), 1);
        assert_eq!(relay.wraps[0].to, shown.t_pub);
        assert_eq!(
            relay.wraps[0].sealed_to,
            relay.listeners[&shown.t_pub].kem,
            "sealed to the one-time key of the device, not to the other event's"
        );
    }
    // By the words alone the later event is the one the relay gives, and
    // it is refused: its proof is not of these words.
    assert_eq!(
        a.resolve(&shown.words.join(" ")).await.err().map(|e| e.code).as_deref(),
        Some(link_code::LINK_CODE_FORGED)
    );
}

/// The typed words: somebody who watches the relay publishes a later
/// event under the same `d` with a T of his own (ground to the same four
/// words of fingerprint, in the attack; any T here) and a post-quantum key
/// of his own. Whatever he writes as the proof — nothing he can compute
/// without the words, or the device's own proof copied — the sender keeps
/// nothing of that event and sends nothing: the fingerprint is never
/// shown, the lock is never asked.
#[tokio::test]
async fn a_later_event_without_the_proof_of_the_words_is_refused() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    old.hold(1, PQS);
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    let typed = shown.words.join(" ");
    let own = world.relay().codes[0].offer.clone();
    let LinkOffer::Key { kem: own_kem, mac: own_mac, .. } = own.clone() else { panic!("{own:?}") };
    let (d, end) = {
        let relay = world.relay();
        (relay.codes[0].d.clone(), relay.codes[0].expires_at)
    };
    let theirs = hex(&rk::npub_of(&[0x66; 32]).expect("key"));
    let their_kem = kem_of(&[0x67; 32]);
    let forged = |t_pub: &str, kem: &str, purpose, mac| Code {
        id: "ff".repeat(32),
        d: d.clone(),
        t_pub: t_pub.to_string(),
        offer: LinkOffer::Key { kem: kem.to_string(), purpose, mac },
        created_at: NOW + 1,
        expires_at: end,
        deleted: false,
    };
    // The honest event alone is taken, by the words and by the QR.
    for input in [typed.clone(), shown.uri.clone()] {
        assert_eq!(a.resolve(&input).await.expect("resolve").t_pub, shown.t_pub);
    }
    for (name, event, also_by_qr) in [
        // Another T and another key: a proof made up, and the device's own.
        ("made up", forged(&theirs, &their_kem, LinkPurpose::Account, [0x68; 32]), false),
        ("copied", forged(&theirs, &their_kem, LinkPurpose::Account, own_mac), false),
        // Another T with the device's key and proof: the proof is of T.
        ("the key copied too", forged(&theirs, &own_kem, LinkPurpose::Account, own_mac), false),
        // The model of a relay that could change a content under the
        // signature of T (the messenger refuses that before this module:
        // `pick_link_code`): the device's T with another key, or with
        // another purpose, under the device's proof. One rule for a QR.
        ("the key swapped", forged(&shown.t_pub, &their_kem, LinkPurpose::Account, own_mac), true),
        ("the purpose swapped", forged(&shown.t_pub, &own_kem, LinkPurpose::Confirm, own_mac), true),
        ("a key that does not read", forged(&shown.t_pub, "not base64!", LinkPurpose::Account, own_mac), true),
    ] {
        world.relay().codes.push(event);
        let mut inputs = vec![typed.clone()];
        if also_by_qr {
            inputs.push(shown.uri.clone());
        }
        for input in inputs {
            assert_eq!(
                a.resolve(&input).await.err().map(|e| e.code).as_deref(),
                Some(link_code::LINK_CODE_FORGED),
                "{name}"
            );
            assert_eq!(
                a.approve(None).await.err().map(|e| e.code).as_deref(),
                Some(link_code::LINK_STATE),
                "{name}: nothing was kept of the event"
            );
        }
        world.relay().codes.pop();
    }
    assert!(world.relay().wraps.is_empty(), "nothing went to anybody");
    // The device's own event again: the link goes on, sealed to its key.
    a.resolve(&typed).await.expect("resolve");
    assert!(a.approve(None).await.expect("approve").pq_sent);
    let relay = world.relay();
    assert_eq!((relay.wraps.len(), relay.wraps[0].to.as_str()), (1, shown.t_pub.as_str()));
    assert_eq!(relay.wraps[0].sealed_to.as_deref(), Some(own_kem.as_str()));
}

/// What came lies opened in memory — the nsec, the secret, the key of the
/// vault: it is kept ten minutes from when it came, by its own term and
/// not by the code's, and then wiped as an unanswered code is.
#[tokio::test]
async fn what_came_is_kept_ten_minutes_and_no_longer() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    old.hold(1, PQS);
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    // Late in the life of the code: the term of what came is its own.
    world.later(LINK_TTL_SECS - 100);
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    let got = until_state(&b, LinkState::Received).await;
    let came = world.now();
    assert_eq!(got.expires_at, Some(came + LINK_TTL_SECS), "ten minutes from when it came");
    assert!(got.carries_pq);
    // Past the end of the code, inside the term: still there to take.
    world.later(LINK_TTL_SECS - 1);
    assert_eq!(b.poll().await.state, LinkState::Received);
    assert!(guard(&b.sessions.new_side).as_ref().is_some_and(|s| s.received.is_some()));
    // The term is over: wiped by the call that finds it so, with no poll
    // before it.
    world.later(1);
    assert_eq!(
        b.receive(None, Vault::Join).await.err().map(|e| e.code).as_deref(),
        Some(link_code::LINK_EXPIRED)
    );
    assert!(guard(&b.sessions.new_side).is_none(), "T and what came are gone");
    assert!(new.me().is_none() && new.secret().is_none(), "nothing was taken");
    assert!(world.relay().codes.iter().all(|c| c.deleted));
    let poll = b.poll().await;
    assert_eq!((poll.state, poll.expires_at, poll.npub), (LinkState::Expired, Some(came + LINK_TTL_SECS), None));

    // The same by the timer of the listener, when no page asks: its round
    // ends the side that holds what came.
    let shown = b.start(LinkPurpose::Account).await.expect("again");
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    until_state(&b, LinkState::Received).await;
    let round = *guard(&b.sessions.rounds);
    b.expire(Some(round)).await;
    assert!(guard(&b.sessions.new_side).is_none());
    assert_eq!(b.poll().await.state, LinkState::Expired);
    assert_eq!(
        b.receive(None, Vault::Join).await.err().map(|e| e.code).as_deref(),
        Some(link_code::LINK_EXPIRED)
    );

    // Taken in time, it is taken as ever.
    let shown = b.start(LinkPurpose::Account).await.expect("a third");
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    until_state(&b, LinkState::Received).await;
    world.later(LINK_TTL_SECS - 1);
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert!(done.pq_installed);
    assert_eq!(new.secret(), Some((1, PQS)));
}

/// A note to T sealed with the right account and its key.
fn link_note(blob: &[u8], from: &[u8; 32], hybrid: bool) -> Note {
    let mut fields = Map::new();
    fields.insert("blob".into(), Value::String(B64.encode(blob)));
    let mut note = Note::new(T_DEVICE_LINK, fields);
    note.from = Some(hex(&rk::npub_of(from).expect("key")));
    note.hybrid = hybrid;
    note
}

/// Hands a note to the listener of T as the relay would.
async fn deliver(world: &World, t_pub: &str, note: Note) {
    let tx = world.relay().listeners.get(t_pub).cloned().expect("T listens").tx;
    tx.send(note).await.expect("delivered");
}

fn account_of(nsec: [u8; 32], pq: Option<(u32, [u8; 32])>) -> AccountLink {
    AccountLink {
        npub: rk::npub_of(&nsec).expect("key"),
        nsec,
        created_at: NOW,
        sync: None,
        pq: pq.map(|(g, s)| PqSecret::new(g, s).expect("a generation")),
    }
}

/// Wrong words lead to no event, so an old device sends nothing; a blob
/// sealed under a wrong code that reaches T anyway does not open: B drops
/// it without a word and keeps waiting.
#[tokio::test]
async fn a_wrong_code_does_not_open() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    let mut words = shown.words.clone();
    words[0] = if words[0] == "zoo" {
        "abandon".into()
    } else {
        "zoo".into()
    };
    let wrong = format!("veydan://link/{}/{}", shown.t_pub, words.join("-"));
    assert_eq!(
        a.resolve(&wrong).await.err().map(|e| e.code).as_deref(),
        Some(link_code::LINK_NOT_FOUND),
        "no event under the wrong words"
    );
    let t_pub = unhex32(&shown.t_pub).expect("t");
    let code = LinkCode::parse(&words.join(" ")).expect("code");
    let blob = devicelink::seal_with(&code, &t_pub, &account_of(NSEC, None).to_v1(), &FAST, [9; 24])
        .expect("seal");
    deliver(&world, &shown.t_pub, link_note(&blob, &NSEC, true)).await;
    heard_through(&world, &shown.t_pub).await;
    let poll = b.poll().await;
    assert_eq!(
        (poll.state, poll.refused),
        (LinkState::Waiting, None),
        "the blob did not open with the code of B"
    );
    assert_eq!(
        b.receive(None, Vault::Join).await.err().map(|e| e.code).as_deref(),
        Some(link_code::LINK_STATE)
    );
    assert!(new.me().is_none());
}

/// A blob whose npub is not its sealer's is not taken (messenger-wire.md
/// §3), and the page can say so; the device goes on waiting.
#[tokio::test]
async fn a_blob_from_another_sealer_is_dropped() {
    let world = World::new();
    let new = Device::new(&world, None, None);
    let b = new.linker();
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    let t_pub = unhex32(&shown.t_pub).expect("t");
    let code = LinkCode::parse(&shown.words.join(" ")).expect("code");
    let payload = account_of(NSEC, None).to_v1();
    let blob = devicelink::seal_with(&code, &t_pub, &payload, &FAST, [9; 24]).expect("seal");
    deliver(&world, &shown.t_pub, link_note(&blob, &OTHER, false)).await;
    heard_through(&world, &shown.t_pub).await;
    let poll = b.poll().await;
    assert_eq!(poll.state, LinkState::Waiting);
    assert_eq!(poll.refused.as_deref(), Some(link_code::LINK_OTHER_ACCOUNT));
    // The same blob from its own key opens.
    deliver(&world, &shown.t_pub, link_note(&blob, &NSEC, false)).await;
    let got = until_state(&b, LinkState::Received).await;
    assert_eq!((got.refused, got.carries_pq), (None, false));
}

/// Ten minutes: B says the code is out of date, A no longer sends, and a
/// wrap that comes late is not taken.
#[tokio::test]
async fn the_ten_minutes_are_kept() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    world.later(LINK_TTL_SECS);
    assert_eq!(b.poll().await.state, LinkState::Expired);
    // T is wiped and the code deleted at once, not at the next start.
    assert!(guard(&b.sessions.new_side).is_none(), "T is gone");
    assert!(world.relay().codes.iter().all(|c| c.deleted));
    let again = b.poll().await;
    assert_eq!(
        (again.state, again.expires_at),
        (LinkState::Expired, Some(shown.expires_at))
    );
    assert_eq!(
        b.receive(None, Vault::Join).await.err().map(|e| e.code).as_deref(),
        Some(link_code::LINK_EXPIRED)
    );
    let late = a.approve(None).await.err().map(|e| e.code);
    assert_eq!(late.as_deref(), Some(link_code::LINK_EXPIRED));
    assert_eq!(world.wraps_to(&shown.t_pub), 0, "nothing went");
    // The code is gone from the relay with its expiration.
    assert_eq!(
        a.resolve(&shown.words.join(" "))
            .await
            .err()
            .map(|e| e.code)
            .as_deref(),
        Some(link_code::LINK_NOT_FOUND)
    );

    // A new start is a new T and a new code.
    let next = b.start(LinkPurpose::Account).await.expect("again");
    assert_ne!(next.t_pub, shown.t_pub);
    assert_ne!(next.words, shown.words);
    assert_eq!(b.poll().await.state, LinkState::Waiting);
}

/// The secret of the lock on A: without it, or wrong, the nsec stays.
#[tokio::test]
async fn the_lock_of_the_old_device_guards_the_nsec() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), Some("4821")),
        Device::new(&world, None, None),
    );
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    for wrong in [None, Some("0000")] {
        let e = a.approve(wrong).await.err().map(|e| e.code);
        assert_eq!(e.as_deref(), Some(code::WRONG_PASSWORD));
    }
    assert_eq!(world.wraps_to(&shown.t_pub), 0, "the nsec did not go");
    a.approve(Some("4821")).await.expect("approve");
    let twice = a.approve(Some("4821")).await.err().map(|e| e.code);
    assert_eq!(twice.as_deref(), Some(link_code::LINK_STATE));
}

/// The lock of the new device (the row the vault brought): the identity
/// waits for its secret, and the link is kept between the tries.
#[tokio::test]
async fn the_lock_of_the_new_device_is_opened_first() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, Some("4821")),
    );
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    until_state(&b, LinkState::Received).await;
    assert_eq!(
        b.receive(None, Vault::Join).await.err().map(|e| e.code).as_deref(),
        Some(code::LOCKED)
    );
    assert_eq!(
        b.receive(Some("0000"), Vault::Join)
            .await
            .err()
            .map(|e| e.code)
            .as_deref(),
        Some(code::WRONG_PASSWORD)
    );
    assert_eq!(
        b.poll().await.state,
        LinkState::Received,
        "kept for another try"
    );
    b.receive(Some("4821"), Vault::Join).await.expect("receive");
    assert!(new.me().is_some());
}

/// No relay: B publishes nothing and keeps nothing; A finds nothing.
#[tokio::test]
async fn without_the_relays_nothing_is_published() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    new.offline.store(true, Ordering::SeqCst);
    let e = new.linker().start(LinkPurpose::Account).await.err().map(|e| e.code);
    assert_eq!(e.as_deref(), Some(code::NO_RELAY));
    assert!(world.relay().codes.is_empty());
    assert_eq!(new.linker().poll().await.state, LinkState::Idle);
    old.offline.store(true, Ordering::SeqCst);
    let words = "abandon ability able about above absent absorb abstract";
    assert_eq!(
        old.linker()
            .resolve(words)
            .await
            .err()
            .map(|e| e.code)
            .as_deref(),
        Some(code::NO_RELAY)
    );
}

/// The vault of a device in these tests: what it is bound to, what it was
/// asked to enter, and whether its storage is within reach.
#[derive(Default)]
struct TestVault {
    bound: Option<SyncKeys>,
    entered: Mutex<Vec<SyncKeys>>,
    away: bool,
    /// The storage answers and holds another vault than the one sent.
    absent: bool,
    /// The vault is of Veydan Cloud under the passphrase v2: the nsec
    /// alone does not open it.
    v2: bool,
    /// How many times the sender was asked whether it is.
    asked: Mutex<usize>,
}

impl VaultEntry for TestVault {
    fn keys(&self) -> SeamFuture<'_, Option<SyncKeys>> {
        Box::pin(async move { Ok(self.bound.clone()) })
    }
    fn opens_by_nsec(&self) -> SeamFuture<'_, bool> {
        *guard(&self.asked) += 1;
        Box::pin(async move { Ok(!self.v2) })
    }
    fn enter<'a>(
        &'a self,
        nsec: &'a Zeroizing<[u8; 32]>,
        sync: &'a SyncKeys,
        _: Option<&'a PqCarried>,
        _: Option<&'a str>,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            assert_eq!(**nsec, NSEC, "the vault is entered with the nsec that came");
            if self.away {
                return fail(crate::escrow::words::VAULT_UNREACHABLE, "no such folder");
            }
            if self.absent {
                return fail(crate::escrow::words::VAULT_ABSENT, "vault id mismatch");
            }
            guard(&self.entered).push(sync.clone());
            Ok(())
        })
    }
}

fn linker_with(device: &Arc<Device>, world: &World, vault: Arc<TestVault>) -> Linker {
    Linker::new(device.clone(), device.clone(), Some(vault), Arc::default())
        .with(FAST, world.clock())
}

fn s3_vault() -> SyncKeys {
    SyncKeys {
        vault_id: "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c".into(),
        vmk: [0x77; 32],
        storage: veydan_recovery::Storage::S3 {
            endpoint: "https://s3.example.com".into(),
            region: "eu-central-1".into(),
            bucket: "notes".into(),
            prefix: "veydan".into(),
            access_key: "AKIAEXAMPLE".into(),
            secret_key: "s3-secret".into(),
            path_style: false,
        },
    }
}

/// The vault of A goes along with the nsec, with where it lives and the
/// access to it: B enters that very vault before it takes the identity.
#[tokio::test]
async fn the_vault_of_the_old_device_is_entered_on_the_new_one() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let of_a = Arc::new(TestVault {
        bound: Some(s3_vault()),
        ..TestVault::default()
    });
    let of_b = Arc::new(TestVault::default());
    let a = linker_with(&old, &world, of_a.clone());
    let b = linker_with(&new, &world, of_b.clone());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    until_state(&b, LinkState::Received).await;
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert!(done.vault_joined && done.done_sent);
    assert_eq!(*guard(&of_b.entered), [s3_vault()]);
    assert!(guard(&of_a.entered).is_empty());
    assert_eq!(new.me(), old.me());
}

/// The key of a vault under the passphrase v2 goes with the secret, in the
/// blob sealed to the one-time key, and the new device enters the vault;
/// a blob sealed by NIP-44 alone (an app that shows no one-time key, a
/// sender to be confirmed) carries `sync: null`. An account without a
/// secret sends its vault as before, and nothing is asked.
#[tokio::test]
async fn a_v2_vault_opens_after_a_link() {
    let cloud_vault = || SyncKeys {
        vault_id: "5a".repeat(16),
        vmk: [0x77; 32],
        storage: veydan_recovery::Storage::Cloud,
    };
    // With the messenger's side of the secret, as the app wires it.
    let pq_linker = |device: &Arc<Device>, world: &World, vault: Arc<TestVault>| {
        Linker::new(device.clone(), device.clone(), Some(vault), Arc::default())
            .with_pq(Some(device.clone()))
            .with(FAST, world.clock())
    };
    let of_a = || Arc::new(TestVault { bound: Some(cloud_vault()), v2: true, ..TestVault::default() });

    // Both devices of now, the sender holds the secret.
    let world = World::new();
    let (old, new) = (Device::new(&world, Some(NSEC), None), Device::new(&world, None, None));
    old.hold(1, PQS);
    let (vault_a, vault_b) = (of_a(), Arc::new(TestVault::default()));
    let a = pq_linker(&old, &world, vault_a.clone());
    let b = pq_linker(&new, &world, vault_b.clone());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    let sent = a.approve(None).await.expect("approve");
    assert!(sent.pq_sent && sent.sealed);
    until_state(&b, LinkState::Received).await;
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert!(done.vault_joined && done.pq_installed);
    assert_eq!(*guard(&vault_b.entered), [cloud_vault()], "the key came under the one-time key");
    assert_eq!(new.secret(), Some((1, PQS)));

    // An app from before the one-time key: version 1 under NIP-44, the
    // identity alone.
    let world = World::new();
    let old = Device::new(&world, Some(NSEC), None);
    old.hold(1, PQS);
    let a = pq_linker(&old, &world, of_a());
    let (t_pub, code, mut heard) = an_old_app_shows_a_code(&world);
    a.resolve(&code.words().join(" ")).await.expect("resolve");
    let sent = a.approve(None).await.expect("approve");
    assert!(!sent.pq_sent && !sent.sealed);
    let note = heard.recv().await.expect("the note");
    let blob = B64.decode(note.fields["blob"].as_str().expect("blob")).expect("base64");
    let payload = devicelink::open_with(&code, &unhex32(&t_pub).expect("t"), &blob, &FAST).expect("version 1");
    assert_eq!(payload.nsec, NSEC);
    assert_eq!(payload.sync, None, "the key of a v2 vault never goes under NIP-44 alone");

    // A sender that is itself to be confirmed has no secret to seal with.
    let world = World::new();
    let (old, new) = (Device::new(&world, Some(NSEC), None), Device::new(&world, None, None));
    world.relay().records.insert(key_of(&NSEC), (1, PQS));
    let vault_b = Arc::new(TestVault::default());
    let a = pq_linker(&old, &world, of_a());
    let b = pq_linker(&new, &world, vault_b.clone());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    let sent = a.approve(None).await.expect("approve");
    assert!(!sent.pq_sent && sent.needs_confirm);
    until_state(&b, LinkState::Received).await;
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert!(!done.vault_joined);
    assert!(guard(&vault_b.entered).is_empty());

    // The same sender over a vault the nsec still opens sends it.
    let world = World::new();
    let old = Device::new(&world, Some(NSEC), None);
    old.hold(1, PQS);
    let still_v1 = Arc::new(TestVault { bound: Some(cloud_vault()), ..TestVault::default() });
    let a = pq_linker(&old, &world, still_v1.clone());
    let (t_pub, code, mut heard) = an_old_app_shows_a_code(&world);
    a.resolve(&code.words().join(" ")).await.expect("resolve");
    a.approve(None).await.expect("approve");
    let note = heard.recv().await.expect("the note");
    let blob = B64.decode(note.fields["blob"].as_str().expect("blob")).expect("base64");
    let payload = devicelink::open_with(&code, &unhex32(&t_pub).expect("t"), &blob, &FAST).expect("version 1");
    assert_eq!(payload.sync, Some(cloud_vault()));
    assert_eq!(*guard(&still_v1.asked), 1);

    // An account without a secret: as before, and the sender is not asked.
    let world = World::new();
    let old = Device::new(&world, Some(NSEC), None);
    let unasked = of_a();
    let a = pq_linker(&old, &world, unasked.clone());
    let (t_pub, code, mut heard) = an_old_app_shows_a_code(&world);
    a.resolve(&code.words().join(" ")).await.expect("resolve");
    a.approve(None).await.expect("approve");
    let note = heard.recv().await.expect("the note");
    let blob = B64.decode(note.fields["blob"].as_str().expect("blob")).expect("base64");
    let payload = devicelink::open_with(&code, &unhex32(&t_pub).expect("t"), &blob, &FAST).expect("version 1");
    assert_eq!(payload.sync, Some(cloud_vault()));
    assert_eq!(*guard(&unasked.asked), 0);
}

/// A device bound to no vault sends none: the identity comes alone.
#[tokio::test]
async fn a_device_without_a_vault_sends_the_identity_alone() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let of_b = Arc::new(TestVault::default());
    let a = linker_with(&old, &world, Arc::new(TestVault::default()));
    let b = linker_with(&new, &world, of_b.clone());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    until_state(&b, LinkState::Received).await;
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert!(!done.vault_joined);
    assert!(guard(&of_b.entered).is_empty());
    assert_eq!(new.me(), old.me());
}

/// A storage the new device cannot reach is said, the link is kept, and
/// the person goes on without the vault: the identity alone.
#[tokio::test]
async fn a_storage_out_of_reach_keeps_the_link_until_the_person_goes_on_without_it() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let of_a = Arc::new(TestVault {
        bound: Some(s3_vault()),
        ..TestVault::default()
    });
    let of_b = Arc::new(TestVault {
        away: true,
        ..TestVault::default()
    });
    let a = linker_with(&old, &world, of_a);
    let b = linker_with(&new, &world, of_b.clone());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    until_state(&b, LinkState::Received).await;
    assert_eq!(
        b.receive(None, Vault::Join).await.err().map(|e| e.code).as_deref(),
        Some(crate::escrow::words::VAULT_UNREACHABLE)
    );
    assert_eq!(new.me(), None, "nothing was taken over");
    assert_eq!(b.poll().await.state, LinkState::Received, "the link is kept");
    let done = b.receive(None, Vault::Skip).await.expect("receive");
    assert!(!done.vault_joined && done.done_sent);
    assert_eq!(new.me(), old.me());
}

/// The storage of the account answers and holds another vault than the
/// one the old device sent (§7, «Хранилища из escrow нет в облаке
/// аккаунта»): the account comes without it at once, nothing to go on
/// without by hand, and the new device joins what the storage holds later.
#[tokio::test]
async fn a_vault_the_storage_does_not_hold_lets_the_account_come_without_it() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let of_a = Arc::new(TestVault {
        bound: Some(s3_vault()),
        ..TestVault::default()
    });
    let of_b = Arc::new(TestVault {
        absent: true,
        ..TestVault::default()
    });
    let a = linker_with(&old, &world, of_a);
    let b = linker_with(&new, &world, of_b.clone());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    until_state(&b, LinkState::Received).await;
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert!(!done.vault_joined && done.done_sent);
    assert!(guard(&of_b.entered).is_empty());
    assert_eq!(new.me(), old.me());
}

/// What A types: the words of the list, or a link; anything else is said so.
#[tokio::test]
async fn what_is_typed_is_checked() {
    let world = World::new();
    let a = Device::new(&world, Some(NSEC), None).linker();
    for (input, word) in [
        ("abandon about", link_code::LINK_CODE),
        (
            "abandon about zoo zone zero yellow year veydan",
            link_code::LINK_CODE,
        ),
        ("veydan://link/xx/abandon", link_code::LINK_CODE),
        (
            "abandon ability able about above absent absorb abstract",
            link_code::LINK_NOT_FOUND,
        ),
    ] {
        assert_eq!(
            a.resolve(input).await.err().map(|e| e.code).as_deref(),
            Some(word),
            "{input}"
        );
    }
    assert_eq!(
        a.approve(None).await.err().map(|e| e.code).as_deref(),
        Some(link_code::LINK_STATE)
    );
    assert!(a.cancel().await.is_ok());
    assert_eq!(unhex32(&"ab".repeat(32)), Some([0xab; 32]));
    assert_eq!(unhex32(&"AB".repeat(32)), None);
}

/// «Не совпадает» on A after it sent (a late change of mind): the wrap goes.
#[tokio::test]
async fn a_cancel_deletes_what_was_sent() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    a.cancel().await.expect("cancel");
    assert_eq!(world.wraps_to(&shown.t_pub), 0);
    b.cancel().await.expect("cancel");
    assert_eq!(b.poll().await.state, LinkState::Idle);
    assert!(world.relay().codes.iter().all(|c| c.deleted));
}

/// The timer of B's listener runs out: T and the code go at once, and a
/// timer of an earlier start changes nothing.
#[tokio::test]
async fn the_end_of_the_listening_wipes_t() {
    let world = World::new();
    let b = Device::new(&world, None, None).linker();
    b.start(LinkPurpose::Account).await.expect("start");
    let round = *guard(&b.sessions.rounds);
    b.expire(Some(round + 1)).await;
    assert_eq!(b.poll().await.state, LinkState::Waiting, "another round");
    b.expire(Some(round)).await;
    assert!(guard(&b.sessions.new_side).is_none());
    assert!(world.relay().codes.iter().all(|c| c.deleted));
    assert_eq!(b.poll().await.state, LinkState::Expired);
    // «Новый код»: a new start forgets the expired one.
    b.start(LinkPurpose::Account).await.expect("again");
    assert_eq!(b.poll().await.state, LinkState::Waiting);
    b.cancel().await.expect("cancel");
    assert_eq!(b.poll().await.state, LinkState::Idle);
}

/// A finds the code late: it may send only until the code's own end on
/// the relays, not ten minutes from its own clock.
#[tokio::test]
async fn a_code_found_late_keeps_its_own_end() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    world.later(500);
    let found = a.resolve(&shown.words.join(" ")).await.expect("resolve");
    assert_eq!(
        found.expires_at, shown.expires_at,
        "the code's end, not now + 600"
    );
    world.later(150);
    assert_eq!(
        a.approve(None).await.err().map(|e| e.code).as_deref(),
        Some(link_code::LINK_EXPIRED)
    );
    assert_eq!(world.wraps_to(&shown.t_pub), 0, "nothing went");
}

/// The link typed by hand with the scheme in capitals still opens.
#[tokio::test]
async fn the_scheme_of_a_link_is_read_in_any_case() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    let rest = &shown.uri[LINK_URI_PREFIX.len()..];
    for typed in [format!("VEYDAN://LINK/{rest}"), shown.uri.to_uppercase()] {
        let found = a.resolve(&typed).await.expect("resolve");
        assert_eq!(found.t_pub, shown.t_pub, "{typed}");
        assert_eq!(found.fingerprint, shown.fingerprint);
    }
    a.approve(None).await.expect("approve");
    until_state(&b, LinkState::Received).await;
}

// ── The post-quantum secret of the account (internal/pq-plan.md, D16) ────

fn key_of(nsec: &[u8; 32]) -> String {
    hex(&rk::npub_of(nsec).expect("key"))
}

/// The notes that ended links of the account `me`: sealed to its key or not.
fn done_notes(world: &World, me: &str) -> Vec<bool> {
    world
        .relay()
        .own
        .iter()
        .filter(|o| o.me == me && o.note.t == T_DEVICE_LINK_DONE)
        .map(|o| o.sealed)
        .collect()
}

/// An app from before the one-time key shows a code: T alone, an event
/// with an empty content, a listener that opens NIP-44 only.
fn an_old_app_shows_a_code(world: &World) -> (String, LinkCode, mpsc::Receiver<Note>) {
    let t = TempKey::generate().expect("T");
    let t_pub = hex(&rk::npub_of(t.secret_bytes()).expect("key"));
    let code = LinkCode::generate().expect("code");
    let (tx, rx) = mpsc::channel(8);
    let mut relay = world.relay();
    relay.ids += 1;
    let id = format!("{:064x}", relay.ids);
    relay.codes.push(Code {
        id,
        d: code.d_tag(),
        t_pub: t_pub.clone(),
        offer: LinkOffer::Old,
        created_at: NOW,
        expires_at: NOW + LINK_TTL_SECS,
        deleted: false,
    });
    relay.listeners.insert(t_pub.clone(), Listener { tx, kem: None });
    (t_pub, code, rx)
}

/// Both devices of now, the account with the secret: the account goes as
/// version 2 with the secret in a wrap sealed to the one-time key, the new
/// device has both before it says it is in, and says so under the key of
/// the account.
#[tokio::test]
async fn a_new_device_takes_the_secret_with_the_account() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    old.hold(1, PQS);
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    assert_eq!(shown.purpose, LinkPurpose::Account);
    let found = a.resolve(&shown.words.join(" ")).await.expect("resolve");
    assert_eq!((found.purpose, found.sealed), (LinkPurpose::Account, true));
    let sent = a.approve(None).await.expect("approve");
    assert_eq!(
        (sent.purpose, sent.pq_sent, sent.sealed, sent.needs_confirm),
        (LinkPurpose::Account, true, true, false)
    );
    {
        let relay = world.relay();
        assert!(relay.wraps[0].sealed_to.is_some());
        assert_eq!(relay.wraps[0].sealed_to, relay.listeners[&shown.t_pub].kem);
    }
    let got = until_state(&b, LinkState::Received).await;
    assert!(got.carries_pq);
    assert_eq!(got.purpose, Some(LinkPurpose::Account));
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert_eq!(
        (done.pq_installed, done.pq_refused.clone(), done.unconfirmed),
        (true, None, None)
    );
    assert_eq!(new.me(), old.me());
    assert_eq!(new.secret(), Some((1, PQS)), "the secret came with the account");
    assert_eq!(done_notes(&world, &key_of(&NSEC)), [true]);
    until("the wrap deleted", || world.wraps_to(&shown.t_pub) == 0).await;
}

/// An old app as the new device: its code names no key, so the account
/// goes as version 1 in a NIP-44 wrap, which that app opens as it always
/// did; the secret stays, and the page of the sender learns that the new
/// device will have to be confirmed.
#[tokio::test]
async fn an_old_app_gets_the_account_as_before() {
    for holds in [true, false] {
        let world = World::new();
        let old = Device::new(&world, Some(NSEC), None);
        if holds {
            old.hold(1, PQS);
        }
        let a = old.linker();
        let (t_pub, code, mut heard) = an_old_app_shows_a_code(&world);
        let words = code.words().join(" ");
        let found = a.resolve(&words).await.expect("resolve");
        assert_eq!((found.purpose, found.sealed), (LinkPurpose::Account, false));
        let sent = a.approve(None).await.expect("approve");
        assert_eq!(
            (sent.pq_sent, sent.sealed, sent.needs_confirm),
            (false, false, holds)
        );
        assert_eq!(world.relay().wraps[0].sealed_to, None);
        let note = heard.recv().await.expect("the note");
        assert!(!note.hybrid);
        let blob = B64
            .decode(note.fields["blob"].as_str().expect("blob"))
            .expect("base64");
        // The reader of an app from before version 2.
        let t = unhex32(&t_pub).expect("t");
        let payload = devicelink::open_with(&code, &t, &blob, &FAST).expect("version 1");
        assert_eq!(payload.nsec, NSEC);
        // That app says it is in by a NIP-44 note, which the sender reads.
        let theirs = Device::new(&world, Some(NSEC), None);
        theirs.send_done(&t_pub, false).await.expect("done");
        until("the wrap deleted", || world.wraps_to(&t_pub) == 0).await;
    }
}

/// An old app as the sender: version 1 in a NIP-44 wrap to T. The account
/// is taken; when it has a secret the device is left to be confirmed, and
/// what it says at the end is a note the old app reads.
#[tokio::test]
async fn an_account_from_an_old_app_leaves_the_device_to_be_confirmed() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    // The account has a secret (another device of it made one); the app
    // that sends is from before it.
    world.relay().records.insert(key_of(&NSEC), (1, PQS));
    old.old_app.store(true, Ordering::SeqCst);
    let b = new.linker();
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    let t_pub = unhex32(&shown.t_pub).expect("t");
    let code = LinkCode::parse(&shown.words.join(" ")).expect("code");
    let blob = devicelink::seal_with(&code, &t_pub, &account_of(NSEC, None).to_v1(), &FAST, [7; 24])
        .expect("seal");
    let mut fields = Map::new();
    fields.insert("blob".into(), Value::String(B64.encode(&blob)));
    let mut note = Note::new(T_DEVICE_LINK, fields);
    note.expires_at = Some(shown.expires_at);
    old.send_to_key(note, &shown.t_pub).await.expect("sent");
    let got = until_state(&b, LinkState::Received).await;
    assert!(!got.carries_pq);
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert_eq!((done.pq_installed, done.pq_refused.clone()), (false, None));
    assert_eq!(
        done.unconfirmed,
        Some(1),
        "the link is done and says that the protection is not"
    );
    assert_eq!(new.me(), old.me());
    assert_eq!(new.secret(), None);
    assert!(
        matches!(new.held().await, Ok(PqHeld::Unconfirmed { .. })),
        "the account has a secret this device lacks"
    );
    assert_eq!(done_notes(&world, &key_of(&NSEC)), [false]);
    assert!(
        old.await_done(&shown.t_pub, shown.expires_at).await.expect("await"),
        "the old app heard that the device is in"
    );
}

/// A sender of now that has no secret to give: an account without one, or
/// a device that is itself to be confirmed. Version 1 goes, sealed to the
/// one-time key all the same; the new device ends as the sender is, and
/// both read the note that ends the link.
#[tokio::test]
async fn a_sender_without_the_secret_sends_the_account_alone() {
    // The relays silent for the new device: neither «to be confirmed» nor
    // «no protection» is told (seventh review, S17).
    {
        let world = World::new();
        let (old, new) = (Device::new(&world, Some(NSEC), None), Device::new(&world, None, None));
        world.relay().records.insert(key_of(&NSEC), (1, PQS));
        new.silent.store(true, Ordering::SeqCst);
        let (a, b) = (old.linker(), new.linker());
        let shown = b.start(LinkPurpose::Account).await.expect("start");
        a.resolve(&shown.uri).await.expect("resolve");
        a.approve(None).await.expect("approve");
        until_state(&b, LinkState::Received).await;
        let done = b.receive(None, Vault::Join).await.expect("receive");
        assert_eq!((done.unconfirmed, done.unconfirmed_unknown), (None, true));
    }
    for account_has_one in [false, true] {
        let world = World::new();
        let (old, new) = (
            Device::new(&world, Some(NSEC), None),
            Device::new(&world, None, None),
        );
        if account_has_one {
            world.relay().records.insert(key_of(&NSEC), (1, PQS));
        }
        let (a, b) = (old.linker(), new.linker());
        let shown = b.start(LinkPurpose::Account).await.expect("start");
        a.resolve(&shown.uri).await.expect("resolve");
        let sent = a.approve(None).await.expect("approve");
        assert_eq!(
            (sent.pq_sent, sent.sealed, sent.needs_confirm),
            (false, true, account_has_one)
        );
        let got = until_state(&b, LinkState::Received).await;
        assert!(!got.carries_pq);
        let done = b.receive(None, Vault::Join).await.expect("receive");
        assert_eq!((done.pq_installed, done.pq_refused.clone()), (false, None));
        assert_eq!(done.unconfirmed, account_has_one.then_some(1));
        assert!(!done.unconfirmed_unknown);
        assert_eq!(new.me(), old.me());
        assert_eq!(new.secret(), None);
        assert_eq!(
            matches!(new.held().await, Ok(PqHeld::Unconfirmed { .. })),
            account_has_one
        );
        assert_eq!(done_notes(&world, &key_of(&NSEC)), [false]);
        until("the wrap deleted", || world.wraps_to(&shown.t_pub) == 0).await;
    }
}

/// An event of the code this build does not read (a later version of its
/// content): nothing is guessed and nothing is sent.
#[tokio::test]
async fn a_code_of_a_newer_app_is_not_answered() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    old.hold(1, PQS);
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    world.relay().codes[0].offer = LinkOffer::Unreadable;
    for input in [shown.uri.clone(), shown.words.join(" ")] {
        assert_eq!(
            a.resolve(&input).await.err().map(|e| e.code).as_deref(),
            Some(link_code::LINK_UPDATE_NEEDED)
        );
        assert_eq!(
            a.approve(None).await.err().map(|e| e.code).as_deref(),
            Some(link_code::LINK_STATE)
        );
    }
    assert_eq!(world.wraps_to(&shown.t_pub), 0, "nothing went");
}

/// A secret is taken only from a wrap sealed to the one-time key of this
/// device: the same blob in a NIP-44 wrap brings the account without it,
/// and a wrap sealed to another key does not reach the device at all.
#[tokio::test]
async fn a_secret_in_a_wrap_not_sealed_to_the_device_is_not_taken() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    old.hold(1, PQS);
    let b = new.linker();
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    let t_pub = unhex32(&shown.t_pub).expect("t");
    let code = LinkCode::parse(&shown.words.join(" ")).expect("code");
    let blob = devicelink::seal_v2_with(
        &code,
        &t_pub,
        &LinkV2::Account(account_of(NSEC, Some((1, PQS)))),
        &FAST,
    )
    .expect("seal");
    let mut fields = Map::new();
    fields.insert("blob".into(), Value::String(B64.encode(&blob)));
    let mut note = Note::new(T_DEVICE_LINK, fields);
    note.expires_at = Some(shown.expires_at);
    // Sealed to a key that is not the device's: not heard.
    old.send_to_key_sealed(note.clone(), &shown.t_pub, &kem_of(&[0x68; 32]))
        .await
        .expect("sent");
    heard_through(&world, &shown.t_pub).await;
    assert_eq!(b.poll().await.state, LinkState::Waiting);
    // In a NIP-44 wrap: the account, not the secret.
    old.send_to_key(note, &shown.t_pub).await.expect("sent");
    let got = until_state(&b, LinkState::Received).await;
    assert!(!got.carries_pq);
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert!(!done.pq_installed);
    assert_eq!(done.pq_refused.as_deref(), Some(pq_code::UNSEALED));
    assert_eq!(new.me(), old.me());
    assert_eq!(new.secret(), None);
    assert_eq!(done_notes(&world, &key_of(&NSEC)), [false]);
}

/// A secret that is not the one the record of the account names: the
/// account is taken, the secret is not, the page is told why, and the
/// device says it is in by a note the sender reads.
#[tokio::test]
async fn a_secret_the_record_disowns_leaves_the_account_and_says_so() {
    for (record, word) in [
        ((2, PQS_NEXT), pq_code::STALE),
        ((1, PQS_NEXT), pq_code::CONFLICT),
    ] {
        let world = World::new();
        let (old, new) = (
            Device::new(&world, Some(NSEC), None),
            Device::new(&world, None, None),
        );
        // The sender has not heard of the reset made elsewhere.
        *guard(&old.pq) = Some((1, PQS));
        old.unaware.store(true, Ordering::SeqCst);
        world.relay().records.insert(key_of(&NSEC), record);
        let (a, b) = (old.linker(), new.linker());
        let shown = b.start(LinkPurpose::Account).await.expect("start");
        a.resolve(&shown.uri).await.expect("resolve");
        assert!(a.approve(None).await.expect("approve").pq_sent);
        until_state(&b, LinkState::Received).await;
        let done = b.receive(None, Vault::Join).await.expect("receive");
        assert!(!done.pq_installed);
        assert_eq!(done.pq_refused.as_deref(), Some(word));
        assert_eq!(done.unconfirmed, Some(record.0), "the generation of the record is named");
        assert_eq!(new.me(), old.me(), "the account is in place");
        assert_eq!(new.secret(), None);
        assert!(matches!(new.held().await, Ok(PqHeld::Unconfirmed { .. })));
        assert_eq!(done_notes(&world, &key_of(&NSEC)), [false]);
        until("the wrap deleted", || world.wraps_to(&shown.t_pub) == 0).await;
    }
}

/// «Подтвердить это устройство»: a device that has the account asks, a
/// device that holds the secret answers with the secret alone, and the
/// asking one holds it at the end.
#[tokio::test]
async fn a_device_is_confirmed_by_another_of_the_account() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), Some("4821")),
        Device::new(&world, Some(NSEC), None),
    );
    old.hold(1, PQS);
    assert!(matches!(new.held().await, Ok(PqHeld::Unconfirmed { .. })));
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Confirm).await.expect("start");
    assert_eq!(shown.purpose, LinkPurpose::Confirm);
    let found = a.resolve(&shown.words.join(" ")).await.expect("resolve");
    assert_eq!((found.purpose, found.sealed), (LinkPurpose::Confirm, true));
    assert_eq!(found.fingerprint, shown.fingerprint);
    // The lock of the device that gives the secret guards it as the nsec.
    assert_eq!(
        a.approve(None).await.err().map(|e| e.code).as_deref(),
        Some(code::WRONG_PASSWORD)
    );
    assert_eq!(world.wraps_to(&shown.t_pub), 0);
    let sent = a.approve(Some("4821")).await.expect("approve");
    assert_eq!(
        (sent.purpose, sent.pq_sent, sent.sealed, sent.needs_confirm),
        (LinkPurpose::Confirm, true, true, false)
    );
    {
        // What went is a confirmation: the reader of version 1 finds no
        // account in it.
        let relay = world.relay();
        let blob = B64
            .decode(relay.wraps[0].note.fields["blob"].as_str().expect("blob"))
            .expect("base64");
        let t = unhex32(&shown.t_pub).expect("t");
        let code = LinkCode::parse(&shown.words.join(" ")).expect("code");
        assert!(devicelink::open_with(&code, &t, &blob, &FAST).is_err());
        assert!(matches!(
            devicelink::open_any_with(&code, &t, &blob, &FAST),
            Ok(Opened::V2(LinkV2::Confirm(_)))
        ));
    }
    let got = until_state(&b, LinkState::Received).await;
    assert_eq!(got.npub, new.me());
    assert!(got.carries_pq);
    let done = b.receive(None, Vault::Join).await.expect("receive");
    assert_eq!(
        (done.pq_installed, done.pq_refused.clone(), done.vault_joined),
        (true, None, false)
    );
    assert_eq!(new.secret(), Some((1, PQS)));
    assert_eq!(b.poll().await.state, LinkState::Idle);
    assert_eq!(done_notes(&world, &key_of(&NSEC)), [true]);
    until("the wrap deleted", || world.wraps_to(&shown.t_pub) == 0).await;
    assert!(world.relay().codes.iter().all(|c| c.deleted));
}

/// A confirmation of another account, or one that names this account and
/// was sealed by another, is not taken: the device goes on waiting and the
/// page can say what came.
#[tokio::test]
async fn a_confirmation_of_another_account_is_refused() {
    let world = World::new();
    let (stranger, new) = (
        Device::new(&world, Some(OTHER), None),
        Device::new(&world, Some(NSEC), None),
    );
    stranger.hold(1, PQS_NEXT);
    world.relay().records.insert(key_of(&NSEC), (1, PQS));
    let (a, b) = (stranger.linker(), new.linker());
    let shown = b.start(LinkPurpose::Confirm).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    heard_through(&world, &shown.t_pub).await;
    let poll = b.poll().await;
    assert_eq!(poll.state, LinkState::Waiting);
    assert_eq!(poll.refused.as_deref(), Some(link_code::LINK_OTHER_ACCOUNT));

    // The blob names this account; the seal is another account's.
    let t_pub = unhex32(&shown.t_pub).expect("t");
    let code = LinkCode::parse(&shown.words.join(" ")).expect("code");
    let confirm = LinkV2::Confirm(ConfirmLink {
        npub: rk::npub_of(&NSEC).expect("key"),
        created_at: NOW,
        pq: PqSecret::new(1, PQS).expect("a generation"),
    });
    let blob = devicelink::seal_v2_with(&code, &t_pub, &confirm, &FAST).expect("seal");
    deliver(&world, &shown.t_pub, link_note(&blob, &OTHER, true)).await;
    heard_through(&world, &shown.t_pub).await;
    let poll = b.poll().await;
    assert_eq!(poll.state, LinkState::Waiting);
    assert_eq!(poll.refused.as_deref(), Some(link_code::LINK_OTHER_ACCOUNT));
    // The right account in a wrap not sealed to the device: not taken.
    deliver(&world, &shown.t_pub, link_note(&blob, &NSEC, false)).await;
    heard_through(&world, &shown.t_pub).await;
    assert_eq!(b.poll().await.refused.as_deref(), Some(pq_code::UNSEALED));
    assert_eq!(new.secret(), None, "nothing was taken");
    // And the same from the account itself, sealed: taken.
    deliver(&world, &shown.t_pub, link_note(&blob, &NSEC, true)).await;
    until_state(&b, LinkState::Received).await;
    assert!(b.receive(None, Vault::Join).await.expect("receive").pq_installed);
    assert_eq!(new.secret(), Some((1, PQS)));
}

/// A confirmation has no fallback: a device that has no secret to give
/// sends nothing, and what is not a confirmation is not taken for one.
#[tokio::test]
async fn a_confirmation_is_given_only_by_a_device_that_holds_the_secret() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, Some(NSEC), None),
    );
    let (a, b) = (old.linker(), new.linker());
    let shown = b.start(LinkPurpose::Confirm).await.expect("start");
    // The account has no secret at all.
    a.resolve(&shown.uri).await.expect("resolve");
    assert_eq!(
        a.approve(None).await.err().map(|e| e.code).as_deref(),
        Some(pq_code::OFF)
    );
    // It has one, and the device that was asked is itself without it.
    world.relay().records.insert(key_of(&NSEC), (1, PQS));
    assert_eq!(
        a.approve(None).await.err().map(|e| e.code).as_deref(),
        Some(pq_code::NEEDS_CONFIRM)
    );
    assert_eq!(world.wraps_to(&shown.t_pub), 0, "nothing went");

    // An old app that was given the words sends what it knows, an account
    // of version 1: not what this device waits for.
    let t_pub = unhex32(&shown.t_pub).expect("t");
    let code = LinkCode::parse(&shown.words.join(" ")).expect("code");
    let v1 = devicelink::seal_with(&code, &t_pub, &account_of(NSEC, None).to_v1(), &FAST, [5; 24])
        .expect("seal");
    deliver(&world, &shown.t_pub, link_note(&v1, &NSEC, false)).await;
    heard_through(&world, &shown.t_pub).await;
    let poll = b.poll().await;
    assert_eq!(poll.state, LinkState::Waiting);
    assert_eq!(poll.refused.as_deref(), Some(link_code::LINK_KIND));
    assert_eq!(new.secret(), None);

    // The other way round: a confirmation to a device that waits for an
    // account.
    let fresh = Device::new(&world, None, None);
    let c = fresh.linker();
    let shown = c.start(LinkPurpose::Account).await.expect("start");
    let t_pub = unhex32(&shown.t_pub).expect("t");
    let code = LinkCode::parse(&shown.words.join(" ")).expect("code");
    let confirm = LinkV2::Confirm(ConfirmLink {
        npub: rk::npub_of(&NSEC).expect("key"),
        created_at: NOW,
        pq: PqSecret::new(1, PQS).expect("a generation"),
    });
    let blob = devicelink::seal_v2_with(&code, &t_pub, &confirm, &FAST).expect("seal");
    deliver(&world, &shown.t_pub, link_note(&blob, &NSEC, true)).await;
    heard_through(&world, &shown.t_pub).await;
    let poll = c.poll().await;
    assert_eq!(poll.state, LinkState::Waiting);
    assert_eq!(poll.refused.as_deref(), Some(link_code::LINK_KIND));
    assert!(fresh.me().is_none());
}

/// A confirmation the record of the account disowns ends the link with
/// its word and changes nothing on the device.
#[tokio::test]
async fn a_stale_or_conflicting_confirmation_says_so() {
    for (record, word) in [
        ((2, PQS_NEXT), pq_code::STALE),
        ((1, PQS_NEXT), pq_code::CONFLICT),
    ] {
        let world = World::new();
        let (old, new) = (
            Device::new(&world, Some(NSEC), None),
            Device::new(&world, Some(NSEC), None),
        );
        *guard(&old.pq) = Some((1, PQS));
        old.unaware.store(true, Ordering::SeqCst);
        world.relay().records.insert(key_of(&NSEC), record);
        let (a, b) = (old.linker(), new.linker());
        let shown = b.start(LinkPurpose::Confirm).await.expect("start");
        a.resolve(&shown.uri).await.expect("resolve");
        a.approve(None).await.expect("approve");
        until_state(&b, LinkState::Received).await;
        let refused = b.receive(None, Vault::Join).await.expect_err("refused");
        assert_eq!(refused.code, word);
        assert!(
            refused
                .message
                .contains(&format!("the record of the account is at generation {}", record.0)),
            "{}",
            refused.message
        );
        assert_eq!(new.secret(), None, "nothing was changed");
        assert_eq!(b.poll().await.state, LinkState::Idle, "the link is over");
        // The sender is told all the same, by a note it reads whatever
        // secret it holds, and takes its wrap away.
        assert_eq!(done_notes(&world, &key_of(&NSEC)), [false]);
        until("the wrap deleted", || world.wraps_to(&shown.t_pub) == 0).await;
    }
}

/// A confirmation is asked by a device that has an account, in a product
/// whose messenger keeps the secret.
#[tokio::test]
async fn a_confirmation_needs_an_account_on_the_device() {
    let world = World::new();
    let empty = Device::new(&world, None, None);
    assert_eq!(
        empty
            .linker()
            .start(LinkPurpose::Confirm)
            .await
            .err()
            .map(|e| e.code)
            .as_deref(),
        Some(code::NO_IDENTITY)
    );
    let mine = Device::new(&world, Some(NSEC), None);
    let bare = Linker::new(mine.clone(), mine.clone(), None, Arc::default())
        .with(FAST, world.clock());
    assert_eq!(
        bare.start(LinkPurpose::Confirm)
            .await
            .err()
            .map(|e| e.code)
            .as_deref(),
        Some(code::NOT_SUPPORTED)
    );
    assert!(world.relay().codes.is_empty(), "nothing was published");
}

/// The post-quantum secret never leaves in a NIP-44 wrap: the function
/// that builds every note of a link refuses a blob that carries it when
/// the other device named no one-time key, and nothing reaches the relays.
#[tokio::test]
async fn a_blob_with_the_secret_is_never_built_for_a_nip44_wrap() {
    let world = World::new();
    let old = Device::new(&world, Some(NSEC), None);
    old.hold(1, PQS);
    let a = old.linker();
    let t_pub = rk::npub_of(&[0x66; 32]).expect("key");
    let code = LinkCode::generate().expect("code");
    let end = NOW + LINK_TTL_SECS;
    let with_secret = || Blob::V2(LinkV2::Account(account_of(NSEC, Some((1, PQS)))));
    let confirm = || {
        Blob::V2(LinkV2::Confirm(ConfirmLink {
            npub: rk::npub_of(&NSEC).expect("key"),
            created_at: NOW,
            pq: PqSecret::new(1, PQS).expect("a generation"),
        }))
    };
    for blob in [with_secret(), confirm()] {
        assert!(blob.carries_pq());
        let refused = a.send_blob(blob, &code, &t_pub, None, end).await;
        assert_eq!(refused.err().map(|e| e.code).as_deref(), Some(pq_code::UNSEALED));
    }
    assert!(world.relay().wraps.is_empty(), "nothing was sent");
    // The same blobs go when a one-time key is named, sealed to it; and an
    // account without the secret goes either way.
    let kem = kem_of(&[0x67; 32]);
    for blob in [with_secret(), confirm()] {
        a.send_blob(blob, &code, &t_pub, Some(&kem), end).await.expect("sent");
    }
    let alone = || Blob::V2(LinkV2::Account(account_of(NSEC, None)));
    assert!(!alone().carries_pq());
    a.send_blob(alone(), &code, &t_pub, None, end).await.expect("sent");
    a.send_blob(Blob::V1(account_of(NSEC, None).to_v1()), &code, &t_pub, None, end)
        .await
        .expect("sent");
    let sealed: Vec<bool> = world.relay().wraps.iter().map(|w| w.sealed_to.is_some()).collect();
    assert_eq!(sealed, [true, true, false, false]);

    // And through the flow: a code event of an old app (no key) under a
    // request to confirm cannot exist, but if the offer were stripped of
    // its key the confirmation would not be built either.
    let (_, code, _heard) = an_old_app_shows_a_code(&world);
    a.resolve(&code.words().join(" ")).await.expect("resolve");
    let sent = a.approve(None).await.expect("approve");
    assert_eq!((sent.pq_sent, sent.sealed), (false, false), "version 1 to an old app");
}

async fn until_sent(a: &Linker, want: SentState) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if a.poll().await.sent == Some(want) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("what was sent never became {want:?}: {:?}", a.poll().await.sent);
}

/// The device that sends says the other one is in only on its word,
/// `device.link.done` (QA 2026-12-10, D8): «waiting» while nothing came
/// back, «taken» once the other device took it; a device closed after the
/// words were compared leaves it «unanswered» when the wrap ends, and the
/// sender does not say it signed in.
#[tokio::test]
async fn the_sender_says_the_other_device_is_in_only_on_its_word() {
    let world = World::new();
    let (old, new) = (
        Device::new(&world, Some(NSEC), None),
        Device::new(&world, None, None),
    );
    let (a, b) = (old.linker(), new.linker());
    assert_eq!(a.poll().await.sent, None, "nothing was sent yet");
    let shown = b.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    a.approve(None).await.expect("approve");
    assert_eq!(a.poll().await.sent, Some(SentState::Waiting));
    until_state(&b, LinkState::Received).await;
    b.receive(None, Vault::Join).await.expect("receive");
    until_sent(&a, SentState::Taken).await;

    // The next device is closed once the words were compared: nothing comes back.
    let closed = Device::new(&world, None, None);
    let c = closed.linker();
    let shown = c.start(LinkPurpose::Account).await.expect("start");
    a.resolve(&shown.uri).await.expect("resolve");
    assert_eq!(a.poll().await.sent, None, "a new code found forgets what became of the last one");
    a.approve(None).await.expect("approve");
    assert_eq!(a.poll().await.sent, Some(SentState::Waiting));
    drop(c);
    world.later(LINK_TTL_SECS + 1);
    until_sent(&a, SentState::Unanswered).await;
}

/// «Подтвердите это устройство» in the app (task 11 of the review of
/// 2026-12-12): a device that has the account starts the link of the
/// account, and it is confirmed only when the secret came — from a sender
/// that holds it. From a sender that is itself to be confirmed the account
/// comes alone: the sender is told the key did not go (`needs_confirm`,
/// sealed: the other device is of now), the new one that it is still to
/// be confirmed (`unconfirmed`), and nothing says it is confirmed.
#[tokio::test]
async fn a_device_signed_in_already_is_confirmed_by_a_link_only_when_the_key_comes() {
    for sender_holds in [true, false] {
        let world = World::new();
        let (old, new) = (
            Device::new(&world, Some(NSEC), None),
            Device::new(&world, Some(NSEC), None),
        );
        if sender_holds {
            old.hold(1, PQS);
        } else {
            // Another device made the secret; neither of these holds it.
            world.relay().records.insert(key_of(&NSEC), (1, PQS));
        }
        assert!(matches!(new.held().await, Ok(PqHeld::Unconfirmed { record_generation: 1 })));
        let (a, b) = (old.linker(), new.linker());
        assert!(b.confirms_here(LinkPurpose::Account).await, "a device with the account is being confirmed");
        let shown = b.start(LinkPurpose::Account).await.expect("start");
        let found = a.resolve(&shown.uri).await.expect("resolve");
        assert_eq!((found.purpose, found.sealed), (LinkPurpose::Account, true));
        let sent = a.approve(None).await.expect("approve");
        assert_eq!(
            (sent.pq_sent, sent.sealed, sent.needs_confirm),
            (sender_holds, true, !sender_holds),
            "the sender's page knows whether the key went"
        );
        let got = until_state(&b, LinkState::Received).await;
        assert_eq!(got.carries_pq, sender_holds);
        let done = b.receive(None, Vault::Join).await.expect("receive");
        assert_eq!(new.me(), old.me(), "the account is the same");
        assert_eq!(done.pq_refused, None);
        assert!(!done.unconfirmed_unknown);
        if sender_holds {
            assert_eq!((done.pq_installed, done.unconfirmed), (true, None));
            assert_eq!(new.secret(), Some((1, PQS)));
        } else {
            assert_eq!(
                (done.pq_installed, done.unconfirmed),
                (false, Some(1)),
                "the page is told the device is still to be confirmed"
            );
            assert_eq!(new.secret(), None);
            assert!(matches!(new.held().await, Ok(PqHeld::Unconfirmed { .. })));
        }
    }
}

/// Which start of a link is a confirmation of this device (AL-1): a
/// confirmation, and a link of the account on a device that has the
/// account; a device without one takes an account and confirms nothing,
/// and so does a product whose messenger keeps no secret.
#[tokio::test]
async fn a_link_confirms_the_device_that_has_the_account() {
    let world = World::new();
    let (signed_in, fresh) = (Device::new(&world, Some(NSEC), None), Device::new(&world, None, None));
    assert!(signed_in.linker().confirms_here(LinkPurpose::Account).await);
    assert!(signed_in.linker().confirms_here(LinkPurpose::Confirm).await);
    assert!(!fresh.linker().confirms_here(LinkPurpose::Account).await);
    let without_pq = Linker::new(signed_in.clone(), signed_in.clone(), None, Arc::default());
    assert!(!without_pq.confirms_here(LinkPurpose::Account).await);
}

/// The command the page calls (`cloud_link_start`, no purpose: the link of
/// the account) notes the confirmation under way on a device that has the
/// account, on its data file, until the end of the code and of what comes
/// to it; a cancel ends it. A device without an account notes nothing.
/// The seams are the fakes of the messenger; the command, the linker and
/// the setting are the app's (the guard of the escrow reads the same
/// setting, `reissue::tests::a_link_confirmation_reads_no_escrow`).
#[tokio::test]
async fn the_start_of_a_link_on_a_device_with_the_account_notes_a_confirmation() {
    use veydan_core::{db, Core, Directory};
    for has_account in [true, false] {
        let world = World::new();
        let device = Device::new(&world, has_account.then_some(NSEC), None);
        let dir = tempfile::tempdir().expect("dir");
        let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA]).await.expect("db");
        let app = tauri::test::mock_app();
        app.manage(Core::new(pool.clone(), dir.path().to_owned(), Directory::default()));
        app.manage(Arc::new(Sessions::default()));
        let notes: Arc<dyn PeerNotes> = device.clone();
        let link: Arc<dyn DeviceLink> = device.clone();
        let pq: Arc<dyn PqAccount> = device.clone();
        veydan_shell::provide::<dyn PeerNotes, _, _>(app.handle(), notes);
        veydan_shell::provide::<dyn DeviceLink, _, _>(app.handle(), link);
        veydan_shell::provide::<dyn PqAccount, _, _>(app.handle(), pq);

        let shown = cloud_link_start(app.handle().clone(), None).await.expect("start");
        assert_eq!(shown.purpose, LinkPurpose::Account, "the page starts the link of the account");
        assert_eq!(confirming(&pool).await, has_account);
        if has_account {
            let until = veydan_core::settings::get(&pool, CONFIRMING_KEY).await.expect("noted");
            assert_eq!(until, (shown.expires_at + LINK_TTL_SECS).to_string());
        }
        cloud_link_cancel(app.handle().clone()).await.expect("cancel");
        assert!(!confirming(&pool).await, "a cancel ends it");
        pool.close().await;
    }
}
