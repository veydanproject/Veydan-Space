// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Hybrid envelopes of the key of a private group, the mark «группа
//! защищена» and the request of a key that never came
//! (internal/messenger-wire.md §4, «Гибридные конверты ключа группы»;
//! task 3б of internal/pq-plan.md).
//!
//! The key records live on the relays of the world (`PqNet`); a device
//! holds those it has heard of (`TestPq`: the cache, which never forgets
//! one) and, when the account was set up or confirmed on it, the secret.
//! The gift wraps of the world are sealed by the same knowledge
//! (`TestPq` is the directory of the wraps too, as `pqkeys` is in the
//! app): hybrid to whoever has a key here, opened with the nsec and the
//! secret together, kept by a device that cannot open them until its
//! secret changes.

use super::pages::Budgets;
use super::*;
use crate::keys::GroupKey;
use crate::op::Op;
use crate::pq::{GroupPq, GroupPqView, KEY_ANSWER_EVERY_SECS, UI_EVENT_GROUP_PQ};
use crate::wire::{self, EnvelopeContext, Opened, SecretEnvelope};
use sha2::Digest as _;
use std::sync::atomic::{AtomicBool, AtomicU64};
use veydan_pq::{AccountSecret, KemPublicKey, KemSecret};

/// The key records the relays hold.
#[derive(Default)]
pub(super) struct PqNet {
    records: Mutex<HashMap<String, KemPublicKey>>,
    /// The relays answer nothing about key records.
    hidden: AtomicBool,
    /// The relays give no whole answer about key records (one of them is
    /// silent): nothing is found, and there is no word that anybody has
    /// no record (`messenger_dm::PqDirectory::no_record`).
    wordless: AtomicBool,
    /// The relays take a look and never answer: a caller that waits for
    /// it waits for ever.
    stalled: AtomicBool,
    /// The relays answer, later: a look waits until this is put down, as
    /// a real one waits for its round trip.
    slow: AtomicBool,
}

/// The post-quantum keys of one device.
pub(super) struct TestPq {
    net: Arc<PqNet>,
    /// The keys this device has heard of. Nothing ever leaves it.
    cache: Mutex<HashMap<String, KemPublicKey>>,
    secret: Mutex<Option<[u8; 32]>>,
    /// The secrets this device held before that one, the latest first.
    earlier: Mutex<Vec<[u8; 32]>>,
    /// The secret does not read (a database that refused): `secret` and
    /// `earlier` fail, as `IdentityService::pq` does then.
    unreadable: AtomicBool,
    changes: AtomicU64,
    /// Every look at the relays: for how many accounts.
    asks: Mutex<Vec<usize>>,
    /// Itself, for a look that runs behind the caller.
    this: std::sync::Weak<TestPq>,
    /// The clock of the world.
    clock: Arc<TestClock>,
    /// When each account was asked for (`pqkeys::PqKeys::asked_now`):
    /// not again within [`ASK_GAP_SECS`], and a second caller while a look
    /// runs does not start another.
    asked: Mutex<HashMap<String, i64>>,
    /// When each key of the cache was last heard of: one older than
    /// [`FRESH_SECS`] is asked for again behind a wrap.
    heard_at: Mutex<HashMap<String, i64>>,
    /// Whose word was wanted (`GroupPq::word_wanted`), in order.
    wanted: Mutex<Vec<String>>,
    /// Accounts the relays of this device say nothing of (hex): a look
    /// finds no record of theirs, and there is no word that they have
    /// none.
    silent_of: Mutex<std::collections::HashSet<String>>,
    /// The accounts whose «no record» stands for one question more and
    /// is silence from the next on: the hour of the word running out
    /// between two looks of one handler.
    none_once: Mutex<std::collections::HashSet<String>>,
}

/// As `pqkeys::ASK_GAP_SECS` of the runtime.
const ASK_GAP_SECS: i64 = 3600;
/// As `pqkeys::FRESH_SECS` of the runtime.
const FRESH_SECS: i64 = 24 * 3600;

impl TestPq {
    pub(super) fn shared(net: Arc<PqNet>, clock: Arc<TestClock>) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            this: this.clone(),
            clock,
            asked: Mutex::default(),
            heard_at: Mutex::default(),
            wanted: Mutex::default(),
            silent_of: Mutex::default(),
            none_once: Mutex::default(),
            net,
            cache: Mutex::default(),
            secret: Mutex::default(),
            earlier: Mutex::default(),
            unreadable: AtomicBool::new(false),
            changes: AtomicU64::new(0),
            asks: Mutex::default(),
        })
    }

    fn install(&self, secret: Option<[u8; 32]>) {
        *self.secret.lock().unwrap() = secret;
        self.changes.fetch_add(1, Ordering::SeqCst);
    }

    /// `secret` takes the place of the one this device holds, which it
    /// keeps to open with (what `IdentityService::pq_install` and
    /// `pq_reset` do).
    fn replace(&self, secret: [u8; 32]) {
        if let Some(before) = self.secret.lock().unwrap().replace(secret) {
            self.earlier.lock().unwrap().insert(0, before);
        }
        self.changes.fetch_add(1, Ordering::SeqCst);
    }

    fn hear(&self, who: &PubKey, key: &KemPublicKey) {
        self.cache.lock().unwrap().insert(who.as_hex().to_string(), key.clone());
        self.heard_at.lock().unwrap().insert(who.as_hex().to_string(), self.now());
    }

    fn now(&self) -> i64 {
        self.clock.now().secs()
    }

    /// Of `who`, those not asked for within [`ASK_GAP_SECS`], marked as
    /// asked now.
    fn asked_now(&self, who: &[PubKey]) -> Vec<PubKey> {
        let at = self.now();
        let mut asked = self.asked.lock().unwrap();
        let due: Vec<PubKey> = who.iter().filter(|p| asked.get(p.as_hex()).is_none_or(|t| *t < at - ASK_GAP_SECS)).cloned().collect();
        for p in &due {
            asked.insert(p.as_hex().to_string(), at);
        }
        due
    }

    /// One look at the relays for `who`, whatever was asked before.
    async fn look(&self, who: &[PubKey]) {
        self.asks.lock().unwrap().push(who.len());
        if self.net.stalled.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        while self.net.slow.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        if self.net.hidden.load(Ordering::SeqCst) || self.net.wordless.load(Ordering::SeqCst) {
            return;
        }
        let at = self.now();
        let records = self.net.records.lock().unwrap().clone();
        let mut cache = self.cache.lock().unwrap();
        let mut heard = self.heard_at.lock().unwrap();
        let silent = self.silent_of.lock().unwrap().clone();
        for w in who.iter().filter(|w| !silent.contains(w.as_hex())) {
            if let Some(key) = records.get(w.as_hex()) {
                cache.insert(w.as_hex().to_string(), key.clone());
                heard.insert(w.as_hex().to_string(), at);
            }
        }
    }

    fn asks(&self) -> Vec<usize> {
        self.asks.lock().unwrap().clone()
    }
}

#[async_trait]
impl GroupPq for TestPq {
    async fn key_of(&self, who: &PubKey, me: &PubKey) -> Result<Option<KemPublicKey>> {
        if who == me {
            if let Some(secret) = *self.secret.lock().unwrap() {
                return Ok(Some(AccountSecret::from_bytes(secret).kem().public_key().clone()));
            }
        }
        Ok(self.cache.lock().unwrap().get(who.as_hex()).cloned())
    }

    /// As `GroupPqBridge::ensure`: an account asked for within
    /// [`ASK_GAP_SECS`] is not looked for again. (The fake has no live
    /// subscription of key records: none is ever «answered» without a
    /// look, and a record published later reaches a device only by a
    /// look or `hear`.)
    async fn ensure(&self, who: &[PubKey], _server: Option<&str>, _me: &PubKey) {
        let due = self.asked_now(who);
        if due.is_empty() {
            return;
        }
        self.look(&due).await;
        // As the runtime: a look the relays said nothing whole to does
        // not count as asked, for those they said nothing of.
        let silent = self.silent_of.lock().unwrap().clone();
        let mut asked = self.asked.lock().unwrap();
        for p in due.iter().filter(|p| silent.contains(p.as_hex())) {
            asked.remove(p.as_hex());
        }
    }

    async fn ensure_now(&self, who: &[PubKey], _server: Option<&str>, _me: &PubKey) -> bool {
        let at = self.now();
        {
            let mut asked = self.asked.lock().unwrap();
            for p in who {
                asked.insert(p.as_hex().to_string(), at);
            }
        }
        self.look(who).await;
        true
    }

    /// The word the wraps of this device go by (`PqDirectory::no_record`
    /// below): the relays answer whole about everybody, but about those
    /// they are silent of to this device (`silent_of`) and unless they
    /// give no whole answer at all (`PqNet::wordless`).
    async fn no_record(&self, who: &PubKey, server: Option<&str>, me: &PubKey) -> Result<bool> {
        messenger_dm::PqDirectory::no_record(self, me, who, server).await
    }

    fn word_wanted(&self, who: &PubKey, _server: Option<&str>, _me: &PubKey) {
        self.wanted.lock().unwrap().push(who.as_hex().to_string());
    }

    async fn secret(&self) -> Result<Option<KemSecret>> {
        if self.unreadable.load(Ordering::SeqCst) {
            return Err(MessengerError::Storage(
                "the secret store did not answer".into(),
            ));
        }
        let secret = *self.secret.lock().unwrap();
        Ok(secret.map(|s| AccountSecret::from_bytes(s).kem()))
    }

    async fn earlier(&self) -> Result<Vec<KemSecret>> {
        if self.unreadable.load(Ordering::SeqCst) {
            return Err(MessengerError::Storage(
                "the secret store did not answer".into(),
            ));
        }
        let earlier = self.earlier.lock().unwrap().clone();
        Ok(earlier
            .into_iter()
            .map(|s| AccountSecret::from_bytes(s).kem())
            .collect())
    }

    /// The secret here is the one the account's record on the relays
    /// names (the runtime's `PqState::Ready`).
    async fn ready(&self, me: &PubKey) -> bool {
        let Some(secret) = *self.secret.lock().unwrap() else { return false };
        let mine = AccountSecret::from_bytes(secret).kem().public_key().clone();
        self.net.records.lock().unwrap().get(me.as_hex()) == Some(&mine)
    }

    fn secret_changes(&self) -> u64 {
        self.changes.load(Ordering::SeqCst)
    }
}

/// The wraps of a device are sealed by what it knows of the keys, the
/// very answer its envelopes are sealed by.
#[async_trait]
impl messenger_dm::PqDirectory for TestPq {
    async fn key_of(&self, me: &PubKey, whom: &PubKey, server: Option<&str>, ask: messenger_dm::Ask) -> Result<Option<KemPublicKey>> {
        let held = GroupPq::key_of(self, whom, me).await?;
        if whom == me {
            return Ok(held);
        }
        if held.is_some() {
            // As `Directory`: a key not heard of lately is asked for again
            // behind the wrap.
            let stale = self.heard_at.lock().unwrap().get(whom.as_hex()).is_none_or(|t| *t < self.now() - FRESH_SECS);
            if stale {
                if let Some(this) = self.this.upgrade() {
                    let (whom, me) = (whom.clone(), me.clone());
                    tokio::spawn(async move { GroupPq::ensure(&*this, std::slice::from_ref(&whom), None, &me).await });
                }
            }
            return Ok(held);
        }
        // As `pqkeys::Directory`: under the gate of the ingress, and for
        // what the app sends by itself, the question runs behind and the
        // wrap takes what is held; a message of a person waits for it.
        let ask = if messenger_core::inbound::gated() { messenger_dm::Ask::Held } else { ask };
        match ask {
            messenger_dm::Ask::Held => {
                if let Some(this) = self.this.upgrade() {
                    let (whom, me, server) = (whom.clone(), me.clone(), server.map(str::to_string));
                    tokio::spawn(async move { GroupPq::ensure(&*this, std::slice::from_ref(&whom), server.as_deref(), &me).await });
                }
                Ok(None)
            }
            messenger_dm::Ask::Wait | messenger_dm::Ask::Note => {
                GroupPq::ensure(self, std::slice::from_ref(whom), server, me).await;
                GroupPq::key_of(self, whom, me).await
            }
        }
    }

    /// Relays that give no whole answer (`PqNet::wordless`) gave no word
    /// that anybody has no record: silence is not «no record».
    async fn no_record(&self, _me: &PubKey, whom: &PubKey, _server: Option<&str>) -> Result<bool> {
        if self.none_once.lock().unwrap().remove(whom.as_hex()) {
            self.silent_of.lock().unwrap().insert(whom.as_hex().to_string());
            return Ok(true);
        }
        Ok(!self.net.wordless.load(Ordering::SeqCst) && !self.silent_of.lock().unwrap().contains(whom.as_hex()))
    }
}

fn kem(seed: u8) -> KemSecret {
    AccountSecret::from_bytes([seed; 32]).kem()
}

/// The secret of somebody of a crowd: from their key, so that a test
/// can open what was sealed to them.
fn crowd_secret(who: &Keys) -> [u8; 32] {
    sha2::Sha256::digest(who.public_key().to_hex().as_bytes()).into()
}

fn is_no_secret(e: &MessengerError) -> bool {
    matches!(e, MessengerError::Invalid(code) if code == wire::ENVELOPE_NO_SECRET)
}

fn is_other_secret(e: &MessengerError) -> bool {
    matches!(e, MessengerError::Invalid(code) if code == wire::ENVELOPE_OTHER_SECRET)
}

use messenger_core::MessengerError;

impl World {
    /// A world whose devices have a source of post-quantum keys. Nobody
    /// has a key until they turn the protection on (`pq_on`).
    fn with_pq() -> Self {
        let mut w = Self::new();
        w.pq = Some(Arc::new(PqNet::default()));
        w
    }

    fn tpq(&self, i: usize) -> &Arc<TestPq> {
        self.devices[i].pq.as_ref().expect("a world with_pq")
    }

    /// The account of device `i` turns the protection on (or makes its
    /// secret anew) on that device: the secret `[seed; 32]` is there, and
    /// its record is on the relays. Nobody has heard of it yet.
    fn pq_on(&self, i: usize, seed: u8) {
        self.tpq(i).install(Some([seed; 32]));
        self.pq.as_ref().unwrap().records.lock().unwrap().insert(self.pk(i).as_hex().to_string(), kem(seed).public_key().clone());
    }

    /// Every device that is online hears the key record of the account of
    /// device `who`, without looking at its groups.
    fn pq_heard(&self, who: usize) {
        let pk = self.pk(who);
        let record = self.pq.as_ref().unwrap().records.lock().unwrap().get(pk.as_hex()).cloned().expect("a record on the relays");
        for d in self.devices.iter().filter(|d| d.online) {
            d.pq.as_ref().unwrap().hear(&pk, &record);
        }
    }

    /// The same, and what the runtime does then (`Signal::PqKey`): the
    /// groups that account is in look at their mark again.
    async fn pq_news(&mut self, who: usize) {
        self.pq_heard(who);
        let pk = self.pk(who);
        for i in 0..self.devices.len() {
            if !self.devices[i].online {
                continue;
            }
            for g in self.devices[i].svc.groups_with(std::slice::from_ref(&pk)).await.unwrap() {
                self.pq_refresh(i, &g).await;
            }
        }
    }

    async fn pq_refresh(&mut self, i: usize, group: &str) {
        let d = &self.devices[i];
        let o = Box::pin(d.svc.pq_refresh(&d.keys, group)).await.unwrap();
        self.run(i, o).await;
    }

    /// The secret of device `i` changed: what the runtime does then. The
    /// wraps that waited for it go through again, as history
    /// (`Ingress::retry_sealed`), and the groups look at what they kept.
    async fn pq_secret_changed(&mut self, i: usize) {
        let waited: Vec<WireEvent> = std::mem::take(&mut *self.devices[i].sealed.lock().unwrap());
        for event in waited {
            let o = self.deliver(i, &Wire::Dm(event), true).await;
            self.run(i, o).await;
        }
        let groups: Vec<String> = self.devices[i].svc.list(&self.pk(i)).await.unwrap().into_iter().map(|g| g.id).collect();
        for g in groups {
            self.pq_refresh(i, &g).await;
        }
    }

    async fn pq_view(&self, i: usize, group: &str) -> GroupPqView {
        self.devices[i].svc.pq_state(group, &self.pk(i)).await.unwrap()
    }

    /// What was told to the page of device `i` of the mark, in order.
    fn told(&self, i: usize) -> Vec<bool> {
        self.pq_told.iter().filter(|(d, _)| *d == i).map(|(_, v)| v["protected"].as_bool().unwrap()).collect()
    }

    /// The runtime comes back for a key that is missing: how many wraps
    /// went out.
    async fn request_keys(&mut self, i: usize, group: &str) -> usize {
        self.tick();
        let d = &self.devices[i];
        let o = Box::pin(d.svc.request_keys(&d.keys, group)).await.unwrap();
        let wraps = o.publish.len();
        self.run(i, o).await;
        wraps
    }

    fn wait(&self, secs: i64) {
        self.clock.0.fetch_add(secs, Ordering::SeqCst);
    }

    async fn key_of(&self, i: usize, group: &str, id: &KeyId) -> GroupKey {
        self.devices[i].svc.key(group, id).await.unwrap().expect("the key is here")
    }

    /// The operation that announced `key`, as the relay holds it, with
    /// the envelopes beside it: opened with `sealing`.
    fn keyed_op(&self, group: &str, sealing: &GroupKey, key: &KeyId) -> (Op, Vec<SecretEnvelope>) {
        self.relay
            .iter()
            .filter(|e| !is_page(e))
            .find_map(|e| match wire::open(group, sealing, e.json["content"].as_str().unwrap()) {
                Ok(Opened::Op { op, envelopes, .. }) if op.key.as_ref() == Some(key) => Some((op, envelopes)),
                _ => None,
            })
            .expect("the operation of the key is on the relay")
    }

    async fn ops(&self, i: usize, group: &str) -> Vec<Op> {
        self.devices[i].svc.need_log(group).await.unwrap().ordered().cloned().collect()
    }
}

/// What nothing but the wire and one member's secrets give: the envelope
/// opens with the nsec and the secret of the account together, with
/// neither alone, and nowhere but under its own context.
fn assert_hybrid_for(envelope: &SecretEnvelope, context: &EnvelopeContext, member: &Keys, secret: &KemSecret, stranger: &Keys, key: &GroupKey) {
    let bytes = envelope.bytes().unwrap();
    assert_eq!((bytes.len(), bytes[0]), (1220, wire::ENVELOPE_HYBRID));
    // The nsec alone: what a quantum computer finds from the npub.
    assert!(is_no_secret(&wire::open_envelope_of(member, None, context, envelope).unwrap_err()));
    // The nsec and the secret of somebody else.
    assert!(is_other_secret(&wire::open_envelope_of(member, Some(&kem(99)), context, envelope).unwrap_err()));
    // The secret of the account and another nsec.
    assert!(wire::open_envelope_of(stranger, Some(secret), context, envelope).is_err());
    // Both: the key the operation announces.
    let opened = wire::open_envelope_of(member, Some(secret), context, envelope).unwrap();
    assert_eq!(&wire::check_key(&context.key, &opened).unwrap(), key);
    // Lifted into another group, another key, another author's operation.
    for other in [
        EnvelopeContext { group_id: "cd".repeat(32), ..context.clone() },
        EnvelopeContext { key: KeyId("ef".repeat(16)), ..context.clone() },
        EnvelopeContext { author: me_of(stranger), ..context.clone() },
    ] {
        assert!(wire::open_envelope_of(member, Some(secret), &other, envelope).is_err());
    }
}

/// THE test of the task: a hybrid envelope caught on the wire, beside
/// its operation and in a page.
#[tokio::test]
async fn a_captured_hybrid_envelope_and_its_page_open_with_the_nsec_and_the_secret_together_and_with_neither_alone() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    for (i, seed) in [(alice, 1), (bob, 2), (carol, 3)] {
        w.pq_on(i, seed);
    }
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    let first_id = w.current_key(alice, &g).await;
    let first = w.key_of(alice, &g, &first_id).await;
    let stranger = Keys::generate();

    // Beside the operation.
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let second_id = w.current_key(alice, &g).await;
    let second = w.key_of(alice, &g, &second_id).await;
    let (op, envelopes) = w.keyed_op(&g, &first, &second_id);
    assert!(op.hybrid && op.v == 4 && op.pages.is_empty());
    assert_eq!(envelopes.len(), 3);
    assert!(envelopes.iter().all(wire::is_hybrid_envelope));
    let context = EnvelopeContext::of(&op).unwrap();
    let mine = wire::envelope_of(&w.pk(bob), &envelopes).unwrap();
    assert_hybrid_for(mine, &context, &w.devices[bob].keys, &kem(2), &stranger, &second);
    // Carol's secret does not open bob's, though she is a member.
    assert!(wire::open_envelope_of(&w.devices[bob].keys, Some(&kem(3)), &context, mine).is_err());

    // In a page.
    let _budgets = Budgets::one_envelope_a_page();
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let third_id = w.current_key(alice, &g).await;
    let third = w.key_of(alice, &g, &third_id).await;
    let op = w.paged_op(&g, &second);
    assert!(op.hybrid && op.v == 4 && op.key.as_ref() == Some(&third_id));
    let pages = w.pages_of(&op, &second);
    assert_eq!(pages.len(), 3);
    let (index, _) = op.page_of(&w.pk(bob)).unwrap();
    pages[index].check(&op, index).unwrap();
    let mine = pages[index].envelope_of(&w.pk(bob)).unwrap();
    let paged = EnvelopeContext::of(&op).unwrap();
    assert_hybrid_for(mine, &paged, &w.devices[bob].keys, &kem(2), &stranger, &third);
    // The envelope of the page is not one of the operation before.
    assert!(wire::open_envelope_of(&w.devices[bob].keys, Some(&kem(2)), &context, mine).is_err());

    // And the devices did what the wire allows: each holds every key.
    for d in [alice, bob, carol] {
        assert!(w.holds(d, &g, &third_id).await, "device {d}");
        assert!(w.pq_view(d, &g).await.protected, "device {d}");
    }
    w.say(carol, &g, "all here").await;
    assert_eq!(w.devices[bob].texts(&g).await, vec!["all here"]);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn when_every_member_has_a_key_a_manager_brings_one_new_key_and_every_device_says_protected() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    w.act(alice, &g, OpBody::SetRole { who: w.pk(bob), role: Role::Admin }).await.unwrap();
    w.say(bob, &g, "before").await;
    // Nobody has a key: nothing in the journal is of version 4, nothing
    // says hybrid, and the mark is off with everybody missing.
    assert!(w.ops(alice, &g).await.iter().all(|o| !o.hybrid && o.v < 4));
    for d in [alice, bob, carol] {
        let v = w.pq_view(d, &g).await;
        assert!(v.applies && !v.protected && !v.waits_for_secret, "device {d}");
        assert_eq!(v.missing.len(), 3, "device {d}");
    }
    let old_id = w.current_key(alice, &g).await;
    let old = w.key_of(alice, &g, &old_id).await;

    // Two of three: the mark stays off, the group waits for carol, and
    // nobody changes the key.
    w.pq_on(alice, 1);
    w.pq_news(alice).await;
    w.pq_on(bob, 2);
    w.pq_news(bob).await;
    for d in [alice, bob, carol] {
        let v = w.pq_view(d, &g).await;
        assert!(!v.protected, "device {d}");
        assert_eq!(v.missing, vec![w.pk(carol).as_hex().to_string()], "device {d}");
    }
    assert_eq!(w.current_key(alice, &g).await, old_id);
    let ops_before = w.ops(alice, &g).await.len();

    // The third: one new key, by the owner, hybrid for everybody.
    w.pq_on(carol, 3);
    w.pq_news(carol).await;
    let new_id = w.current_key(alice, &g).await;
    assert_ne!(new_id, old_id);
    let ops = w.ops(alice, &g).await;
    assert_eq!(ops.len(), ops_before + 1, "one operation: two managers online, the owner went first and nothing was left for the other");
    let (op, envelopes) = w.keyed_op(&g, &old, &new_id);
    assert_eq!((op.body.clone(), op.author.clone(), op.hybrid, op.v), (OpBody::RotateKey, w.pk(alice), true, 4));
    assert_eq!(envelopes.len(), 3);
    assert!(envelopes.iter().all(wire::is_hybrid_envelope));
    for d in [alice, bob, carol] {
        let v = w.pq_view(d, &g).await;
        assert!(v.applies && v.protected && v.missing.is_empty() && !v.waits_for_secret, "device {d}: {v:?}");
        assert_eq!(w.current_key(d, &g).await, new_id);
        assert!(w.holds(d, &g, &new_id).await, "device {d}");
        assert_eq!(w.told(d).last(), Some(&true), "device {d}: the page was told");
    }
    assert!(w.pq_told.iter().all(|(_, v)| v["group_id"] == g.as_str()));

    // Nothing more happens, however often the managers look.
    w.wait(100_000);
    for d in [alice, bob, alice, bob] {
        w.synced(d, &g).await;
    }
    assert_eq!(w.ops(alice, &g).await.len(), ops_before + 1);
    w.say(carol, &g, "after").await;
    for d in [alice, bob, carol] {
        assert_eq!(w.devices[d].texts(&g).await, vec!["before", "after"], "device {d}");
    }
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_member_without_a_key_gets_the_classical_envelope_the_mark_stays_off_and_two_managers_upgrading_at_once_do_no_harm() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let dave = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    for p in [bob, carol, dave] {
        w.bring(alice, &g, p).await;
    }
    w.act(alice, &g, OpBody::SetRole { who: w.pk(bob), role: Role::Admin }).await.unwrap();
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_news(alice).await;
    w.pq_news(bob).await;
    let old_id = w.current_key(alice, &g).await;
    let old = w.key_of(alice, &g, &old_id).await;

    // A removal: a new key for the three who stay, each by what they have.
    w.act(alice, &g, OpBody::Remove { who: w.pk(dave) }).await.unwrap();
    let mixed_id = w.current_key(alice, &g).await;
    let mixed = w.key_of(alice, &g, &mixed_id).await;
    let (op, envelopes) = w.keyed_op(&g, &old, &mixed_id);
    // The operation is the one of before this build, to the byte: no
    // word of hybrid, version 1.
    assert_eq!((op.hybrid, op.v), (false, 1));
    assert!(!op.canonical().contains("hybrid"));
    let of = |who: usize| wire::envelope_of(&w.pk(who), &envelopes).unwrap();
    assert!(wire::is_hybrid_envelope(of(alice)) && wire::is_hybrid_envelope(of(bob)));
    assert!(!wire::is_hybrid_envelope(of(carol)), "carol has no key: NIP-44, as ever");
    assert_eq!(envelopes.len(), 3);
    // Carol was looked for once on the relays, with dave gone.
    assert_eq!(w.tpq(alice).asks().last(), Some(&1));
    for d in [alice, bob, carol] {
        let v = w.pq_view(d, &g).await;
        assert!(v.applies && !v.protected, "device {d}");
        assert_eq!(v.missing, vec![w.pk(carol).as_hex().to_string()], "device {d}");
        assert!(w.holds(d, &g, &mixed_id).await, "device {d}");
    }

    // Carol turns the protection on, and both managers look at the same
    // moment, neither having heard the other.
    w.pq_on(carol, 3);
    w.pq_heard(carol);
    let ops_before = w.ops(alice, &g).await.len();
    w.tick();
    let of_alice = w.devices[alice].svc.maintain(&w.devices[alice].keys, &g).await.unwrap();
    let of_bob = w.devices[bob].svc.maintain(&w.devices[bob].keys, &g).await.unwrap();
    assert!(!of_alice.publish.is_empty() && !of_bob.publish.is_empty(), "both bring a key");
    w.run(alice, of_alice).await;
    w.run(bob, of_bob).await;
    // Two new keys, both hybrid for everybody: one of them is current
    // for every device, and the group is protected.
    let ops = w.ops(alice, &g).await;
    assert_eq!(ops.len(), ops_before + 2);
    assert!(ops[ops_before..].iter().all(|o| o.body == OpBody::RotateKey && o.hybrid));
    let now_id = w.current_key(alice, &g).await;
    for d in [alice, bob, carol] {
        assert_eq!(w.current_key(d, &g).await, now_id, "device {d}");
        assert!(w.holds(d, &g, &now_id).await, "device {d}");
        let v = w.pq_view(d, &g).await;
        assert!(v.protected && v.missing.is_empty(), "device {d}: {v:?}");
    }
    let _ = mixed;
    // And it ends there: no manager answers the other's key with a third.
    w.wait(100_000);
    for d in [alice, bob, alice, bob] {
        w.synced(d, &g).await;
    }
    assert_eq!(w.ops(alice, &g).await.len(), ops_before + 2);
    w.say(carol, &g, "under the hybrid key").await;
    assert_eq!(w.devices[alice].texts(&g).await, vec!["under the hybrid key"]);
    assert_eq!(w.devices[dave].group(&g).await.unwrap().membership, "removed");
    assert!(!w.holds(dave, &g, &now_id).await);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_member_without_a_key_who_comes_into_a_protected_group_turns_the_mark_off_for_everybody_and_is_not_handed_the_protected_keys() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    // A group of one says nothing of hybrid; with bob in it and his key
    // heard, alice's device brings the key that makes it protected.
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    assert!(!w.ops(alice, &g).await[0].hybrid);
    w.bring(alice, &g, bob).await;
    w.pq_news(alice).await;
    w.pq_news(bob).await;
    let protected_id = w.current_key(alice, &g).await;
    for d in [alice, bob] {
        let v = w.pq_view(d, &g).await;
        assert!(v.protected && v.missing.is_empty(), "device {d}: {v:?}");
        assert!(w.holds(d, &g, &protected_id).await);
    }
    w.say(bob, &g, "between us").await;

    // Carol has no key. The group shows its history to newcomers, so her
    // admission would bring no key: here it brings one, for everybody.
    w.bring(alice, &g, carol).await;
    let open_id = w.current_key(alice, &g).await;
    assert_ne!(open_id, protected_id, "the admission brought a new key");
    let protected = w.key_of(alice, &g, &protected_id).await;
    let (op, envelopes) = w.keyed_op(&g, &protected, &open_id);
    assert!(matches!(op.body, OpBody::Admit { .. }) && !op.hybrid && op.v == 1);
    assert!(!wire::is_hybrid_envelope(wire::envelope_of(&w.pk(carol), &envelopes).unwrap()));
    assert!(wire::is_hybrid_envelope(wire::envelope_of(&w.pk(bob), &envelopes).unwrap()));
    for d in [alice, bob, carol] {
        let v = w.pq_view(d, &g).await;
        assert!(v.applies && !v.protected, "device {d}");
        assert_eq!(v.missing, vec![w.pk(carol).as_hex().to_string()], "device {d}");
        assert!(w.holds(d, &g, &open_id).await, "device {d}");
    }
    assert_eq!(w.told(alice).last(), Some(&false), "the page of the manager was told");
    assert_eq!(w.told(bob).last(), Some(&false), "and that of a member who did nothing");
    // The protected key was in no welcome of hers: what was said under
    // it stays shut for her, and she asks nobody while she has no secret.
    w.catch_up(carol).await;
    assert!(!w.holds(carol, &g, &protected_id).await);
    w.say(alice, &g, "welcome").await;
    assert_eq!(w.devices[carol].texts(&g).await, vec!["welcome"]);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["between us", "welcome"]);
    assert_eq!(w.request_keys(carol, &g).await, 0);
    // Asked all the same (another build, a tampered one): refused.
    let sent = w.sent.len();
    let ask = wire::KeyRequest { group_id: g.clone(), keys: vec![protected_id.0.clone()] };
    let o = dm_from(&w, &w.devices[carol].keys.clone(), alice, wire::T_KEY_REQUEST, &ask, w.clock.now().secs()).await;
    assert!(o.publish.is_empty(), "a protected key does not go to somebody without a post-quantum key");
    w.run(alice, o).await;
    assert_eq!(w.sent.len(), sent);

    // She turns the protection on: the owner brings a key for the three,
    // the group is protected again, and the keys of before are hers to
    // ask for now.
    w.pq_on(carol, 3);
    w.pq_news(carol).await;
    for d in [alice, bob, carol] {
        let v = w.pq_view(d, &g).await;
        assert!(v.protected && v.missing.is_empty(), "device {d}: {v:?}");
    }
    assert_eq!(w.told(bob).last(), Some(&true));
    w.wait(KEY_ANSWER_EVERY_SECS + 1);
    assert!(w.request_keys(carol, &g).await > 0);
    assert!(w.holds(carol, &g, &protected_id).await);
    assert_eq!(w.devices[carol].texts(&g).await, vec!["between us", "welcome"]);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_protected_key_is_not_delivered_to_a_member_without_a_key_who_came_beside_it_the_group_gets_a_new_one() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.act(alice, &g, OpBody::SetRole { who: w.pk(bob), role: Role::Admin }).await.unwrap();
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    // Alice's device brings the hybrid key and keeps it to itself for a
    // moment; bob, who has not heard of it, lets carol in meanwhile.
    w.tick();
    let upgrade = w.devices[alice].svc.maintain(&w.devices[alice].keys, &g).await.unwrap();
    let protected_id = w.current_key(alice, &g).await;
    assert!(w.ops(alice, &g).await.last().unwrap().hybrid);
    w.bring(bob, &g, carol).await;
    w.run(alice, upgrade).await;

    // Carol came beside the key: whoever made it did not seal it to her.
    // A manager would hand it over in a wrap; this one is protected and
    // she has no key, so the group got a new one instead.
    let now_id = w.current_key(alice, &g).await;
    assert_ne!(now_id, protected_id);
    for d in [alice, bob, carol] {
        assert_eq!(w.current_key(d, &g).await, now_id, "device {d}");
        assert!(w.holds(d, &g, &now_id).await, "device {d}");
        let v = w.pq_view(d, &g).await;
        assert!(!v.protected, "device {d}");
        assert_eq!(v.missing, vec![w.pk(carol).as_hex().to_string()], "device {d}");
    }
    assert!(!w.holds(carol, &g, &protected_id).await, "the protected key never reached her");
    assert!(!w.ops(alice, &g).await.last().unwrap().hybrid);
    w.say(carol, &g, "hello").await;
    assert_eq!(w.devices[alice].texts(&g).await, vec!["hello"]);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["hello"]);
}

#[tokio::test]
async fn a_second_device_without_the_secret_waits_for_it_and_opens_what_it_kept_when_the_secret_is_installed() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let bob2 = w.device(w.devices[bob].keys.clone()).await;
    // The group is older than the protection of bob's account: both his
    // devices are in it.
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    assert_eq!(w.devices[bob2].group(&g).await.expect("the second device has the group").membership, "joined");
    w.say(alice, &g, "before").await;
    assert_eq!(w.devices[bob2].texts(&g).await, vec!["before"]);

    // Both turn the protection on, bob on his first device alone; alice's
    // device brings the key that protects the group, in pages: bob's
    // first device opens its envelope, the second reads the same page,
    // holds the same envelope and no secret. The page is fetched once,
    // its envelope kept, not asked for again, and nothing is given up as
    // dead.
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    let budgets = Budgets::one_envelope_a_page();
    w.pq_news(alice).await;
    w.pq_news(bob).await;
    drop(budgets);
    let second_id = w.current_key(alice, &g).await;
    assert!(w.ops(alice, &g).await.last().unwrap().hybrid && !w.ops(alice, &g).await.last().unwrap().pages.is_empty());
    w.say(alice, &g, "under the second").await;
    assert!(w.holds(bob, &g, &second_id).await);
    assert!(!w.holds(bob2, &g, &second_id).await);
    assert_eq!(w.current_key(bob2, &g).await, second_id, "the journal moved on: the group is known and shown");
    let v = w.pq_view(bob2, &g).await;
    assert!(v.protected && v.waits_for_secret, "{v:?}");
    assert!(!w.pq_view(bob, &g).await.waits_for_secret);
    assert_eq!(w.devices[bob2].texts(&g).await, vec!["before"]);
    assert_eq!(w.devices[bob2].group(&g).await.unwrap().undecrypted, 1);
    assert_eq!(w.fetched_by(bob2).len(), 1);
    assert!(w.wants(bob2, &g).await.is_empty(), "the page was read: another copy would be the same bytes");
    w.ask_pages(bob2, &g).await;
    w.synced(bob2, &g).await;
    assert_eq!(w.fetched_by(bob2).len(), 1);
    assert!(w.devices[bob2].svc.dead_pages.lock().unwrap().is_empty());

    // And one beside its operation, which is sealed with the key the
    // second device waits for: it cannot read even that the key changed.
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let third_id = w.current_key(alice, &g).await;
    w.say(alice, &g, "under the third").await;
    assert!(w.holds(bob, &g, &third_id).await && !w.holds(bob2, &g, &third_id).await);
    assert_eq!(w.current_key(bob2, &g).await, second_id);
    // Nobody is asked for a key the answer to which would be sealed the
    // same way.
    assert_eq!(w.request_keys(bob2, &g).await, 0);
    assert!(w.keys_noted.iter().any(|(d, group)| *d == bob2 && group == &g), "the runtime was told a key is missing");
    assert!(w.notes.iter().all(|n| n.contains("waits for the post-quantum secret")), "{:?}", w.notes);

    // The other device confirms this one: the secret is here, and what
    // waited opens without a restart and without the relay.
    let sent = w.sent.len();
    w.tpq(bob2).install(Some([2; 32]));
    assert_ne!(w.devices[bob2].svc.pq_secret_changes(), 0);
    w.pq_secret_changed(bob2).await;
    assert!(w.holds(bob2, &g, &second_id).await && w.holds(bob2, &g, &third_id).await);
    assert_eq!(w.devices[bob2].texts(&g).await, vec!["before", "under the second", "under the third"]);
    let v = w.pq_view(bob2, &g).await;
    assert!(v.protected && !v.waits_for_secret, "{v:?}");
    assert_eq!(w.sent.len(), sent, "nothing was asked of anybody");
    assert_eq!(w.fetched_by(bob2).len(), 1);
    w.say(bob2, &g, "here").await;
    assert_eq!(w.devices[alice].texts(&g).await, vec!["before", "under the second", "under the third", "here"]);
}

/// A secret that does not read (the database of the device refused for a
/// moment) is no «no secret»: the hybrid envelope it was read for is kept,
/// and a round of retry is owed to the watcher of the groups (the runtime's
/// tick, `pq_retry_round`), so that the envelope opens with the secret that
/// was there all along — not when the secret changes or the next session
/// starts (row 151 of internal/pq-plan.md).
#[tokio::test]
async fn an_envelope_whose_secret_did_not_read_is_kept_and_tried_again_soon_not_left_for_the_next_session(
) {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.say(alice, &g, "before").await;
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before"]);

    // Bob's secret does not read while alice's next key comes, sealed to
    // it beside its operation.
    let round = w.devices[bob].svc.pq_retry_round();
    let changes = w.devices[bob].svc.pq_secret_changes();
    w.tpq(bob).unreadable.store(true, Ordering::SeqCst);
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let key_id = w.current_key(alice, &g).await;
    assert!(w.ops(alice, &g).await.last().unwrap().hybrid);
    w.say(alice, &g, "under the next key").await;
    assert!(!w.holds(bob, &g, &key_id).await);
    assert_eq!(
        w.devices[bob].svc.kept_ops(&g).await.unwrap().len(),
        1,
        "the envelope is kept, not lost"
    );
    assert!(w.devices[bob].svc.holds_kept(&g).await);
    assert!(
        !w.pq_view(bob, &g).await.waits_for_secret,
        "kept for a read that failed: no confirmation on another device is asked"
    );
    assert_ne!(
        w.devices[bob].svc.pq_retry_round(),
        round,
        "a round of retry is due at once, the secret unchanged"
    );
    assert_eq!(w.devices[bob].svc.pq_secret_changes(), changes);
    assert!(
        w.notes.iter().any(|n| n.contains("did not read")),
        "{:?}",
        w.notes
    );

    // Still unreadable at that round: the envelope stays, and the next
    // round is owed, after a while.
    let round = w.devices[bob].svc.pq_retry_round();
    w.pq_refresh(bob, &g).await;
    assert_eq!(w.devices[bob].svc.kept_ops(&g).await.unwrap().len(), 1);
    w.wait(crate::pq::UNREAD_MAX_SECS);
    assert_ne!(w.devices[bob].svc.pq_retry_round(), round);

    // It reads again: the round opens what was kept, with no change of the
    // secret, no new session and nothing asked of anybody.
    w.tpq(bob).unreadable.store(false, Ordering::SeqCst);
    let sent = w.sent.len();
    w.pq_refresh(bob, &g).await;
    assert!(w.holds(bob, &g, &key_id).await);
    assert!(
        w.devices[bob].svc.kept_ops(&g).await.unwrap().is_empty()
            && !w.devices[bob].svc.holds_kept(&g).await
    );
    assert_eq!(
        w.devices[bob].texts(&g).await,
        vec!["before", "under the next key"]
    );
    let round = w.devices[bob].svc.pq_retry_round();
    w.wait(crate::pq::UNREAD_MAX_SECS);
    assert_eq!(
        w.devices[bob].svc.pq_retry_round(),
        round,
        "nothing more is owed"
    );
    assert_eq!(w.sent.len(), sent, "nothing was asked of anybody");
}

/// An envelope kept because it is sealed to another secret than the one
/// here (`other`: the key is to be asked for, nothing waits for a secret)
/// stays so when a later copy of it comes while the secret does not read:
/// a failed read says nothing of which secret it waits for, and the mark
/// «waits for the secret» does not come on for it.
#[tokio::test]
async fn a_read_that_failed_does_not_change_what_a_kept_envelope_waits_for() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    w.pq_on(bob, 2);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    let op =
        Op::new(&g, &w.pk(alice), vec![], 1, OpBody::RotateKey).with_key(KeyId("ab".repeat(16)));
    let envelope = SecretEnvelope {
        to: w.pk(bob),
        ct: "AAAA".into(),
    };
    let svc = &w.devices[bob].svc;
    let other = MessengerError::Invalid(wire::ENVELOPE_OTHER_SECRET.into());
    svc.keep_envelope(&g, &op, &envelope, &other).await.unwrap();
    assert!(
        !w.pq_view(bob, &g).await.waits_for_secret,
        "sealed to another secret: nothing to wait for"
    );
    let unread = MessengerError::Storage("database is locked".into());
    svc.keep_envelope(&g, &op, &envelope, &unread)
        .await
        .unwrap();
    assert!(
        !w.pq_view(bob, &g).await.waits_for_secret,
        "a failed read changes nothing of it"
    );
    assert_eq!(svc.kept_ops(&g).await.unwrap().len(), 1);
    // A waiting one comes on as ever.
    svc.keep_envelope(
        &g,
        &op,
        &envelope,
        &MessengerError::Invalid(wire::ENVELOPE_NO_SECRET.into()),
    )
    .await
    .unwrap();
    assert!(w.pq_view(bob, &g).await.waits_for_secret);

    // A new one kept because the read failed waits for nothing yet: the
    // device is not to be confirmed while its database fails; a read that
    // says it waits for the secret makes it wait.
    let next =
        Op::new(&g, &w.pk(alice), vec![], 2, OpBody::RotateKey).with_key(KeyId("cd".repeat(16)));
    let h = w.create(alice, GroupKind::Private, "Other", true).await;
    w.bring(alice, &h, bob).await;
    let svc = &w.devices[bob].svc;
    svc.keep_envelope(&h, &next, &envelope, &unread)
        .await
        .unwrap();
    assert_eq!(svc.kept_ops(&h).await.unwrap().len(), 1);
    assert!(
        !w.pq_view(bob, &h).await.waits_for_secret,
        "unread: neither waiting for the secret nor sealed to another"
    );
    svc.keep_envelope(
        &h,
        &next,
        &envelope,
        &MessengerError::Invalid(wire::ENVELOPE_NO_SECRET.into()),
    )
    .await
    .unwrap();
    assert!(w.pq_view(bob, &h).await.waits_for_secret);
}

/// The rounds of retry back off while the secret keeps failing to read: a
/// round at once after the first failure, then no sooner than 5 s, 10 s,
/// 20 s … after the round before, never more than five minutes apart; a
/// read that succeeds starts again from the first gap. A failure while a
/// round is owed owes nothing more. Time is the clock of the world.
#[tokio::test]
async fn the_retry_of_a_secret_that_does_not_read_backs_off_and_starts_again_after_a_good_read() {
    let mut w = World::with_pq();
    let bob = w.person().await;
    w.pq_on(bob, 2);
    let svc = &w.devices[bob].svc;
    let fail = MessengerError::Storage("database is locked".into());
    let r0 = svc.pq_retry_round();
    assert_eq!(svc.pq_retry_round(), r0, "nothing owed, nothing due");
    svc.pq_unread(&fail);
    svc.pq_unread(&fail);
    assert_eq!(
        svc.pq_retry_round(),
        r0 + 1,
        "the first round at once, one for two failures"
    );
    let mut gap = crate::pq::UNREAD_FIRST_SECS;
    let mut round = r0 + 1;
    for _ in 0..10 {
        svc.pq_unread(&fail);
        w.wait(gap - 1);
        assert_eq!(svc.pq_retry_round(), round, "not before {gap} s");
        w.wait(1);
        round += 1;
        assert_eq!(svc.pq_retry_round(), round, "at {gap} s");
        gap = (gap * 2).min(crate::pq::UNREAD_MAX_SECS);
    }
    assert_eq!(
        gap,
        crate::pq::UNREAD_MAX_SECS,
        "the gap stops at five minutes"
    );
    // A good read: the next failure is retried at once, and the gap
    // starts from the first again.
    assert!(svc.pq_secret().await.unwrap().is_some());
    svc.pq_unread(&fail);
    round += 1;
    assert_eq!(svc.pq_retry_round(), round);
    svc.pq_unread(&fail);
    w.wait(crate::pq::UNREAD_FIRST_SECS);
    assert_eq!(svc.pq_retry_round(), round + 1);
}

/// A round of retry whose look could not run is owed again
/// (`pq_retry_owed`), no sooner than its gap; a list of kept envelopes
/// that does not read is a group to look at, not one that keeps nothing.
#[tokio::test]
async fn a_round_that_could_not_look_is_owed_again_and_a_kept_list_that_does_not_read_is_looked_at()
{
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    w.pq_on(bob, 2);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    let svc = &w.devices[bob].svc;
    let fail = MessengerError::Storage("database is locked".into());
    svc.pq_unread(&fail);
    let round = svc.pq_retry_round();
    assert_eq!(svc.pq_retry_round(), round, "handed out once");
    svc.pq_retry_owed();
    w.wait(crate::pq::UNREAD_FIRST_SECS - 1);
    assert_eq!(svc.pq_retry_round(), round, "not before its gap");
    w.wait(1);
    assert_eq!(svc.pq_retry_round(), round + 1, "owed again");

    assert!(!svc.holds_kept(&g).await, "nothing kept");
    svc.store.pool().close().await;
    assert!(
        svc.holds_kept(&g).await,
        "a list that does not read is looked at"
    );
}

#[tokio::test]
async fn after_a_reset_the_envelopes_to_the_old_key_do_not_open_and_the_request_heals_where_the_next_key_alone_cannot() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.say(alice, &g, "before").await;

    // Bob makes his secret anew. Alice has not heard: her next key is
    // sealed to the key of before, which bob's device no longer opens.
    w.pq_on(bob, 22);
    w.pq_secret_changed(bob).await;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let lost_id = w.current_key(alice, &g).await;
    w.say(alice, &g, "under the lost key").await;
    assert!(!w.holds(bob, &g, &lost_id).await);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before"]);
    let v = w.pq_view(bob, &g).await;
    assert!(!v.waits_for_secret, "the device has a secret: it is not to be confirmed, the key is to be asked for: {v:?}");
    assert!(w.devices[bob].svc.dead_pages.lock().unwrap().is_empty());

    // The request: alice answers, in a wrap to bob — a hybrid one, to
    // the key of bob she holds, the one of before: bob's device keeps it
    // unopened, as it would any wrap to another secret of his account.
    assert_eq!(w.request_keys(bob, &g).await, 2, "to the owner, and a copy to bob's other devices");
    assert!(!w.holds(bob, &g, &lost_id).await);
    assert_eq!(w.devices[bob].sealed.lock().unwrap().len(), 1, "the answer waits, sealed to the key of before");
    // Alice hears of the new record; bob's next asking is answered to it.
    w.pq_news(bob).await;
    w.wait(crate::pq::KEY_ASK_GAPS_SECS[0]);
    assert_eq!(w.request_keys(bob, &g).await, 2);
    assert!(w.holds(bob, &g, &lost_id).await);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before", "under the lost key"]);
    assert_eq!(w.request_keys(bob, &g).await, 0, "nothing is missing");

    // The same again, and alice hears of the new record before she
    // changes the key the next time: that envelope is sealed to the right
    // key, but its operation is sealed with the key bob lost, as every
    // operation is with the key of before — the next key alone heals
    // nothing. The request brings the lost one, and the rest follows.
    w.pq_on(bob, 23);
    w.pq_secret_changed(bob).await;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let lost_again = w.current_key(alice, &g).await;
    assert!(!w.holds(bob, &g, &lost_again).await);
    w.pq_news(bob).await;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let last = w.current_key(alice, &g).await;
    w.say(alice, &g, "after").await;
    assert!(!w.holds(bob, &g, &last).await);
    assert_eq!(w.current_key(bob, &g).await, lost_again, "bob has not read that the key changed again");
    // Not within ten minutes of the asking before; then at once.
    assert_eq!(w.request_keys(bob, &g).await, 0);
    w.wait(crate::pq::KEY_ASK_FLOOR_SECS);
    assert_eq!(w.request_keys(bob, &g).await, 2);
    assert!(w.holds(bob, &g, &lost_again).await && w.holds(bob, &g, &last).await);
    assert_eq!(w.devices[bob].sealed.lock().unwrap().len(), 1, "nothing new waits: this answer was sealed to the key bob has");
    assert_eq!(w.current_key(bob, &g).await, last);
    w.say(bob, &g, "heard").await;
    assert_eq!(w.devices[alice].texts(&g).await, vec!["before", "under the lost key", "after", "heard"]);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before", "under the lost key", "after", "heard"]);
    assert!(w.pq_view(bob, &g).await.protected);
}

/// Decision D21: the device that made its secret anew keeps the one
/// before it, and an envelope sealed to the key of before — by a manager
/// who has not heard of the new record yet — opens with it: nothing is
/// lost and nothing is asked of anybody. What the device seals and names
/// as its key is the secret of now alone.
#[tokio::test]
async fn after_a_reset_an_envelope_to_the_key_of_before_opens_with_the_secret_the_device_kept() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.say(alice, &g, "before").await;

    // Bob makes his secret anew twice (an install of a greater generation
    // and a reset are the same to the device). Alice has heard of neither:
    // her next key is sealed to the key of the first secret.
    for seed in [22, 23] {
        w.tpq(bob).replace([seed; 32]);
        w.pq.as_ref().unwrap().records.lock().unwrap().insert(w.pk(bob).as_hex().to_string(), kem(seed).public_key().clone());
        w.pq_secret_changed(bob).await;
    }
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let key_id = w.current_key(alice, &g).await;
    assert!(w.ops(alice, &g).await.last().unwrap().hybrid, "sealed to the key of bob alice holds, the one of before");
    w.say(alice, &g, "under the key sealed to the key of before").await;
    assert!(w.holds(bob, &g, &key_id).await);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before", "under the key sealed to the key of before"]);
    assert_eq!(w.current_key(bob, &g).await, key_id);
    assert_eq!(w.request_keys(bob, &g).await, 0, "nothing is missing, nobody is asked");
    assert!(w.devices[bob].sealed.lock().unwrap().is_empty(), "nothing waits");

    // The key bob's device names as its own, and seals its own copies and
    // envelopes to, is the one of the secret of now. (A device of bob
    // that kept nothing of before does not open the same envelope: the
    // scenario of the reset above.)
    let me = w.pk(bob);
    assert_eq!(GroupPq::key_of(&**w.tpq(bob), &me, &me).await.unwrap().as_ref(), Some(kem(23).public_key()));
}

#[tokio::test]
async fn a_key_once_held_is_sealed_to_whatever_the_relays_say_now_and_an_unknown_one_is_asked_for_once() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_on(carol, 3);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    // The relays hide every record from now on. Alice has bob's from
    // before; carol's she never saw.
    w.pq_heard(bob);
    w.pq.as_ref().unwrap().hidden.store(true, Ordering::SeqCst);
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    let old_id = w.current_key(alice, &g).await;
    let old = w.key_of(alice, &g, &old_id).await;
    let asks = w.tpq(alice).asks().len();
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let new_id = w.current_key(alice, &g).await;
    let (op, envelopes) = w.keyed_op(&g, &old, &new_id);
    // No downgrade for bob; carol, unknown, gets the classical one, and
    // the operation does not call itself hybrid.
    assert!(wire::is_hybrid_envelope(wire::envelope_of(&w.pk(bob), &envelopes).unwrap()));
    assert!(!wire::is_hybrid_envelope(wire::envelope_of(&w.pk(carol), &envelopes).unwrap()));
    assert!(!op.hybrid);
    // Carol was looked for when she was brought in, within the hour: not
    // again now (`asked_now`, as the runtime; before the fake modelled the
    // throttle this was one look for carol alone).
    assert!(w.tpq(alice).asks()[asks..].is_empty(), "no look again within the hour");
    assert!(w.tpq(alice).asks()[..asks].contains(&1), "carol was looked for once, when she came");
    for d in [bob, carol] {
        assert!(w.holds(d, &g, &new_id).await, "device {d}");
    }
    assert!(!w.pq_view(alice, &g).await.protected);
}

#[tokio::test]
async fn a_private_group_of_300_all_with_keys_is_rekeyed_in_hybrid_pages_and_every_member_ends_on_the_same_key() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_on(carol, 3);
    let g = w.create(alice, GroupKind::Private, "Crowd", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    w.say(bob, &g, "before").await;
    let crowd = w.crowd(alice, &g, 297, &[alice, bob, carol]).await;
    {
        let mut records = w.pq.as_ref().unwrap().records.lock().unwrap();
        for member in &crowd {
            records.insert(member.public_key().to_hex(), AccountSecret::from_bytes(crowd_secret(member)).kem().public_key().clone());
        }
    }
    let old_id = w.current_key(alice, &g).await;
    let old = w.key_of(alice, &g, &old_id).await;

    // The removal: 299 hybrid envelopes, sealed and cut into pages.
    w.tick();
    let started = std::time::Instant::now();
    let outcome = {
        let d = &w.devices[alice];
        d.svc.act(&d.keys, &g, OpBody::Remove { who: w.pk(bob) }).await.unwrap()
    };
    let took = started.elapsed();
    let events = outcome.publish.len();
    w.run(alice, outcome).await;

    let new_id = w.current_key(alice, &g).await;
    let new = w.key_of(alice, &g, &new_id).await;
    let op = w.paged_op(&g, &old);
    assert!(op.hybrid && op.v == 4 && op.key.as_ref() == Some(&new_id));
    assert_eq!(op.pages.len(), 12, "26 hybrid envelopes a page");
    let pages = w.pages_of(&op, &old);
    assert_eq!(pages.iter().map(|p| p.envelopes.len()).sum::<usize>(), 299);
    assert!(pages.iter().all(|p| p.envelopes.iter().all(wire::is_hybrid_envelope)));
    assert_eq!(events, 13, "twelve pages and the operation");
    let bytes: usize = w.relay.iter().rev().take(13).map(|e| e.json.to_string().len()).sum();
    assert!(w.relay.iter().all(|e| e.json.to_string().len() < 131_072));
    eprintln!("3б: a removal in a protected group of 300: {events} events, {bytes} bytes on the relay, sealed in {took:?} (this build profile)");
    // The crowd was looked for on the relays in one go; carol's key came
    // by the look behind a wrap sealed to her before (as the runtime's
    // `pqkeys::Directory` does).
    assert_eq!(w.tpq(alice).asks().last(), Some(&297));

    // By the wire alone: each member's envelope opens with both secrets.
    let context = EnvelopeContext::of(&op).unwrap();
    for member in &crowd {
        let who = me_of(member);
        let (index, _) = op.page_of(&who).unwrap();
        pages[index].check(&op, index).unwrap();
        let mine = pages[index].envelope_of(&who).unwrap();
        assert!(is_no_secret(&wire::open_envelope_of(member, None, &context, mine).unwrap_err()));
        let opened = wire::open_envelope_of(member, Some(&AccountSecret::from_bytes(crowd_secret(member)).kem()), &context, mine).unwrap();
        assert_eq!(wire::check_key(&new_id, &opened).unwrap(), new);
    }
    // The devices here: carol took her key from one page.
    assert!(w.holds(carol, &g, &new_id).await);
    assert_eq!(w.fetched_by(carol).len(), 1);
    assert!(pages.iter().all(|p| p.envelope_of(&w.pk(bob)).is_none()));
    assert_eq!(w.devices[bob].group(&g).await.unwrap().membership, "removed");
    for d in [alice, carol] {
        let v = w.pq_view(d, &g).await;
        assert!(v.protected, "device {d}");
    }
    w.say(alice, &g, "without bob").await;
    assert_eq!(w.devices[carol].texts(&g).await, vec!["before", "without bob"]);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before"]);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_key_that_never_came_is_asked_of_the_managers_and_only_what_was_asked_for_is_taken() {
    // No post-quantum keys anywhere: the request serves a classical
    // group as well, whose page never came.
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let dave = w.person().await;
    let mallory = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", false).await;
    for p in [bob, carol, dave] {
        w.bring(alice, &g, p).await;
    }
    w.say(alice, &g, "before").await;
    let early_id = w.current_key(alice, &g).await;
    let budgets = Budgets::one_envelope_a_page();
    w.pages_served = false;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    drop(budgets);
    // The pages of carol and dave are lost for good; bob's comes.
    for p in [carol, dave] {
        for id in w.wants(p, &g).await {
            w.pages_lost.insert(id);
        }
    }
    assert_eq!(w.pages_lost.len(), 2);
    w.pages_served = true;
    let new_id = w.current_key(alice, &g).await;
    let new = w.key_of(alice, &g, &new_id).await;
    w.say(alice, &g, "under the new key").await;
    for p in [bob, carol, dave] {
        w.ask_pages(p, &g).await;
    }
    assert!(w.holds(bob, &g, &new_id).await);
    assert!(!w.holds(carol, &g, &new_id).await && !w.holds(dave, &g, &new_id).await);
    assert!(w.keys_noted.iter().any(|(d, group)| *d == carol && group == &g));
    let now = w.clock.now().secs();

    // Somebody who is no member asks: nothing, and no trace.
    let ask = wire::KeyRequest { group_id: g.clone(), keys: vec![new_id.0.clone()] };
    let o = dm_from(&w, &w.devices[mallory].keys.clone(), alice, wire::T_KEY_REQUEST, &ask, now).await;
    assert!(o.publish.is_empty() && o.notes.is_empty());
    // An answer nobody asked for: dave's device takes nothing from it,
    // though the key is the right one and the sender a manager.
    let answer = wire::KeyAnswer { group_id: g.clone(), keys: wire::encode_keys(std::slice::from_ref(&new)) };
    let o = dm_from(&w, &w.devices[alice].keys.clone(), dave, wire::T_KEY_ANSWER, &answer, now).await;
    w.run(dave, o).await;
    assert!(!w.holds(dave, &g, &new_id).await);

    // Carol asks: the owner, with a copy for her other devices.
    assert_eq!(w.request_keys(carol, &g).await, 2);
    assert!(w.holds(carol, &g, &new_id).await);
    assert_eq!(w.devices[carol].texts(&g).await, vec!["before", "under the new key"]);
    // And not again: nothing is missing now.
    assert_eq!(w.request_keys(carol, &g).await, 0);

    // Dave asks, and the first answers are not what he asked for: a key
    // made up, a key of the group he did not ask for, and both from a
    // stranger. None is taken.
    let sent = w.sent.len();
    w.offline(alice);
    assert_eq!(w.request_keys(dave, &g).await, 2);
    assert!(!w.holds(dave, &g, &new_id).await, "alice is away");
    let made_up = GroupKey::generate().unwrap();
    let early = w.key_of(alice, &g, &early_id).await;
    let wrong = wire::KeyAnswer { group_id: g.clone(), keys: wire::encode_keys(&[made_up.clone(), early]) };
    let o = dm_from(&w, &w.devices[bob].keys.clone(), dave, wire::T_KEY_ANSWER, &wrong, now).await;
    w.run(dave, o).await;
    assert!(w.devices[dave].svc.key(&g, &made_up.id()).await.unwrap().is_none());
    let o = dm_from(&w, &w.devices[mallory].keys.clone(), dave, wire::T_KEY_ANSWER, &answer, now).await;
    w.run(dave, o).await;
    assert!(!w.holds(dave, &g, &new_id).await, "not from somebody outside the group");
    // He does not ask again at once, nor in ten minutes: in an hour.
    assert_eq!(w.request_keys(dave, &g).await, 0);
    w.wait(700);
    assert_eq!(w.request_keys(dave, &g).await, 0);
    // Alice comes back and reads his request: one answer, and the key.
    w.online(alice).await;
    assert!(w.holds(dave, &g, &new_id).await);
    assert_eq!(w.devices[dave].texts(&g).await, vec!["before", "under the new key"]);
    assert!(w.sent.len() > sent);

    // A flood of requests from a member: one answer in five minutes.
    let mut answers = 0;
    for _ in 0..20 {
        let o = dm_from(&w, &w.devices[bob].keys.clone(), alice, wire::T_KEY_REQUEST, &ask, w.clock.now().secs()).await;
        answers += o.publish.len();
    }
    assert_eq!(answers, 1);
    w.wait(KEY_ANSWER_EVERY_SECS + 1);
    let o = dm_from(&w, &w.devices[bob].keys.clone(), alice, wire::T_KEY_REQUEST, &ask, w.clock.now().secs()).await;
    assert_eq!(o.publish.len(), 1);
    // More keys than a request may name, or something that is no key id:
    // nothing.
    w.wait(KEY_ANSWER_EVERY_SECS + 1);
    let many = wire::KeyRequest { group_id: g.clone(), keys: vec![new_id.0.clone(); wire::MAX_REQUESTED_KEYS + 1] };
    let o = dm_from(&w, &w.devices[bob].keys.clone(), alice, wire::T_KEY_REQUEST, &many, w.clock.now().secs()).await;
    assert!(o.publish.is_empty());
    // A request as old as the relay keeps a wrap: not answered.
    let o = dm_from(&w, &w.devices[bob].keys.clone(), alice, wire::T_KEY_REQUEST, &ask, w.clock.now().secs() - 8 * 24 * 3600).await;
    assert!(o.publish.is_empty());

    // Somebody removed asks for the key that shut them out, and a
    // newcomer of a group that hides its history for one of before
    // their time: neither is answered.
    w.wait(KEY_ANSWER_EVERY_SECS + 1);
    w.act(alice, &g, OpBody::Remove { who: w.pk(bob) }).await.unwrap();
    let after_bob = w.current_key(alice, &g).await;
    let ask_after = wire::KeyRequest { group_id: g.clone(), keys: vec![after_bob.0.clone()] };
    let o = dm_from(&w, &w.devices[bob].keys.clone(), alice, wire::T_KEY_REQUEST, &ask_after, w.clock.now().secs()).await;
    assert!(o.publish.is_empty());
    let erin = w.person().await;
    w.bring(alice, &g, erin).await;
    let o = dm_from(&w, &w.devices[erin].keys.clone(), alice, wire::T_KEY_REQUEST, &ask_after, w.clock.now().secs()).await;
    assert!(o.publish.is_empty(), "a key of before her time, in a group that hides its history");
    let hers = wire::KeyRequest { group_id: g.clone(), keys: vec![w.current_key(alice, &g).await.0] };
    w.wait(KEY_ANSWER_EVERY_SECS + 1);
    let o = dm_from(&w, &w.devices[erin].keys.clone(), alice, wire::T_KEY_REQUEST, &hers, w.clock.now().secs()).await;
    assert_eq!(o.publish.len(), 1, "the key of her own time is hers to ask for");
}

#[tokio::test]
async fn an_app_of_before_this_build_keeps_the_operation_that_says_hybrid_for_its_update_and_reads_everything_else_as_ever() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.say(alice, &g, "before").await;
    let old_id = w.current_key(alice, &g).await;
    // Bob's account has a key (he turned the protection on elsewhere),
    // and this device of his runs the app of before: it reads operations
    // up to version 2.
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    w.offline(bob);
    w.synced(alice, &g).await;
    let new_id = w.current_key(alice, &g).await;
    assert_ne!(new_id, old_id, "the owner's device brought the hybrid key");
    w.say(alice, &g, "protected").await;
    crate::wire::READS_UP_TO.with(|c| c.set(Some(2)));
    w.online(bob).await;
    let v = w.devices[bob].group(&g).await.unwrap();
    assert_eq!((v.membership.as_str(), v.needs_update, v.members.len()), ("joined", true, 2), "it asks for an update");
    assert_eq!(w.current_key(bob, &g).await, old_id, "its journal stands where it stood");
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before"]);
    assert!(w.notes.is_empty(), "nothing was refused as bad: {:?}", w.notes);
    // Updated: the operation is read, its envelope opened.
    crate::wire::READS_UP_TO.with(|c| c.set(None));
    w.synced(bob, &g).await;
    let v = w.devices[bob].group(&g).await.unwrap();
    assert_eq!((v.membership.as_str(), v.needs_update), ("joined", false));
    assert!(w.holds(bob, &g, &new_id).await);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before", "protected"]);
    assert!(w.pq_view(bob, &g).await.protected);
}

#[tokio::test]
async fn a_public_group_is_never_protected_and_its_envelopes_stay_classical() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    let g = w.create(alice, GroupKind::Public, "Town", true).await;
    let link = w.devices[alice].group(&g).await.unwrap().link.unwrap();
    w.open_link(bob, &link).await;
    w.catch_up(bob).await;
    w.act(alice, &g, OpBody::RotateLink { link_epoch: 1 }).await.unwrap();
    w.synced(alice, &g).await;
    let ops = w.ops(alice, &g).await;
    assert!(ops.iter().all(|o| !o.hybrid && o.v < 4));
    for d in [alice, bob] {
        let v = w.pq_view(d, &g).await;
        assert!(!v.applies && !v.protected && v.missing.is_empty(), "device {d}: {v:?}");
    }
    assert!(w.pq_told.is_empty());
    assert!(w.tpq(alice).asks().is_empty(), "nobody's key is looked for");
    // Every envelope of the new link is the classical one.
    let sealing = w.devices[alice].svc.all_keys(&g).await.unwrap();
    let envelopes: Vec<SecretEnvelope> = w
        .relay
        .iter()
        .filter(|e| !is_page(e))
        .flat_map(|e| sealing.iter().find_map(|k| wire::open(&g, k, e.json["content"].as_str().unwrap()).ok()))
        .flat_map(|o| match o {
            Opened::Op { envelopes, .. } => envelopes,
            _ => vec![],
        })
        .collect();
    assert!(!envelopes.is_empty() && envelopes.iter().all(|e| !wire::is_hybrid_envelope(e)));
    let _ = UI_EVENT_GROUP_PQ;
}

// ─── The notes that carry keys: hybrid wraps ────────────────────────────────

/// What a wrap holds for `to`, opened as the app opens one: the type of
/// the note inside and its fields.
fn note_in(event: &Event, to: &Keys, secret: Option<&KemSecret>) -> std::result::Result<(String, serde_json::Value), messenger_giftwrap::Unopened> {
    let opened = messenger_giftwrap::open(to, secret, event)?;
    let body: serde_json::Value = serde_json::from_str(&opened.rumor.content).expect("a note of a group");
    Ok((body["t"].as_str().unwrap_or_default().to_string(), body))
}

/// The ids of the keys a note carries (`keys`, base64).
fn keys_in(note: &serde_json::Value) -> Vec<KeyId> {
    let carried: Vec<String> = note["keys"].as_array().expect("keys").iter().map(|k| k.as_str().unwrap().to_string()).collect();
    wire::decode_keys(&carried).iter().map(GroupKey::id).collect()
}

/// What nothing but the wire and one member's secrets give of a wrap:
/// it is the hybrid one, opens with the nsec and the secret of the
/// account together and with neither alone.
fn assert_hybrid_wrap(event: &Event, receiver: &Keys, secret: &KemSecret, stranger: &Keys) {
    use messenger_giftwrap::{is_hybrid, open, Unopened};
    assert!(is_hybrid(&event.content), "a hybrid wrap");
    // The nsec alone: what a quantum computer finds from the npub.
    assert_eq!(open(receiver, None, event).unwrap_err(), Unopened::Sealed);
    // The nsec and the secret of somebody else.
    assert_eq!(open(receiver, Some(&kem(99)), event).unwrap_err(), Unopened::Sealed);
    // The secret of the account and another nsec.
    assert!(open(stranger, Some(secret), event).is_err());
    assert!(open(receiver, Some(secret), event).is_ok());
}

impl World {
    /// The wraps sent to the account of device `to` since `mark`, in order.
    fn wraps_to(&self, mark: usize, to: usize) -> Vec<Event> {
        let pk = self.pk(to);
        self.sent[mark..]
            .iter()
            .filter_map(|(_, out)| match out {
                Outbound::PublishToInbox { recipient, event, .. } if *recipient == pk && event.json["kind"] == 1059 => Some(event),
                _ => None,
            })
            .map(|e| serde_json::from_value(e.json.clone()).unwrap())
            .collect()
    }

    /// The first wrap to `to` since `mark` that carries a note of type
    /// `t`, with the note: opened with the nsec of `to` and `secret`.
    fn the_note(&self, mark: usize, to: usize, secret: Option<&KemSecret>, t: &str) -> (Event, serde_json::Value) {
        self.wraps_to(mark, to)
            .into_iter()
            .find_map(|e| match note_in(&e, &self.devices[to].keys, secret) {
                Ok((kind, note)) if kind == t => Some((e, note)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no {t} was sent to device {to}"))
    }
}

/// The path of a key in person, end to end: a welcome, a delivery of
/// keys and the answer to a request, each carrying a key the journal
/// calls hybrid, caught on the wire.
#[tokio::test]
async fn a_note_that_carries_a_protected_key_travels_in_a_hybrid_wrap_and_a_device_without_the_secret_takes_it_once_the_secret_is_installed() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let dave = w.person().await;
    // Bob's second device: his account has a key, this device no secret.
    let bob2 = w.device(w.devices[bob].keys.clone()).await;
    for (i, seed) in [(alice, 1), (bob, 2), (carol, 3), (dave, 4)] {
        w.pq_on(i, seed);
    }
    for i in [alice, bob, carol, dave] {
        w.pq_heard(i);
    }
    let stranger = Keys::generate();
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, carol).await;
    w.synced(alice, &g).await;
    let protected_id = w.current_key(alice, &g).await;
    assert!(w.pq_view(alice, &g).await.protected && w.pq_view(carol, &g).await.protected);
    w.act(alice, &g, OpBody::SetRole { who: w.pk(carol), role: Role::Admin }).await.unwrap();
    w.say(alice, &g, "protected words").await;

    // The welcome of bob: it brings the protected key, in a hybrid wrap.
    let mark = w.sent.len();
    w.bring(alice, &g, bob).await;
    assert_eq!(w.current_key(alice, &g).await, protected_id, "bob has a key: his admission changed nothing");
    let (wrap, note) = w.the_note(mark, bob, Some(&kem(2)), wire::T_WELCOME);
    assert_hybrid_wrap(&wrap, &w.devices[bob].keys, &kem(2), &stranger);
    assert!(keys_in(&note).contains(&protected_id));
    assert!(w.holds(bob, &g, &protected_id).await);
    w.catch_up(bob).await;
    assert_eq!(w.devices[bob].texts(&g).await, vec!["protected words"]);
    // Every wrap of it was sealed to the key of bob's account: his
    // second device has opened none, knows no group and keeps them.
    assert!(w.wraps_to(mark, bob).iter().all(|e| messenger_giftwrap::is_hybrid(&e.content)));
    assert!(w.devices[bob2].group(&g).await.is_none());
    assert!(!w.devices[bob2].sealed.lock().unwrap().is_empty());

    // `group.keys`: alice changes the key and keeps the operation to
    // herself for a moment; carol, who has not heard of it, lets dave in.
    // He came beside the new key, and a manager hands it to him.
    w.tick();
    let rotation = {
        let d = &w.devices[alice];
        d.svc.act(&d.keys, &g, OpBody::RotateKey).await.unwrap()
    };
    let beside_id = w.current_key(alice, &g).await;
    let mark = w.sent.len();
    w.bring(carol, &g, dave).await;
    w.run(alice, rotation).await;
    let (wrap, note) = w.the_note(mark, dave, Some(&kem(4)), wire::T_KEYS);
    assert_hybrid_wrap(&wrap, &w.devices[dave].keys, &kem(4), &stranger);
    assert!(keys_in(&note).contains(&beside_id));
    assert!(w.holds(dave, &g, &beside_id).await);
    for d in [alice, bob, carol, dave] {
        let v = w.pq_view(d, &g).await;
        assert!(v.protected && v.missing.is_empty(), "device {d}: {v:?}");
        assert_eq!(w.current_key(d, &g).await, beside_id, "device {d}");
    }

    // The answer to a request: dave's page of the next key is lost.
    let budgets = Budgets::one_envelope_a_page();
    w.pages_served = false;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    drop(budgets);
    for id in w.wants(dave, &g).await {
        w.pages_lost.insert(id);
    }
    w.pages_served = true;
    let lost_id = w.current_key(alice, &g).await;
    for d in [bob, carol, dave] {
        w.ask_pages(d, &g).await;
    }
    assert!(w.holds(carol, &g, &lost_id).await && !w.holds(dave, &g, &lost_id).await);
    let mark = w.sent.len();
    assert!(w.request_keys(dave, &g).await > 0);
    let (wrap, note) = w.the_note(mark, dave, Some(&kem(4)), wire::T_KEY_ANSWER);
    assert_hybrid_wrap(&wrap, &w.devices[dave].keys, &kem(4), &stranger);
    assert_eq!(keys_in(&note), vec![lost_id.clone()]);
    assert!(w.holds(dave, &g, &lost_id).await);
    // Nothing that carried a key of this group went out under NIP-44.
    for (d, secret) in [(bob, kem(2)), (carol, kem(3)), (dave, kem(4))] {
        for e in w.wraps_to(0, d) {
            if let Ok((t, note)) = note_in(&e, &w.devices[d].keys, Some(&secret)) {
                if matches!(t.as_str(), wire::T_WELCOME | wire::T_KEYS | wire::T_KEY_ANSWER) && !keys_in(&note).is_empty() {
                    assert!(messenger_giftwrap::is_hybrid(&e.content), "{t} to device {d}");
                }
            }
        }
    }

    // Bob's first device confirms the second: the secret is there, the
    // wraps that waited open as history, and the group comes with them.
    w.tpq(bob2).install(Some([2; 32]));
    w.pq_secret_changed(bob2).await;
    assert!(w.devices[bob2].sealed.lock().unwrap().is_empty());
    assert_eq!(w.devices[bob2].group(&g).await.expect("the group came with the wraps that waited").membership, "joined");
    assert!(w.holds(bob2, &g, &protected_id).await);
    w.catch_up(bob2).await;
    w.ask_pages(bob2, &g).await;
    assert_eq!(w.current_key(bob2, &g).await, lost_id);
    assert!(w.holds(bob2, &g, &lost_id).await);
    assert_eq!(w.devices[bob2].texts(&g).await, vec!["protected words"]);
    w.say(bob2, &g, "here").await;
    assert_eq!(w.devices[alice].texts(&g).await, vec!["protected words", "here"]);
}

/// A wrap is one event and holds the same in both of its forms
/// (`messenger_giftwrap::MAX_RUMOR_BYTES`): what the notes of a group
/// weigh against that, and what is done where a welcome does not fit.
#[tokio::test]
async fn a_welcome_too_long_for_one_event_goes_without_the_journal_in_both_forms_where_the_relay_gives_it_and_is_refused_before_the_operation_where_not() {
    use messenger_giftwrap::MAX_RUMOR_BYTES;
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let dave = w.person().await;
    let erin = w.person().await;
    let frank = w.person().await;
    let grace = w.person().await;
    for (i, seed) in [(alice, 1), (bob, 2), (dave, 4), (frank, 6)] {
        w.pq_on(i, seed);
    }
    for i in [alice, bob, dave, frank] {
        w.pq_heard(i);
    }
    // What the welcome of a group with its journal weighs, as the rumor
    // holds it.
    async fn weighs(w: &World, of: usize, g: &str, to: usize) -> usize {
        let d = &w.devices[of];
        let body = d.svc.welcome_body(g, true, &w.pk(to), &d.pk()).await.unwrap();
        serde_json::to_string(&wire::dm_envelope(wire::T_WELCOME, &body).unwrap()).unwrap().len()
    }
    async fn grow(w: &mut World, of: usize, g: &str, whom: usize, rounds: usize) {
        for round in 0..rounds {
            w.act(of, g, OpBody::SetTrusted { who: w.pk(whom), trusted: round % 2 == 0 }).await.unwrap();
        }
    }

    // A private group that shows its history and was never protected
    // (erin has no key): no key of it is kept back from anybody.
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, erin).await;
    w.synced(alice, &g).await;
    assert!(!w.pq_view(alice, &g).await.protected);
    w.say(alice, &g, "before").await;

    // A journal of some fifty operations fits one event, in the hybrid
    // form as in the other: dave's welcome carries it.
    grow(&mut w, alice, &g, erin, 50).await;
    assert!(weighs(&w, alice, &g, dave).await < MAX_RUMOR_BYTES);
    let mark = w.sent.len();
    w.bring(alice, &g, dave).await;
    let (wrap, note) = w.the_note(mark, dave, Some(&kem(4)), wire::T_WELCOME);
    assert!(messenger_giftwrap::is_hybrid(&wrap.content));
    assert!(note["journal_on_relay"].as_bool() != Some(true) && note["ops"].as_array().unwrap().len() > 50);
    assert_eq!(w.devices[dave].group(&g).await.unwrap().membership, "joined");

    // Past what one event holds, the welcome goes without the journal,
    // which its reader takes from the relay with the keys it brings — to
    // carol, who has no key, in the NIP-44 wrap, and to frank in the
    // hybrid one: the same branch at the same size, never a wrap the
    // builder refuses or a relay would.
    grow(&mut w, alice, &g, erin, 20).await;
    for (who, secret) in [(carol, None), (frank, Some(kem(6)))] {
        assert!(weighs(&w, alice, &g, who).await > MAX_RUMOR_BYTES);
        let mark = w.sent.len();
        w.bring(alice, &g, who).await;
        let (wrap, note) = w.the_note(mark, who, secret.as_ref(), wire::T_WELCOME);
        assert_eq!(messenger_giftwrap::is_hybrid(&wrap.content), secret.is_some(), "device {who}");
        assert!(wrap.as_json().len() <= messenger_giftwrap::MAX_EVENT_BYTES);
        assert_eq!((note["journal_on_relay"].as_bool(), note["ops"].as_array().map(Vec::len)), (Some(true), Some(0)), "device {who}");
        assert_eq!(w.devices[who].group(&g).await.unwrap().membership, "joined", "device {who}");
        assert_eq!(w.current_key(who, &g).await, w.current_key(alice, &g).await);
        assert_eq!(w.devices[who].texts(&g).await, vec!["before"], "device {who}");
    }
    assert!(w.notes.is_empty(), "{:?}", w.notes);

    // The other notes with keys, at their largest, fit: `group.keys` with
    // every key a group keeps, and an answer with all it may hold.
    let many: Vec<GroupKey> = (0..crate::inbound::MAX_KEYS).map(|_| GroupKey::generate().unwrap()).collect();
    let d = &w.devices[alice];
    let delivery = wire::dm_envelope(wire::T_KEYS, &wire::KeyDelivery { group_id: g.clone(), keys: wire::encode_keys(&many) }).unwrap();
    let answer = wire::dm_envelope(wire::T_KEY_ANSWER, &wire::KeyAnswer { group_id: g.clone(), keys: wire::encode_keys(&many[..wire::MAX_REQUESTED_KEYS]) }).unwrap();
    for (name, content) in [("group.keys", delivery), ("group.key.answer", answer)] {
        let rumor = serde_json::to_string(&content).unwrap().len();
        assert!(rumor < MAX_RUMOR_BYTES / 2, "{name}: {rumor} bytes");
        let out = d.svc.dm(&d.keys, &g, &w.pk(dave), content, false, messenger_dm::wrap::Wake::Nobody).await.unwrap();
        let Outbound::PublishToInbox { event, .. } = &out[0] else { panic!("a wrap to dave") };
        assert!(messenger_giftwrap::is_hybrid(event.json["content"].as_str().unwrap()), "{name}");
    }

    // A protected group that shows its history keeps its protected keys
    // back from somebody without a key: grace could not read the journal
    // from the relay, so a welcome too long for one event has no other
    // way to her, and her admission is refused before its operation is
    // made — while bob's device, which holds every key, is welcomed
    // without the journal.
    let p = w.create(alice, GroupKind::Private, "Protected", true).await;
    w.bring(alice, &p, bob).await;
    w.synced(alice, &p).await;
    assert!(w.pq_view(alice, &p).await.protected);
    grow(&mut w, alice, &p, bob, 70).await;
    let ops = w.ops(alice, &p).await.len();
    w.bring(alice, &p, grace).await;
    assert_eq!(w.ops(alice, &p).await.len(), ops);
    assert!(!w.devices[alice].svc.need_log(&p).await.unwrap().state().is_member(&w.pk(grace)));
    // Refused by its own word, not the one the composer hears of a long
    // message.
    assert!(w.notes.iter().any(|n| n.contains(crate::service::WELCOME_TOO_LONG)), "{:?}", w.notes);
    assert!(!w.notes.iter().any(|n| n.contains(crate::service::WRAP_TOO_LONG)), "{:?}", w.notes);
    w.notes.clear();
    let mark = w.sent.len();
    w.bring(alice, &p, dave).await;
    let (wrap, note) = w.the_note(mark, dave, Some(&kem(4)), wire::T_WELCOME);
    assert!(messenger_giftwrap::is_hybrid(&wrap.content) && note["journal_on_relay"].as_bool() == Some(true));
    assert_eq!(w.devices[dave].group(&p).await.unwrap().membership, "joined");
    w.synced(alice, &p).await;
    assert!(w.pq_view(dave, &p).await.protected);
    assert!(w.notes.is_empty(), "{:?}", w.notes);

    // A private group that closes its history gives a newcomer the
    // current key alone: the journal before them is theirs from the
    // welcome only, and one that does not fit an event is refused, with
    // a key of the newcomer or without, never sealed another way.
    let closed = w.create(alice, GroupKind::Private, "Closed", false).await;
    w.bring(alice, &closed, bob).await;
    grow(&mut w, alice, &closed, bob, 70).await;
    let d = &w.devices[alice];
    for who in [dave, carol] {
        let refused = d.svc.welcome(&d.keys, &closed, &w.pk(who)).await.unwrap_err();
        assert!(matches!(&refused, MessengerError::Invalid(why) if why == crate::service::WRAP_TOO_LONG), "device {who}: {refused}");
    }
    // To myself it goes all the same, without the journal: my devices
    // have the keys from the archive.
    let own = d.svc.welcome(&d.keys, &closed, &d.pk()).await.unwrap();
    assert_eq!(own.len(), 1);
    // So the admission is refused before its operation is made: nothing
    // is left in the journal of alice's device alone.
    for who in [dave, carol] {
        let ops = w.ops(alice, &closed).await.len();
        w.bring(alice, &closed, who).await;
        assert_eq!(w.ops(alice, &closed).await.len(), ops, "device {who}");
        assert!(!w.devices[alice].svc.need_log(&closed).await.unwrap().state().is_member(&w.pk(who)));
        assert!(w.notes.iter().any(|n| n.contains(crate::service::WELCOME_TOO_LONG)), "{:?}", w.notes);
        w.notes.clear();
    }
    // A request to join that the manager approves is refused the same
    // way, to the manager's command, and stays to be answered.
    let link = w.devices[alice].group(&closed).await.unwrap().link.expect("managers have the link");
    assert_eq!(w.open_link(grace, &link).await.membership, "requested");
    w.tick();
    let d = &w.devices[alice];
    let ops = w.ops(alice, &closed).await.len();
    let refused = d.svc.approve_request(&d.keys, &closed, &w.pk(grace)).await.unwrap_err();
    assert!(matches!(&refused, MessengerError::Invalid(why) if why == crate::service::WELCOME_TOO_LONG), "{refused}");
    assert_eq!(w.ops(alice, &closed).await.len(), ops);
    assert_eq!(w.devices[alice].group(&closed).await.unwrap().requests.len(), 1, "the request is still there");
}

/// A device reads operations up to `v` for as long as this lives: the
/// app of before on every device of the test.
struct Reads;

impl Reads {
    fn up_to(v: u32) -> Self {
        crate::wire::READS_UP_TO.with(|c| c.set(Some(v)));
        Self
    }
}

impl Drop for Reads {
    fn drop(&mut self) {
        crate::wire::READS_UP_TO.with(|c| c.set(None));
    }
}

#[tokio::test]
async fn a_group_of_one_writes_the_bytes_of_before_and_the_mark_starts_with_the_second_holder() {
    // What a build of before writes: the same account, no source of keys.
    let mut plain = World::new();
    let p = plain.person().await;
    let pg = plain.create(p, GroupKind::Private, "Team", true).await;
    plain.act(p, &pg, OpBody::RotateKey).await.unwrap();
    let before: Vec<Op> = plain.ops(p, &pg).await;

    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    let first_id = w.current_key(alice, &g).await;
    let first = w.key_of(alice, &g, &first_id).await;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let solo = w.ops(alice, &g).await;
    // The operations of a group of one say nothing of hybrid and are of
    // the versions a build of before writes and reads, field for field.
    assert_eq!(solo.len(), 2);
    for (mine, theirs) in solo.iter().zip(&before) {
        assert_eq!((mine.v, mine.hybrid, mine.pages.len()), (theirs.v, false, 0));
        assert!(!mine.canonical().contains("hybrid"));
        let fields = |op: &Op| -> Vec<String> {
            serde_json::from_str::<serde_json::Value>(&op.canonical()).unwrap().as_object().unwrap().keys().cloned().collect()
        };
        assert_eq!(fields(mine), fields(theirs));
    }
    // My own envelope, for my other devices, is the hybrid one all the
    // same: a key held is sealed to.
    let (_, envelopes) = w.keyed_op(&g, &first, &w.current_key(alice, &g).await);
    assert!(envelopes.len() == 1 && wire::is_hybrid_envelope(&envelopes[0]));
    // Nothing to show of a group of one, and nothing upgraded.
    let v = w.pq_view(alice, &g).await;
    assert!(!v.applies && !v.protected && v.missing.is_empty(), "{v:?}");
    w.synced(alice, &g).await;
    assert_eq!(w.ops(alice, &g).await.len(), 2);
    assert!(w.told(alice).is_empty());

    // The second holder has a key: one rotation, and the group is
    // protected.
    w.bring(alice, &g, bob).await;
    w.synced(alice, &g).await;
    let ops = w.ops(alice, &g).await;
    let flagged: Vec<&Op> = ops.iter().filter(|o| o.hybrid).collect();
    assert_eq!(flagged.len(), 1, "one upgrade");
    assert!(matches!(flagged[0].body, OpBody::RotateKey) && flagged[0].v == 4 && flagged[0].id() == ops.last().unwrap().id());
    for d in [alice, bob] {
        let v = w.pq_view(d, &g).await;
        assert!(v.applies && v.protected && v.missing.is_empty(), "device {d}: {v:?}");
    }
    w.synced(alice, &g).await;
    w.synced(bob, &g).await;
    assert_eq!(w.ops(alice, &g).await.len(), ops.len(), "and no more");
    // Bob leaves: the key that follows goes to alice alone, and says
    // nothing again.
    w.act(alice, &g, OpBody::Remove { who: w.pk(bob) }).await.unwrap();
    let last = w.ops(alice, &g).await.pop().unwrap();
    assert!(last.key.is_some() && !last.hybrid && last.v < 3);
    assert!(!w.pq_view(alice, &g).await.applies);
}

#[tokio::test]
async fn a_member_on_an_app_of_before_reads_a_group_made_by_a_protected_account_and_no_operation_of_it_is_of_a_newer_version() {
    // Every device reads as the app of before does (operations up to
    // version 2): alice's own writes nothing it could not read itself.
    let _reads = Reads::up_to(2);
    let mut w = World::with_pq();
    let alice = w.person().await;
    let carol = w.person().await;
    // Alice's account has the protection on; carol's has not: her app
    // is the one of before.
    w.pq_on(alice, 1);
    w.pq_heard(alice);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.say(alice, &g, "alone").await;
    w.bring(alice, &g, carol).await;
    w.synced(alice, &g).await;
    w.say(alice, &g, "welcome").await;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    w.say(carol, &g, "thanks").await;
    w.catch_up(carol).await;
    for d in [alice, carol] {
        let ops = w.ops(d, &g).await;
        assert!(ops.len() >= 3 && ops.iter().all(|o| o.v <= 2 && !o.hybrid), "device {d}: {:?}", ops.iter().map(|o| o.v).collect::<Vec<_>>());
        let v = w.devices[d].group(&g).await.unwrap();
        assert_eq!((v.membership.as_str(), v.needs_update, v.members.len()), ("joined", false, 2), "device {d}");
        assert_eq!(w.devices[d].texts(&g).await, vec!["alone", "welcome", "thanks"], "device {d}");
        assert_eq!(w.current_key(d, &g).await, w.current_key(alice, &g).await);
    }
    // Her welcome was the NIP-44 wrap her app opens.
    let (wrap, _) = w.the_note(0, carol, None, wire::T_WELCOME);
    assert!(!messenger_giftwrap::is_hybrid(&wrap.content));
    let v = w.pq_view(alice, &g).await;
    assert!(v.applies && !v.protected, "{v:?}");
    assert_eq!(v.missing, vec![w.pk(carol).as_hex().to_string()]);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// A manager's device that lies (another build) announces again a key
/// that went out in classical envelopes, now saying `hybrid`: the journal
/// takes the operation, as every device must, and reads it as not hybrid
/// — the mark stays off everywhere, and the key still leaves this build
/// the way a classical key does (task Пг of internal/pq-plan.md).
#[tokio::test]
async fn a_classical_key_announced_again_as_hybrid_shows_the_mark_nowhere_and_still_goes_out_as_a_classical_one() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let dave = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.synced(alice, &g).await;
    assert!(w.pq_view(alice, &g).await.protected);
    // Carol has no key: her coming takes the mark off with a new key that
    // went out in mixed envelopes.
    w.bring(alice, &g, carol).await;
    w.synced(alice, &g).await;
    let classical = w.current_key(alice, &g).await;
    assert!(!w.ops(alice, &g).await.last().unwrap().hybrid);
    assert!(!w.pq_view(alice, &g).await.protected);

    // Alice's device announces that very key again with the word, and
    // no envelope at all: every holder has the key already.
    w.tick();
    let d = &w.devices[alice];
    let log = d.svc.need_log(&g).await.unwrap();
    let sealing = d.svc.key(&g, &classical).await.unwrap().unwrap();
    let op = log.next(&d.pk(), w.clock.now().secs(), OpBody::RotateKey).with_key(classical.clone()).with_hybrid(true);
    assert_eq!(op.v, crate::op::HYBRID_VERSION);
    let signed = wire::sign_op(&d.keys, &op).unwrap();
    let sealed = wire::seal_op_all(&g, &sealing, &signed, vec![], &d.keys).unwrap();
    w.run(alice, Outcome { publish: GroupService::scoped_all(&g, sealed), ..Default::default() }).await;

    for who in [alice, bob, carol] {
        let log = w.devices[who].svc.need_log(&g).await.unwrap();
        assert!(log.ordered().any(|o| o.id() == op.id()), "device {who} took the operation");
        assert!(log.rejection(&op.id()).is_none(), "device {who}");
        assert_eq!(log.state().current_key, Some(classical.clone()), "device {who}");
        assert!(!log.state().key_hybrid, "device {who}");
        assert_eq!(log.announced_keys().get(&classical), Some(&false), "device {who}");
        let v = w.pq_view(who, &g).await;
        assert!(v.applies && !v.protected, "device {who}: {v:?}");
    }

    // The key goes on as a classical one: dave, who has no key, is
    // admitted without a new key and gets it in a NIP-44 wrap.
    let mark = w.sent.len();
    w.bring(alice, &g, dave).await;
    let (wrap, note) = w.the_note(mark, dave, None, wire::T_WELCOME);
    assert!(!messenger_giftwrap::is_hybrid(&wrap.content));
    assert!(keys_in(&note).contains(&classical), "{note}");
    assert_eq!(w.current_key(alice, &g).await, classical);
    assert!(w.holds(dave, &g, &classical).await);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// A note that carries a key the journal calls hybrid and comes in a
/// NIP-44 wrap (another build, a bot): the key is taken as ever, and the
/// mark is off on the device it came to — a later key that comes as it
/// should shows it again. The same note in a hybrid wrap leaves the mark
/// on (task Пг of internal/pq-plan.md).
#[tokio::test]
async fn a_protected_key_that_comes_in_a_classical_wrap_is_taken_and_the_mark_goes_off_on_that_device() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let dave = w.person().await;
    let erin = w.person().await;
    for (i, seed) in [(alice, 1), (bob, 2), (carol, 3), (dave, 4), (erin, 5)] {
        w.pq_on(i, seed);
    }
    for i in [alice, bob, carol, dave, erin] {
        w.pq_heard(i);
    }
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    w.synced(alice, &g).await;
    for who in [alice, bob, carol] {
        assert!(w.pq_view(who, &g).await.protected, "device {who}");
    }
    let alice_keys = w.devices[alice].keys.clone();

    // A key brought by `by` whose pages the devices `lose` never get.
    async fn rotate_past(w: &mut World, by: usize, g: &str, lose: &[usize]) -> (KeyId, GroupKey) {
        let budgets = Budgets::one_envelope_a_page();
        w.pages_served = false;
        w.act(by, g, OpBody::RotateKey).await.unwrap();
        drop(budgets);
        for p in lose {
            for id in w.wants(*p, g).await {
                w.pages_lost.insert(id);
            }
        }
        w.pages_served = true;
        let id = w.current_key(by, g).await;
        assert!(w.ops(by, g).await.last().unwrap().hybrid);
        for p in lose {
            w.ask_pages(*p, g).await;
            assert!(!w.holds(*p, g, &id).await, "device {p}");
        }
        let key = w.key_of(by, g, &id).await;
        (id, key)
    }

    // `group.keys`.
    let (k1, key1) = rotate_past(&mut w, alice, &g, &[bob, carol]).await;
    let delivery = wire::KeyDelivery { group_id: g.clone(), keys: wire::encode_keys(std::slice::from_ref(&key1)) };
    for (who, hybrid) in [(bob, false), (carol, true)] {
        let o = dm_from_wrap(&w, &alice_keys, who, wire::T_KEYS, &delivery, w.clock.now().secs(), hybrid).await;
        w.run(who, o).await;
        assert!(w.holds(who, &g, &k1).await, "device {who}");
        assert_eq!(w.pq_view(who, &g).await.protected, hybrid, "device {who}");
    }
    assert!(w.pq_view(alice, &g).await.protected, "the journal says nothing new: alice's device is not told");

    // `group.key.answer`. The key after k1 came as it should: bob's
    // device shows the mark again.
    let (k2, key2) = rotate_past(&mut w, alice, &g, &[bob, carol]).await;
    assert!(w.pq_view(bob, &g).await.protected, "the mark of k1 is gone with k1");
    w.offline(alice);
    for who in [bob, carol] {
        assert_eq!(w.request_keys(who, &g).await, 2, "device {who}");
    }
    let answer = wire::KeyAnswer { group_id: g.clone(), keys: wire::encode_keys(std::slice::from_ref(&key2)) };
    for (who, hybrid) in [(bob, false), (carol, true)] {
        let o = dm_from_wrap(&w, &alice_keys, who, wire::T_KEY_ANSWER, &answer, w.clock.now().secs(), hybrid).await;
        w.run(who, o).await;
        assert!(w.holds(who, &g, &k2).await, "device {who}");
        assert_eq!(w.pq_view(who, &g).await.protected, hybrid, "device {who}");
    }
    w.online(alice).await;
    assert!(!w.pq_view(bob, &g).await.protected, "the answers alice gives now change nothing of how k2 came");

    // `group.welcome`: the one alice's device sends goes astray, and this
    // one comes in its place.
    for (who, hybrid) in [(dave, false), (erin, true)] {
        w.tick();
        let d = &w.devices[alice];
        let (invite, o) = d.svc.invite(&d.keys, &g, &w.pk(who)).await.unwrap();
        w.run(alice, o).await;
        w.tick();
        let guest = &w.devices[who];
        let o = guest.svc.answer_invite(&guest.keys, &invite.invite_id, true).await.unwrap();
        w.offline(who);
        w.run(who, o).await;
        w.devices[who].missed.clear();
        w.devices[who].online = true;
        assert!(w.devices[alice].svc.need_log(&g).await.unwrap().state().is_member(&w.pk(who)));
        let d = &w.devices[alice];
        let body = d.svc.welcome_body(&g, true, &w.pk(who), &d.pk()).await.unwrap();
        let o = dm_from_wrap(&w, &alice_keys, who, wire::T_WELCOME, &body, w.clock.now().secs(), hybrid).await;
        w.run(who, o).await;
        assert_eq!(w.devices[who].group(&g).await.unwrap().membership, "joined", "device {who}");
        let current = w.current_key(alice, &g).await;
        assert!(w.holds(who, &g, &current).await, "device {who}");
        assert_eq!(w.pq_view(who, &g).await.protected, hybrid, "device {who}");
    }
    assert!(w.pq_view(alice, &g).await.protected);
}

/// The way a wrap came counts only for a note its handler takes from the
/// sender. A member who is no manager holds the current key as everybody
/// does: a small NIP-44 `group.keys` or `group.key.answer` of theirs with
/// it is listened to by nobody, takes no mark off on the manager's device
/// and makes it bring no new key (each would cost a hybrid envelope for
/// every holder). The same note from a manager is one the handler takes,
/// and counts (task По, round 2, of internal/pq-plan.md).
#[tokio::test]
async fn a_classical_wrap_counts_only_when_its_note_is_one_the_handler_takes_from_the_sender() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    for (i, seed) in [(alice, 1), (bob, 2), (carol, 3)] {
        w.pq_on(i, seed);
    }
    for i in [alice, bob, carol] {
        w.pq_heard(i);
    }
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    w.act(alice, &g, OpBody::SetRole { who: w.pk(carol), role: Role::Admin }).await.unwrap();
    w.synced(alice, &g).await;
    assert!(w.pq_view(alice, &g).await.protected);
    let current = w.current_key(alice, &g).await;
    let key = w.key_of(alice, &g, &current).await;
    let ops = w.ops(alice, &g).await.len();
    let classical = |w: &World| {
        let store = w.devices[alice].svc.store.clone();
        let name = format!("group.{g}.pq.classical");
        async move { messenger_store::settings::get(&store, &name).await.unwrap() }
    };

    // Bob, a member: both notes that carry keys, each in a NIP-44 wrap.
    let bob_keys = w.devices[bob].keys.clone();
    let delivery = wire::KeyDelivery { group_id: g.clone(), keys: wire::encode_keys(std::slice::from_ref(&key)) };
    let answer = wire::KeyAnswer { group_id: g.clone(), keys: wire::encode_keys(std::slice::from_ref(&key)) };
    for round in 0..3 {
        let o = dm_from_wrap(&w, &bob_keys, alice, wire::T_KEYS, &delivery, w.clock.now().secs(), false).await;
        w.run(alice, o).await;
        let o = dm_from_wrap(&w, &bob_keys, alice, wire::T_KEY_ANSWER, &answer, w.clock.now().secs(), false).await;
        w.run(alice, o).await;
        w.synced(alice, &g).await;
        assert!(w.pq_view(alice, &g).await.protected, "round {round}");
        assert_eq!(classical(&w).await, None, "round {round}: nothing is remembered of a note nobody listens to");
        assert_eq!(w.current_key(alice, &g).await, current, "round {round}");
        assert_eq!(w.ops(alice, &g).await.len(), ops, "round {round}: no key was brought");
    }

    // Carol, a manager: her `group.keys` is one the handler takes.
    let carol_keys = w.devices[carol].keys.clone();
    let o = dm_from_wrap(&w, &carol_keys, alice, wire::T_KEYS, &delivery, w.clock.now().secs(), false).await;
    w.run(alice, o).await;
    assert_eq!(classical(&w).await, Some(current.0.clone()));
    assert!(!w.pq_view(alice, &g).await.protected);
    // And alice's device, a manager's, brings a new key at its next look
    // (the upgrade the making of the group took is an hour behind).
    w.wait(crate::pq::UPGRADE_FLOOR_SECS);
    w.synced(alice, &g).await;
    assert_ne!(w.current_key(alice, &g).await, current);
    assert!(w.pq_view(alice, &g).await.protected);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// A key the journal calls hybrid that a manager sends again under a
/// classical seal takes the mark off on the device it came to, and a
/// manager's device brings a new key then, no sooner than an hour after
/// the last upgrade it made, although that one ended in a protected key — whoever repeats the note
/// gets one new key an hour out of it, not one a note. The hour is kept
/// across a restart (task По, round 2, of internal/pq-plan.md).
#[tokio::test]
async fn a_key_sent_again_under_a_classical_seal_brings_a_new_one_once_in_an_hour_at_most() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    for (i, seed) in [(alice, 1), (bob, 2), (carol, 3)] {
        w.pq_on(i, seed);
    }
    for i in [alice, bob, carol] {
        w.pq_heard(i);
    }
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    w.act(alice, &g, OpBody::SetRole { who: w.pk(carol), role: Role::Admin }).await.unwrap();
    w.synced(alice, &g).await;
    assert!(w.pq_view(alice, &g).await.protected);
    let carol_keys = w.devices[carol].keys.clone();

    // Carol's device (another build) sends alice the current key in a
    // NIP-44 wrap; alice's device looks at the group again.
    async fn again(w: &mut World, from: &Keys, to: usize, g: &str) -> KeyId {
        let current = w.current_key(to, g).await;
        let key = w.key_of(to, g, &current).await;
        let delivery = wire::KeyDelivery { group_id: g.to_string(), keys: wire::encode_keys(std::slice::from_ref(&key)) };
        let o = dm_from_wrap(w, from, to, wire::T_KEYS, &delivery, w.clock.now().secs(), false).await;
        w.run(to, o).await;
        assert!(!w.pq_view(to, g).await.protected, "the mark is off for a key that came classically");
        w.synced(to, g).await;
        w.current_key(to, g).await
    }

    // The upgrade the making of the group took is an hour behind: at the
    // next look.
    let made = messenger_store::settings::get(&w.devices[alice].svc.store, &format!("group.{g}.pq.upgraded")).await.unwrap();
    assert!(made.is_some(), "the group became protected by an upgrade of this device");
    w.wait(crate::pq::UPGRADE_FLOOR_SECS);
    let k0 = w.current_key(alice, &g).await;
    let k1 = again(&mut w, &carol_keys, alice, &g).await;
    assert_ne!(k1, k0, "a new key was brought");
    assert!(w.ops(alice, &g).await.last().unwrap().hybrid);
    for who in [alice, bob, carol] {
        assert!(w.pq_view(who, &g).await.protected, "device {who}");
    }
    let made_at = w.clock.now().secs();
    let kept = messenger_store::settings::get(&w.devices[alice].svc.store, &format!("group.{g}.pq.upgraded")).await.unwrap();
    assert!(kept.is_some_and(|at| at.parse::<i64>().is_ok_and(|at| at <= made_at)));

    // Again, and again: the upgrade of a moment ago ended in a protected
    // key, and still no new one is brought within the hour.
    let ops = w.ops(alice, &g).await.len();
    for round in 0..3 {
        w.wait(600);
        assert_eq!(again(&mut w, &carol_keys, alice, &g).await, k1, "round {round}");
        assert_eq!(w.ops(alice, &g).await.len(), ops, "round {round}");
        assert!(!w.pq_view(alice, &g).await.protected);
    }
    // The process started anew does not forget when it was.
    w.devices[alice].svc.pq_restart();
    assert_eq!(again(&mut w, &carol_keys, alice, &g).await, k1, "after a restart");
    assert_eq!(w.ops(alice, &g).await.len(), ops);

    // Past the hour the next look at the group brings one.
    w.wait(crate::pq::UPGRADE_FLOOR_SECS);
    w.synced(alice, &g).await;
    let k2 = w.current_key(alice, &g).await;
    assert_ne!(k2, k1);
    assert_eq!(w.ops(alice, &g).await.len(), ops + 1);
    for who in [alice, bob, carol] {
        assert!(w.pq_view(who, &g).await.protected, "device {who}");
    }
    // And the next hour starts.
    assert_eq!(again(&mut w, &carol_keys, alice, &g).await, k2);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// The list of the keys that came classically is bounded, and the id of
/// the current key never leaves it: the mark reads this very list, and
/// sixty-four other keys sent after it would otherwise light the mark
/// again for a key that did come under a classical seal (task По, round
/// 2, of internal/pq-plan.md).
#[tokio::test]
async fn the_current_key_is_never_pushed_out_of_the_list_of_those_that_came_classically() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.synced(alice, &g).await;
    assert!(w.pq_view(bob, &g).await.protected);
    let alice_keys = w.devices[alice].keys.clone();
    let current = w.current_key(bob, &g).await;
    let key = w.key_of(alice, &g, &current).await;
    let list = |w: &World| {
        let store = w.devices[bob].svc.store.clone();
        let name = format!("group.{g}.pq.classical");
        async move {
            let text = messenger_store::settings::get(&store, &name).await.unwrap().unwrap_or_default();
            text.split(',').filter(|id| !id.is_empty()).map(String::from).collect::<Vec<_>>()
        }
    };

    // The current key comes to bob's device in a NIP-44 wrap of the owner.
    let delivery = wire::KeyDelivery { group_id: g.clone(), keys: wire::encode_keys(std::slice::from_ref(&key)) };
    let o = dm_from_wrap(&w, &alice_keys, bob, wire::T_KEYS, &delivery, w.clock.now().secs(), false).await;
    w.run(bob, o).await;
    assert_eq!(list(&w).await, vec![current.0.clone()]);
    assert!(!w.pq_view(bob, &g).await.protected);

    // Then more keys than the list holds, the same way, in three notes.
    let many: Vec<GroupKey> = (0..crate::pq::MAX_CLASSICAL_KEYS + 26).map(|_| GroupKey::generate().unwrap()).collect();
    for part in many.chunks(30) {
        let delivery = wire::KeyDelivery { group_id: g.clone(), keys: wire::encode_keys(part) };
        let o = dm_from_wrap(&w, &alice_keys, bob, wire::T_KEYS, &delivery, w.clock.now().secs(), false).await;
        w.run(bob, o).await;
    }
    let kept = list(&w).await;
    assert_eq!(kept.len(), crate::pq::MAX_CLASSICAL_KEYS);
    assert!(kept.contains(&current.0), "the current key stays");
    assert_eq!(kept.last(), Some(&many.last().unwrap().id().0), "the newest are the ones kept");
    assert!(!kept.contains(&many[0].id().0), "the oldest of the others went");
    assert!(!w.pq_view(bob, &g).await.protected, "the mark stays off");

    // A key brought as it should is another id: the mark is back.
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    assert_ne!(w.current_key(bob, &g).await, current);
    assert!(w.pq_view(bob, &g).await.protected);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// A device whose secret is not the one the account's record names (the
/// account made its secret anew on another device) asks nobody for a key
/// the journal calls hybrid: the answer would be sealed to a key it cannot
/// open. It still opens what is sealed to the secret it holds, and it asks
/// at once when it is confirmed (task Пг of internal/pq-plan.md).
#[tokio::test]
async fn a_device_whose_secret_is_not_the_accounts_one_asks_for_no_protected_key_until_it_is() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.synced(alice, &g).await;
    assert!(w.pq_view(bob, &g).await.protected);

    // Bob's account makes its secret anew on another device: the record
    // on the relays is another key; this device keeps the old secret.
    w.pq.as_ref().unwrap().records.lock().unwrap().insert(w.pk(bob).as_hex().to_string(), kem(9).public_key().clone());
    assert!(!w.tpq(bob).ready(&w.pk(bob)).await);
    // Opening is no stricter: alice has not heard, and the envelope she
    // seals to the key of before opens here.
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let opened = w.current_key(alice, &g).await;
    assert!(w.ops(alice, &g).await.last().unwrap().hybrid);
    assert!(w.holds(bob, &g, &opened).await);

    // A key whose page never comes.
    let budgets = Budgets::one_envelope_a_page();
    w.pages_served = false;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    drop(budgets);
    for id in w.wants(bob, &g).await {
        w.pages_lost.insert(id);
    }
    w.pages_served = true;
    let lost = w.current_key(alice, &g).await;
    w.say(alice, &g, "under the lost key").await;
    w.ask_pages(bob, &g).await;
    assert!(!w.holds(bob, &g, &lost).await);
    assert!(w.keys_noted.iter().any(|(d, group)| *d == bob && group == &g), "the runtime was told a key is missing");
    // Nothing goes out, now or later.
    assert_eq!(w.request_keys(bob, &g).await, 0);
    w.wait(crate::pq::KEY_ASK_GAPS_SECS[2]);
    assert_eq!(w.request_keys(bob, &g).await, 0);

    // The device is confirmed: the secret of the record is here, and the
    // asking starts at once — nothing of it was spent while it waited.
    w.pq_heard(bob);
    w.tpq(bob).install(Some([9; 32]));
    assert!(w.tpq(bob).ready(&w.pk(bob)).await);
    w.pq_secret_changed(bob).await;
    assert_eq!(w.request_keys(bob, &g).await, 2, "to the owner, and a copy to bob's other devices");
    assert!(w.holds(bob, &g, &lost).await);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["under the lost key"]);
    assert!(w.pq_view(bob, &g).await.protected);
}

/// Row 90 of §11 of internal/pq-plan.md: a handler of the ingress waits
/// for no relay. Under the gate (`messenger_core::inbound::as_gated`) the
/// look for the key of the asker of a protected key runs behind: the
/// request is refused at once, without the turn of the asker spent, and
/// the next one is answered by what the look found.
#[tokio::test]
async fn under_the_gate_a_key_request_waits_for_no_relay_and_the_next_one_is_answered() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    // Alice's device knows bob's key; bob's has never looked for hers.
    w.tpq(alice).hear(&w.pk(bob), &kem(2).public_key().clone());
    w.tick();
    let upgrade = w.devices[alice].svc.maintain(&w.devices[alice].keys, &g).await.unwrap();
    w.run(alice, upgrade).await;
    let protected_id = w.current_key(alice, &g).await;
    assert!(w.ops(alice, &g).await.last().unwrap().hybrid);
    assert!(w.holds(bob, &g, &protected_id).await);
    let (alice_pk, bob_pk) = (w.pk(alice), w.pk(bob));
    assert!(GroupPq::key_of(&**w.tpq(bob), &alice_pk, &bob_pk).await.unwrap().is_none(), "bob's device does not hold her key");

    // An hour later (bob's device looked for her when the group was
    // upgraded, and asks no sooner: `asked_now`), the relays of bob's
    // device take the look and never answer.
    w.clock.0.fetch_add(ASK_GAP_SECS + 1, Ordering::SeqCst);
    w.pq.as_ref().unwrap().stalled.store(true, Ordering::SeqCst);
    let ask = wire::KeyRequest { group_id: g.clone(), keys: vec![protected_id.0.clone()] };
    let asks = w.tpq(bob).asks().len();
    let now = w.clock.now().secs();
    let alice_keys = w.devices[alice].keys.clone();
    let o = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        messenger_core::inbound::as_gated(dm_from(&w, &alice_keys, bob, wire::T_KEY_REQUEST, &ask, now)),
    )
    .await
    .expect("the handler waited for the relays");
    assert!(o.publish.is_empty(), "not answered while her key is not held");
    // The look runs behind, in a task of its own.
    for _ in 0..1000 {
        if w.tpq(bob).asks().len() > asks {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(w.tpq(bob).asks().len() > asks, "the look was started behind");

    // Now the relays answer. Her next request is refused still and starts
    // no look: she was asked for within the hour (`asked_now`, as the
    // runtime; before the fake modelled the throttle, this request started
    // a look that brought her key). Her record comes by the live
    // subscription of the key records of the members, and the request
    // after it, inside the five minutes of one answer, is answered.
    w.pq.as_ref().unwrap().stalled.store(false, Ordering::SeqCst);
    let asks = w.tpq(bob).asks().len();
    let o = messenger_core::inbound::as_gated(dm_from(&w, &alice_keys, bob, wire::T_KEY_REQUEST, &ask, now)).await;
    assert!(o.publish.is_empty(), "still not held: the first look never answered");
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
    assert_eq!(w.tpq(bob).asks().len(), asks, "no look again within the hour");
    w.pq_heard(alice);
    assert!(GroupPq::key_of(&**w.tpq(bob), &alice_pk, &bob_pk).await.unwrap().is_some(), "the subscription brought her key");
    let o = messenger_core::inbound::as_gated(dm_from(&w, &alice_keys, bob, wire::T_KEY_REQUEST, &ask, now)).await;
    assert_eq!(o.publish.len(), 1, "answered once the key came");
    // And then once in five minutes, as always.
    let o = messenger_core::inbound::as_gated(dm_from(&w, &alice_keys, bob, wire::T_KEY_REQUEST, &ask, now)).await;
    assert!(o.publish.is_empty());

    // Out of the gate (a command, a loop) the look is made at once, as before.
    let carol = Keys::generate();
    let carol_pk = me_of(&carol);
    w.pq.as_ref().unwrap().records.lock().unwrap().insert(carol_pk.as_hex().to_string(), kem(3).public_key().clone());
    assert!(!w.devices[bob].svc.pq_lacks(&g, &carol_pk, &bob_pk).await.unwrap());
}


/// The review of task 5б, row 90: under the gate a stale «no key» of the
/// invited made the admission of an accepted invitation bring a new key in
/// mixed envelopes, the newcomer getting it classically, where the look of
/// before found the record. The key of the invited is looked for when the
/// invitation is made (its wrap asks behind, `Ask::Held`): the admission
/// under the gate finds it held and keeps the protected key.
#[tokio::test]
async fn an_admission_under_the_gate_finds_the_key_of_the_invited() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_on(carol, 3);
    w.tpq(alice).hear(&w.pk(bob), &kem(2).public_key().clone());
    w.tick();
    let upgrade = w.devices[alice].svc.maintain(&w.devices[alice].keys, &g).await.unwrap();
    w.run(alice, upgrade).await;
    let protected_id = w.current_key(alice, &g).await;
    assert!(w.pq_view(alice, &g).await.protected);

    w.tick();
    let d = &w.devices[alice];
    let (invite, o) = d.svc.invite(&d.keys, &g, &w.pk(carol)).await.unwrap();
    w.run(alice, o).await;
    // The look made for the invitation, which the command did not wait for.
    let carol_pk = w.pk(carol);
    let alice_pk = w.pk(alice);
    for _ in 0..1000 {
        if w.tpq(alice).key_of(&carol_pk, &alice_pk).await.unwrap().is_some() {
            break;
        }
        tokio::task::yield_now().await;
    }
    // The relays of alice's device take a look and never answer from now.
    w.pq.as_ref().unwrap().stalled.store(true, Ordering::SeqCst);
    w.tick();
    let reply = wire::InviteReply { invite_id: invite.invite_id.clone(), group_id: g.clone(), accept: true };
    let carol_keys = w.devices[carol].keys.clone();
    let now = w.clock.now().secs();
    let o = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        messenger_core::inbound::as_gated(dm_from(&w, &carol_keys, alice, wire::T_INVITE_REPLY, &reply, now)),
    )
    .await
    .expect("the handler waited for the relays");
    w.run(alice, o).await;
    assert!(w.devices[alice].svc.need_log(&g).await.unwrap().state().is_member(&w.pk(carol)), "carol is let in");
    assert_eq!(w.current_key(alice, &g).await, protected_id, "no new key in mixed envelopes");
    assert!(w.pq_view(alice, &g).await.protected);
}

/// The review of task 5б, row 90, an acceptance after a look that found
/// nothing (the invited turned the protection on after the invitation):
/// under the gate the key is not held, and the admission is not made with
/// «no key» there — it is put off to a task out of the gate, which looks
/// for the key first and keeps the protected key.
#[tokio::test]
async fn an_acceptance_under_the_gate_without_the_key_is_admitted_out_of_it() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.tpq(alice).hear(&w.pk(bob), &kem(2).public_key().clone());
    w.tick();
    let upgrade = w.devices[alice].svc.maintain(&w.devices[alice].keys, &g).await.unwrap();
    w.run(alice, upgrade).await;
    let protected_id = w.current_key(alice, &g).await;
    assert!(w.pq_view(alice, &g).await.protected);

    w.tick();
    let d = &w.devices[alice];
    let (invite, o) = d.svc.invite(&d.keys, &g, &w.pk(carol)).await.unwrap();
    w.run(alice, o).await;
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
    // Carol has no record yet: whatever was looked for found nothing.
    assert!(w.tpq(alice).key_of(&w.pk(carol), &w.pk(alice)).await.unwrap().is_none());
    w.pq_on(carol, 3);
    w.tick();
    // A look made now answers after its round trip, not at once.
    w.pq.as_ref().unwrap().slow.store(true, Ordering::SeqCst);
    let reply = wire::InviteReply { invite_id: invite.invite_id.clone(), group_id: g.clone(), accept: true };
    let carol_keys = w.devices[carol].keys.clone();
    let now = w.clock.now().secs();
    let o = messenger_core::inbound::as_gated(dm_from(&w, &carol_keys, alice, wire::T_INVITE_REPLY, &reply, now)).await;
    assert_eq!(w.current_key(alice, &g).await, protected_id, "nothing was rekeyed under the gate");
    w.pq.as_ref().unwrap().slow.store(false, Ordering::SeqCst);
    w.run(alice, o).await;
    assert!(w.devices[alice].svc.need_log(&g).await.unwrap().state().is_member(&w.pk(carol)), "carol is let in");
    assert_eq!(w.current_key(alice, &g).await, protected_id, "no new key in mixed envelopes");
    assert!(w.pq_view(alice, &g).await.protected);
}

/// A protected group of alice with bob, an invitation of carol made while
/// carol had no record, carol's record published after it, and carol's
/// acceptance taken by alice's device under the gate: what it put off.
async fn an_acceptance_put_off(w: &mut World) -> (usize, usize, String, KeyId, Outcome) {
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.tpq(alice).hear(&w.pk(bob), &kem(2).public_key().clone());
    w.tick();
    let upgrade = w.devices[alice].svc.maintain(&w.devices[alice].keys, &g).await.unwrap();
    w.run(alice, upgrade).await;
    let protected_id = w.current_key(alice, &g).await;
    w.tick();
    let d = &w.devices[alice];
    let (invite, o) = d.svc.invite(&d.keys, &g, &w.pk(carol)).await.unwrap();
    w.run(alice, o).await;
    w.pq_on(carol, 3);
    w.tick();
    let reply = wire::InviteReply { invite_id: invite.invite_id.clone(), group_id: g.clone(), accept: true };
    let carol_keys = w.devices[carol].keys.clone();
    let now = w.clock.now().secs();
    let o = messenger_core::inbound::as_gated(dm_from(w, &carol_keys, alice, wire::T_INVITE_REPLY, &reply, now)).await;
    assert_eq!(o.admit, vec![(g.clone(), w.pk(carol))], "put off out of the gate");
    (alice, carol, g, protected_id, o)
}

/// The second review of task 5б, F: an acceptance put off out of the gate
/// is not honoured when the invited was let in and removed meanwhile.
#[tokio::test]
async fn an_acceptance_put_off_lets_in_nobody_who_was_let_in_and_removed_meanwhile() {
    let mut w = World::with_pq();
    let (alice, carol, g, _, put_off) = an_acceptance_put_off(&mut w).await;
    let carol_pk = w.pk(carol);
    let d = &w.devices[alice];
    let o = d.svc.admit(&d.keys, &g, &carol_pk).await.unwrap();
    w.run(alice, o).await;
    w.tick();
    w.act(alice, &g, OpBody::Remove { who: carol_pk.clone() }).await.unwrap();
    assert!(!w.devices[alice].svc.need_log(&g).await.unwrap().state().is_member(&carol_pk));
    w.run(alice, put_off).await;
    assert!(!w.devices[alice].svc.need_log(&g).await.unwrap().state().is_member(&carol_pk), "not let in again");
}

/// The second review of task 5б, F: an acceptance put off out of the gate
/// is not honoured past the term of the invitation.
#[tokio::test]
async fn an_acceptance_put_off_past_the_term_of_the_invitation_lets_in_nobody() {
    let mut w = World::with_pq();
    let (alice, carol, g, _, put_off) = an_acceptance_put_off(&mut w).await;
    w.clock.0.fetch_add(wire::INVITE_TTL_SECS + 1, Ordering::SeqCst);
    w.run(alice, put_off).await;
    assert!(!w.devices[alice].svc.need_log(&g).await.unwrap().state().is_member(&w.pk(carol)));
}

/// The second review of task 5б, E: an acceptance put off out of the gate
/// and lost (the process stopped before it ran) is honoured by the sweep
/// the runtime makes at the start of a session (`accepted_waiting`), with
/// the protected key kept; and only once.
#[tokio::test]
async fn an_acceptance_put_off_and_lost_is_honoured_at_the_next_start() {
    let mut w = World::with_pq();
    let (alice, carol, g, protected_id, put_off) = an_acceptance_put_off(&mut w).await;
    drop(put_off);
    let d = &w.devices[alice];
    let mark = GroupService::put_off_mark(&g, &w.pk(carol));
    assert!(messenger_store::settings::get(&d.svc.store, &mark).await.unwrap().is_some(), "marked as put off");
    let waiting = d.svc.accepted_waiting(&d.keys).await.unwrap();
    assert_eq!(waiting, vec![(g.clone(), w.pk(carol))]);
    let o = d.svc.admit_accepted(&d.keys, &g, &w.pk(carol)).await.unwrap();
    assert!(messenger_store::settings::get(&d.svc.store, &mark).await.unwrap().is_some(), "the mark stays until what was made went out");
    w.run(alice, o).await;
    w.devices[alice].svc.put_off_done(&g, &w.pk(carol)).await.unwrap();
    assert!(w.devices[alice].svc.need_log(&g).await.unwrap().state().is_member(&w.pk(carol)), "carol is let in");
    assert_eq!(w.current_key(alice, &g).await, protected_id, "no new key in mixed envelopes");
    let d = &w.devices[alice];
    assert!(d.svc.accepted_waiting(&d.keys).await.unwrap().is_empty(), "nothing left to honour");
    assert!(messenger_store::settings::get(&d.svc.store, &mark).await.unwrap().is_none(), "the mark taken off");
}

/// Row 138 of §11 of internal/pq-plan.md, round 2: the notes of a group
/// that a person's action sends — an invitation, the welcome of an
/// approved request, the welcome of an acceptance put off — tell of the
/// group and carry its keys, so they go under NIP-44 only on the word of
/// the relays, as a message does. While the relays say nothing of the
/// key of the guest the invitation and the approval are refused before
/// anything is kept, and the acceptance put off waits as it does for a
/// key not asked, its mark kept; with the word each goes. Before the
/// change all three left under NIP-44 at once.
#[tokio::test]
async fn the_notes_of_an_admission_wait_for_the_word_of_the_relays() {
    let mut w = World::with_pq();
    let (alice, carol, g, _, put_off) = an_acceptance_put_off(&mut w).await;
    drop(put_off);
    let dave = w.person().await;
    let erin = w.person().await;
    let link = w.devices[alice].group(&g).await.unwrap().link.expect("managers have the link");
    assert_eq!(w.open_link(erin, &link).await.membership, "requested");
    w.tick();
    let silent = |on: bool| w.pq.as_ref().unwrap().wordless.store(on, Ordering::SeqCst);
    let d = &w.devices[alice];
    let mark = GroupService::put_off_mark(&g, &w.pk(carol));
    let ops = w.ops(alice, &g).await.len();
    let sent_before = d.svc.invites("out").await.unwrap().len();

    silent(true);
    let waits = d.svc.admit_accepted(&d.keys, &g, &w.pk(carol)).await.unwrap_err();
    assert!(matches!(&waits, MessengerError::Transport(why) if why == crate::service::ERR_KEY_NOT_ASKED), "{waits}");
    assert!(messenger_store::settings::get(&d.svc.store, &mark).await.unwrap().is_some(), "the mark stays");
    let refused = d.svc.invite(&d.keys, &g, &w.pk(dave)).await.unwrap_err();
    assert!(matches!(&refused, MessengerError::Invalid(code) if code == messenger_dm::PEER_KEY_UNKNOWN), "{refused}");
    assert_eq!(d.svc.invites("out").await.unwrap().len(), sent_before, "no invitation is kept");
    let refused = d.svc.approve_request(&d.keys, &g, &w.pk(erin)).await.unwrap_err();
    assert!(matches!(&refused, MessengerError::Invalid(code) if code == messenger_dm::PEER_KEY_UNKNOWN), "{refused}");
    assert_eq!(w.ops(alice, &g).await.len(), ops, "nobody was let in");
    assert_eq!(w.devices[alice].group(&g).await.unwrap().requests.len(), 1, "the request is still there");

    // The relays answer: carol has a key, dave and erin have none.
    silent(false);
    let d = &w.devices[alice];
    let o = d.svc.admit_accepted(&d.keys, &g, &w.pk(carol)).await.unwrap();
    w.run(alice, o).await;
    let d = &w.devices[alice];
    let (_, o) = d.svc.invite(&d.keys, &g, &w.pk(dave)).await.unwrap();
    w.run(alice, o).await;
    w.tick();
    let d = &w.devices[alice];
    let o = d.svc.approve_request(&d.keys, &g, &w.pk(erin)).await.unwrap();
    w.run(alice, o).await;
    let state = w.devices[alice].svc.need_log(&g).await.unwrap();
    assert!(state.state().is_member(&w.pk(carol)) && state.state().is_member(&w.pk(erin)));
}

/// Row 138, round 3: a request to be let into a private group names the
/// group, tells who asks and carries up to 300 typed characters, and it
/// goes to every manager of the link by a command of a person. It is a
/// wrap with words as an invitation is: under NIP-44 only on the word of
/// the relays about each of those asked. While the relays say nothing
/// the link opens nothing — no group, no request kept, nothing sent;
/// with the word the request goes. Before the change it left under
/// NIP-44 at once.
#[tokio::test]
async fn a_request_to_be_let_in_waits_for_the_word_of_the_relays() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let erin = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    let link = w.devices[alice].group(&g).await.unwrap().link.expect("managers have the link");
    w.pq_on(erin, 5);
    w.tick();
    let silent = |on: bool| w.pq.as_ref().unwrap().wordless.store(on, Ordering::SeqCst);

    silent(true);
    let d = &w.devices[erin];
    let refused = d.svc.open_link(&d.keys, &link, "it is erin, from the fifth floor").await.unwrap_err();
    assert!(matches!(&refused, MessengerError::Invalid(code) if code == messenger_dm::PEER_KEY_UNKNOWN), "{refused}");
    assert!(d.group(&g).await.is_none(), "no group of a request that did not go");
    let kept = messenger_store::groups::request(&d.svc.store, &g, d.pk().as_hex(), "out").await.unwrap();
    assert!(kept.is_none(), "no request is kept");

    // The relays answer: alice has no record.
    silent(false);
    assert_eq!(w.open_link(erin, &link).await.membership, "requested");
    assert_eq!(w.devices[alice].group(&g).await.unwrap().requests.len(), 1, "the managers have the request");
}

impl World {
    /// The relays say nothing to device `i` of the key record of `who`
    /// from now on, or answer about them again.
    fn silent_of(&self, i: usize, who: usize, on: bool) {
        let mut silent = self.tpq(i).silent_of.lock().unwrap();
        match on {
            true => silent.insert(self.pk(who).as_hex().to_string()),
            false => silent.remove(self.pk(who).as_hex()),
        };
    }

    /// The care of the key of `group` on device `i`, as the runtime
    /// calls it when a key waits for a word: whether it still waits.
    async fn care(&mut self, i: usize, group: &str) -> bool {
        self.tick();
        let d = &self.devices[i];
        let o = Box::pin(d.svc.maintain(&d.keys, group)).await.unwrap();
        let waits = o.waits.iter().any(|g| g == group);
        self.run(i, o).await;
        waits
    }
}

/// Row 138, round 7: silence is not «no record» for the envelope of a
/// group key either. The relays say nothing of carol while the owner
/// removes dave: the removal brings its key at once, to the owner and to
/// bob by what is known of them, and to carol in no envelope — before, a
/// look that found nothing read as «no key» and she got the classical
/// one. The key is owed to her and the word about her wanted; the care
/// of the key hands nothing over while the silence lasts; when the
/// relays say she has no record the key reaches her in a gift wrap, by
/// that word.
#[tokio::test]
async fn a_new_key_is_not_sealed_to_a_holder_the_relays_say_nothing_of_and_is_handed_over_when_they_do() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let dave = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    for p in [bob, carol, dave] {
        w.bring(alice, &g, p).await;
    }
    let old_id = w.current_key(alice, &g).await;
    let old = w.key_of(alice, &g, &old_id).await;
    w.wait(ASK_GAP_SECS + 1);
    w.silent_of(alice, carol, true);

    w.act(alice, &g, OpBody::Remove { who: w.pk(dave) }).await.unwrap();
    let new_id = w.current_key(alice, &g).await;
    assert_ne!(new_id, old_id, "the removal is not held up");
    let (op, envelopes) = w.keyed_op(&g, &old, &new_id);
    assert!(wire::envelope_of(&w.pk(carol), &envelopes).is_none(), "no envelope for carol");
    assert!(wire::envelope_of(&w.pk(bob), &envelopes).is_some() && wire::envelope_of(&w.pk(alice), &envelopes).is_some());
    assert_eq!(envelopes.len(), 2);
    assert!(!op.hybrid);
    assert!(w.holds(bob, &g, &new_id).await && !w.holds(carol, &g, &new_id).await);
    assert_eq!(w.devices[alice].svc.pq_owed(&g).await.unwrap(), vec![w.pk(carol).as_hex().to_string()], "the key is owed to her");
    assert!(w.tpq(alice).wanted.lock().unwrap().contains(&w.pk(carol).as_hex().to_string()), "and the word about her wanted");

    // The relays keep silent: nothing is handed over, and the group
    // goes on waiting.
    assert!(w.care(alice, &g).await, "the group still waits for the word");
    assert!(!w.holds(carol, &g, &new_id).await);
    assert_eq!(w.current_key(alice, &g).await, new_id, "and no other key is brought for it");

    // The relays answer: carol has no record. The key goes to her.
    w.silent_of(alice, carol, false);
    assert!(!w.care(alice, &g).await, "nothing waits any more");
    assert!(w.holds(carol, &g, &new_id).await, "the key reached her");
    assert!(w.devices[alice].svc.pq_owed(&g).await.unwrap().is_empty());
    w.say(alice, &g, "after").await;
    assert_eq!(w.devices[carol].texts(&g).await.last().map(String::as_str), Some("after"));
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// Row 138, round 7, the delivery that brings a new key. Carol came
/// beside the protected key and has turned the protection on; the
/// relays say nothing of her when the owner's device comes to hand the
/// key over. Before, «no key held» was «no key»: the group got a new key
/// in mixed envelopes, hers classical, and the mark went off for
/// everybody. Now nothing goes to her and no key is brought while the
/// silence lasts, and when her record is found the protected key itself
/// reaches her in a hybrid wrap: the group stays protected under it.
#[tokio::test]
async fn a_protected_key_waits_for_the_word_about_a_member_who_came_beside_it_and_goes_to_her_hybrid() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.act(alice, &g, OpBody::SetRole { who: w.pk(bob), role: Role::Admin }).await.unwrap();
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    // Bob invites carol, of whom the relays say «no record» then.
    w.tick();
    let who = w.pk(carol);
    let (invite, o) = w.devices[bob].svc.invite(&w.devices[bob].keys, &g, &who).await.unwrap();
    w.run(bob, o).await;
    w.tick();
    let upgrade = w.devices[alice].svc.maintain(&w.devices[alice].keys, &g).await.unwrap();
    let protected_id = w.current_key(alice, &g).await;
    assert!(w.ops(alice, &g).await.last().unwrap().hybrid);
    // The relays say nothing of carol to the owner's device from now on.
    // She accepts, and bob, who has not heard of the key and knows she
    // has no record, lets her in. Then she turns the protection on, and
    // the relays say nothing of her to bob either.
    w.silent_of(alice, carol, true);
    w.tick();
    let o = w.devices[carol].svc.answer_invite(&w.devices[carol].keys, &invite.invite_id, true).await.unwrap();
    w.run(carol, o).await;
    w.pq_on(carol, 3);
    w.silent_of(bob, carol, true);
    w.run(alice, upgrade).await;
    assert!(w.care(alice, &g).await, "the group waits for the word about carol");
    assert_eq!(w.current_key(alice, &g).await, protected_id, "no new key in mixed envelopes for her");
    assert!(!w.holds(carol, &g, &protected_id).await, "and nothing went to her");

    // The relays answer the owner's device: her record is found, and the
    // protected key goes to her as it is.
    w.silent_of(alice, carol, false);
    assert!(!w.care(alice, &g).await, "nothing waits any more");
    assert!(w.holds(carol, &g, &protected_id).await, "the protected key reached her");
    for d in [alice, carol] {
        assert_eq!(w.current_key(d, &g).await, protected_id, "device {d}");
        assert!(w.pq_view(d, &g).await.protected, "device {d}");
    }
    w.say(carol, &g, "hello").await;
    assert_eq!(w.devices[alice].texts(&g).await, vec!["hello"]);
}

/// Row 138, round 7, the key-request path: a member whose envelope
/// never came asks for the key, and the answer is a gift wrap with it.
/// While the relays say nothing of the asker there is no answer — before
/// it left under NIP-44 at once — the key is owed, the turn is not
/// spent, and the care of the key hands it over when the word came.
#[tokio::test]
async fn a_key_asked_for_is_not_answered_classically_into_silence_and_is_handed_over_when_the_word_came() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    let key = w.current_key(alice, &g).await;
    w.wait(ASK_GAP_SECS + 1);
    w.silent_of(alice, bob, true);
    let ask = wire::KeyRequest { group_id: g.clone(), keys: vec![key.0.clone()] };
    let now = w.clock.now().secs();
    let bob_keys = w.devices[bob].keys.clone();
    let o = dm_from(&w, &bob_keys, alice, wire::T_KEY_REQUEST, &ask, now).await;
    assert!(o.publish.is_empty(), "no answer while the relays say nothing of bob");
    assert_eq!(o.waits, vec![g.clone()], "the host is told to come back");
    assert_eq!(w.devices[alice].svc.pq_owed(&g).await.unwrap(), vec![w.pk(bob).as_hex().to_string()]);
    assert!(w.care(alice, &g).await, "still silent: still owed");

    // The relays answer: bob has no record. The key is handed over by
    // the care of the key, and a request after it is answered at once.
    w.silent_of(alice, bob, false);
    w.tick();
    let d = &w.devices[alice];
    let o = d.svc.maintain(&d.keys, &g).await.unwrap();
    assert_eq!((o.publish.len(), o.waits.is_empty()), (1, true), "one gift wrap with the key, and nothing waits");
    w.run(alice, o).await;
    assert!(w.devices[alice].svc.pq_owed(&g).await.unwrap().is_empty());
    let o = dm_from(&w, &bob_keys, alice, wire::T_KEY_REQUEST, &ask, now).await;
    assert_eq!(o.publish.len(), 1, "the turn was not spent by the silence");
}

/// The third re-review of the branch, 9: a mark of a put-off admission
/// whose invitation is no longer kept is taken off by the sweep.
#[tokio::test]
async fn a_put_off_mark_whose_invitation_is_gone_is_taken_off() {
    let mut w = World::with_pq();
    let (alice, carol, g, _, put_off) = an_acceptance_put_off(&mut w).await;
    drop(put_off);
    let d = &w.devices[alice];
    let mark = GroupService::put_off_mark(&g, &w.pk(carol));
    assert!(messenger_store::settings::get(&d.svc.store, &mark).await.unwrap().is_some(), "marked as put off");
    for r in messenger_store::groups::invites(&d.svc.store, "out", &[]).await.unwrap() {
        messenger_store::groups::delete_invite(&d.svc.store, &r.invite_id).await.unwrap();
    }
    assert!(d.svc.accepted_waiting(&d.keys).await.unwrap().is_empty());
    assert!(messenger_store::settings::get(&d.svc.store, &mark).await.unwrap().is_none(), "the mark taken off");
}

/// A protected group of three, each with a key: the owner, an admin, a
/// member.
async fn protected_team(w: &mut World) -> (usize, usize, usize, String) {
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    for (i, seed) in [(alice, 1), (bob, 2), (carol, 3)] {
        w.pq_on(i, seed);
    }
    for i in [alice, bob, carol] {
        w.pq_heard(i);
    }
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    w.act(alice, &g, OpBody::SetRole { who: w.pk(bob), role: Role::Admin }).await.unwrap();
    w.synced(alice, &g).await;
    for d in [alice, bob, carol] {
        assert!(w.pq_view(d, &g).await.protected, "device {d}");
    }
    (alice, bob, carol, g)
}

/// Row 139 of §11 of internal/pq-plan.md: the archive put the keys of the
/// groups into a sync vault the nsec alone opens; once the vault is closed
/// (made anew under the passphrase v2), the current key that sat in it is
/// known exposed here — the mark goes off on this device, and the
/// manager's device brings a new key at once, in hybrid envelopes alone,
/// whatever the floor of an hour says (the group became protected by an
/// upgrade a moment ago). Told again (another device of the account, a
/// later look), the closing passes the new key by: it is dated after.
#[tokio::test]
async fn a_key_that_sat_in_a_vault_the_nsec_alone_opens_is_changed_by_a_manager_once_the_vault_closes() {
    let mut w = World::with_pq();
    let (alice, bob, carol, g) = protected_team(&mut w).await;
    let upgraded = messenger_store::settings::get(&w.devices[alice].svc.store, &format!("group.{g}.pq.upgraded")).await.unwrap();
    assert!(upgraded.is_some(), "the group became protected by an upgrade of this device: the floor would hold a key that came classically");
    let k0 = w.current_key(alice, &g).await;
    let ops = w.ops(alice, &g).await.len();

    // The pass of the runtime, in the very second the key was brought:
    // what a second cannot tell, the pass marks.
    let closed_at = w.ops(alice, &g).await.iter().find(|o| o.key.as_ref() == Some(&k0)).unwrap().created_at;
    w.devices[alice].svc.note_vault_closed_at(closed_at).await.unwrap();
    assert!(w.pq_view(alice, &g).await.protected, "the second alone does not tell");
    assert!(w.devices[alice].svc.pq_vault_closed(&g, closed_at).await.unwrap());
    let v = w.pq_view(alice, &g).await;
    assert!(v.applies && !v.protected && v.missing.is_empty(), "{v:?}");
    for d in [bob, carol] {
        assert!(w.pq_view(d, &g).await.protected, "device {d}: the mark is of the device whose vault it was");
    }

    // What the runtime does then: the group looks at its mark again.
    w.pq_refresh(alice, &g).await;
    let k1 = w.current_key(alice, &g).await;
    assert_ne!(k1, k0, "a new key");
    let all = w.ops(alice, &g).await;
    assert_eq!(all.len(), ops + 1, "one operation");
    let last = all.last().unwrap();
    assert_eq!((last.body.clone(), last.author.clone(), last.hybrid), (OpBody::RotateKey, w.pk(alice), true));
    assert!(last.created_at > closed_at);
    for d in [alice, bob, carol] {
        assert!(w.pq_view(d, &g).await.protected, "device {d}");
        assert_eq!(w.current_key(d, &g).await, k1, "device {d}");
    }

    // The same closing told again: nothing is marked, nothing is brought.
    assert!(!w.devices[alice].svc.pq_vault_closed(&g, closed_at).await.unwrap());
    w.wait(100_000);
    w.synced(alice, &g).await;
    assert_eq!(w.ops(alice, &g).await.len(), ops + 1);
    assert!(w.pq_view(alice, &g).await.protected);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// A member who manages nothing cannot change the key: their device asks
/// the managers (`group.key.exposed`), the owner's device takes the word
/// once for the key and brings a new one, and the mark is back on every
/// device. Words for a key that is not current, from somebody who holds
/// no key, again for the same key, or for a key younger than a day change
/// nothing.
#[tokio::test]
async fn a_member_whose_vault_held_the_key_asks_the_managers_and_the_owner_brings_a_new_one_once() {
    let mut w = World::with_pq();
    let (alice, bob, carol, g) = protected_team(&mut w).await;
    let k0 = w.current_key(alice, &g).await;
    let ops = w.ops(alice, &g).await.len();
    // The key is older than the floor: a word for it is taken.
    w.wait(crate::pq::KEY_EXPOSED_AGAIN_SECS);
    let closed_at = w.clock.now().secs();
    w.devices[carol].svc.note_vault_closed_at(closed_at).await.unwrap();
    assert!(w.devices[carol].svc.pq_vault_closed(&g, closed_at).await.unwrap());
    assert!(!w.pq_view(carol, &g).await.protected);
    for d in [alice, bob] {
        assert!(w.pq_view(d, &g).await.protected, "device {d}");
    }

    // What the runtime does then: the group looks again, and the member's
    // device tells the managers.
    w.pq_refresh(carol, &g).await;
    assert!(w.sent.iter().any(|(from, _)| *from == carol), "the member's device told the managers");
    let k1 = w.current_key(alice, &g).await;
    assert_ne!(k1, k0, "the owner brought a new key");
    // Both managers heard at once: here, with no wait between them, both
    // may change it (in the app the admin waits 2–8 s for the owner's) —
    // one change more, no harm, as two managers upgrading at once.
    let all = w.ops(alice, &g).await;
    assert!((ops + 1..=ops + 2).contains(&all.len()), "{} operations after {ops}", all.len());
    assert!(all[ops..].iter().all(|o| o.hybrid && o.body == OpBody::RotateKey));
    for d in [alice, bob, carol] {
        assert!(w.pq_view(d, &g).await.protected, "device {d}");
        assert_eq!(w.current_key(d, &g).await, k1, "device {d}");
    }

    // Nothing more: the same look again, the member's next looks.
    let sent = w.sent.len();
    w.pq_refresh(carol, &g).await;
    w.synced(carol, &g).await;
    assert_eq!(w.sent.len(), sent, "nothing is asked for a key that sat in no such vault");

    // Words that are not to be taken.
    let carol_keys = w.devices[carol].keys.clone();
    let stranger = Keys::generate();
    let now = w.clock.now().secs();
    for (from, key) in [(&carol_keys, k0.0.clone()), (&stranger, k1.0.clone()), (&carol_keys, "zz".repeat(16))] {
        let body = wire::KeyExposed { group_id: g.clone(), key };
        let o = dm_from_wrap(&w, from, alice, wire::T_KEY_EXPOSED, &body, now, true).await;
        assert!(o.maintain.is_empty() && o.publish.is_empty(), "{o:?}");
    }
    // The member again, for the new key, within the day: passed by — the
    // key is younger than the floor.
    let body = wire::KeyExposed { group_id: g.clone(), key: k1.0.clone() };
    let o = dm_from_wrap(&w, &carol_keys, alice, wire::T_KEY_EXPOSED, &body, now, true).await;
    assert!(o.maintain.is_empty());
    assert!(w.pq_view(alice, &g).await.protected);
    // After the day, a word of a holder for the current key counts again.
    w.wait(crate::pq::KEY_EXPOSED_EVERY_SECS);
    let now = w.clock.now().secs();
    let o = dm_from_wrap(&w, &carol_keys, alice, wire::T_KEY_EXPOSED, &body, now, true).await;
    assert_eq!(o.maintain, vec![g.clone()]);
    // A member's device takes no such word: it manages nothing.
    let alice_keys = w.devices[alice].keys.clone();
    let o = dm_from_wrap(&w, &alice_keys, carol, wire::T_KEY_EXPOSED, &body, now, true).await;
    assert!(o.maintain.is_empty());
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// Members of one group whose vaults close on one day: the first word for
/// a key older than a day brings a new key; the words of the others for
/// that new key, the same day, bring nothing — the key is younger than the
/// floor every manager reads from the journal, whichever manager is asked.
/// A member who still asks after the day has it changed once more, for
/// everyone who closed before.
#[tokio::test]
async fn words_of_many_members_within_a_day_bring_one_new_key() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let members: Vec<usize> = {
        let mut v = Vec::new();
        for _ in 0..4 {
            v.push(w.person().await);
        }
        v
    };
    for (n, i) in std::iter::once(alice).chain(members.iter().copied()).enumerate() {
        w.pq_on(i, n as u8 + 1);
    }
    for i in std::iter::once(alice).chain(members.iter().copied()) {
        w.pq_heard(i);
    }
    let g = w.create(alice, GroupKind::Private, "Many", true).await;
    for &m in &members {
        w.bring(alice, &g, m).await;
    }
    w.synced(alice, &g).await;
    let k0 = w.current_key(alice, &g).await;
    assert!(w.pq_view(alice, &g).await.protected);
    w.wait(crate::pq::KEY_EXPOSED_AGAIN_SECS);
    let ops = w.ops(alice, &g).await.len();

    // The first member's vault closes: one new key.
    let first = members[0];
    let at = w.clock.now().secs();
    w.devices[first].svc.note_vault_closed_at(at).await.unwrap();
    w.pq_refresh(first, &g).await;
    let k1 = w.current_key(alice, &g).await;
    assert_ne!(k1, k0);
    assert_eq!(w.ops(alice, &g).await.len(), ops + 1);

    // The others close through the day, each after the new key: each asks,
    // none is taken.
    for &m in &members[1..] {
        w.wait(3600);
        let at = w.clock.now().secs();
        w.devices[m].svc.note_vault_closed_at(at).await.unwrap();
        let sent = w.sent.len();
        w.pq_refresh(m, &g).await;
        assert!(w.sent.len() > sent, "device {m} asked");
        assert_eq!(w.current_key(alice, &g).await, k1, "device {m}: the key is younger than a day");
    }
    assert_eq!(w.ops(alice, &g).await.len(), ops + 1, "one new key in the day");

    // After the day, the member asks again: one more, for all of them.
    w.wait(crate::pq::KEY_EXPOSED_AGAIN_SECS);
    w.pq_refresh(members[1], &g).await;
    let k2 = w.current_key(alice, &g).await;
    assert_ne!(k2, k1);
    for &m in &members[2..] {
        w.pq_refresh(m, &g).await;
    }
    assert_eq!(w.ops(alice, &g).await.len(), ops + 2);
    for i in std::iter::once(alice).chain(members.iter().copied()) {
        assert!(w.pq_view(i, &g).await.protected, "device {i}");
        assert_eq!(w.current_key(i, &g).await, k2, "device {i}");
    }
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// No new key could be hybrid — a holder has no post-quantum key here —
/// so a member whose vault held the key does not ask: a change would bring
/// nothing the mark could say.
#[tokio::test]
async fn a_member_does_not_ask_while_a_holder_has_no_post_quantum_key() {
    let mut w = World::with_pq();
    let (alice, _bob, carol, g) = protected_team(&mut w).await;
    let eve = w.person().await;
    w.bring(alice, &g, eve).await;
    w.synced(carol, &g).await;
    w.wait(crate::pq::KEY_EXPOSED_AGAIN_SECS);
    let k = w.current_key(carol, &g).await;
    let at = w.clock.now().secs();
    w.devices[carol].svc.note_vault_closed_at(at).await.unwrap();
    let v = w.pq_view(carol, &g).await;
    assert!(v.applies && !v.missing.is_empty() && !v.protected, "{v:?}");
    let sent = w.sent.len();
    w.pq_refresh(carol, &g).await;
    w.synced(carol, &g).await;
    assert!(w.sent[sent..].iter().all(|(from, _)| *from != carol), "nothing asked");
    assert_eq!(w.current_key(alice, &g).await, k);
}

/// A group with open history joined after the vault closed: the keys it
/// hands over never lay in this account's vault, though they are dated
/// before the moment — nothing is exposed, nothing is asked.
#[tokio::test]
async fn a_group_joined_after_the_vault_closed_is_not_exposed() {
    let mut w = World::with_pq();
    let (alice, _bob, _carol, g) = protected_team(&mut w).await;
    let dave = w.person().await;
    w.pq_on(dave, 4);
    w.pq_heard(dave);
    for i in 0..w.devices.len() {
        w.pq_heard(i);
    }
    w.wait(crate::pq::KEY_EXPOSED_AGAIN_SECS);
    let k0 = w.current_key(alice, &g).await;
    let announced = w.ops(alice, &g).await.iter().find(|o| o.key.as_ref() == Some(&k0)).unwrap().created_at;
    w.wait(60);
    let closed_at = w.clock.now().secs();
    assert!(announced < closed_at);
    w.devices[dave].svc.note_vault_closed_at(closed_at).await.unwrap();
    w.wait(60);
    w.bring(alice, &g, dave).await;
    w.synced(dave, &g).await;
    assert_eq!(w.current_key(dave, &g).await, k0, "the key of before, handed over");
    let sent = w.sent.len();
    w.pq_refresh(dave, &g).await;
    assert!(w.pq_view(dave, &g).await.protected);
    assert_eq!(w.sent.len(), sent, "nothing asked");
    assert_eq!(w.current_key(alice, &g).await, k0);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// The moment is kept for good and read at every look: a change of key
/// dated before it that reaches the device after the pass (its device was
/// away) is exposed too, and so is the key of a device that never saw the
/// vault open and only knows the moment the vault it is bound to was made
/// anew (`crate::vault::vault_step`, `lineage`).
#[tokio::test]
async fn a_key_dated_before_the_moment_counts_whenever_it_comes() {
    let mut w = World::with_pq();
    let (alice, bob, carol, g) = protected_team(&mut w).await;
    // Carol is away; the owner changes the key.
    w.offline(carol);
    w.wait(60);
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let k1 = w.current_key(alice, &g).await;
    // A day on (a word for a younger key is not taken), Carol's vault
    // closes; the pass on her device sees the key of before only.
    w.wait(crate::pq::KEY_EXPOSED_AGAIN_SECS);
    let closed_at = w.clock.now().secs();
    w.devices[carol].svc.note_vault_closed_at(closed_at).await.unwrap();
    w.devices[carol].svc.pq_vault_closed(&g, closed_at).await.unwrap();
    // She is back: the change dated before the moment comes now.
    w.online(carol).await;
    w.synced(carol, &g).await;
    let k2 = w.current_key(carol, &g).await;
    assert_ne!(k2, k1, "her word for the key that came late brought another one");
    for d in [alice, bob, carol] {
        assert!(w.pq_view(d, &g).await.protected, "device {d}");
        assert_eq!(w.current_key(d, &g).await, k2, "device {d}");
    }

    // The owner's other device, which never saw a vault open: the moment
    // of the vault made anew alone.
    let ops = w.ops(alice, &g).await.len();
    w.wait(60);
    let made_anew = w.clock.now().secs() - 1;
    w.devices[alice].svc.note_vault_closed_at(made_anew).await.unwrap();
    assert!(!w.pq_view(alice, &g).await.protected);
    w.synced(alice, &g).await;
    assert_eq!(w.ops(alice, &g).await.len(), ops + 1);
    assert!(w.pq_view(alice, &g).await.protected, "the new key is dated after the moment");
    // An earlier moment told later changes nothing.
    w.devices[alice].svc.note_vault_closed_at(made_anew - 100).await.unwrap();
    assert!(w.pq_view(alice, &g).await.protected);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

impl World {
    /// The gift wraps for the account of device `to` sent since `mark`,
    /// whichever way they were routed (to an inbox, to my own relays, to
    /// a server).
    fn notes_to(&self, mark: usize, to: usize) -> usize {
        let pk = self.pk(to);
        self.sent[mark..]
            .iter()
            .filter(|(_, out)| match out {
                Outbound::PublishToInbox { event, .. } | Outbound::PublishScoped { event, .. } | Outbound::PublishOwn { event } => {
                    event.json["kind"] == 1059 && event.json["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t[0] == "p" && t[1] == pk.as_hex()))
                }
                _ => false,
            })
            .count()
    }

    async fn is_in(&self, i: usize, group: &str, who: usize) -> bool {
        self.devices[i].svc.need_log(group).await.unwrap().state().is_member(&self.pk(who))
    }
}

/// Row 138, round 8, B1: the welcome sent when somebody else was faster
/// carries keys of the group like the welcome of an admission, and goes
/// by the same word. Carol accepts the owner's invitation while the
/// relays say nothing of her to the owner's device: under the gate the
/// acceptance is put off — in a group whose key is no protected one too,
/// where it used to be honoured at once — and bob lets her in meanwhile.
/// The task out of the gate then finds her a member: before, it sent her
/// a welcome under NIP-44 there and then; now it waits as an admission
/// does (the mark stays, the word is wanted), and sends the welcome when
/// the relays have spoken.
#[tokio::test]
async fn the_welcome_when_somebody_was_faster_waits_for_the_word_of_the_relays() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.act(alice, &g, OpBody::SetRole { who: w.pk(bob), role: Role::Admin }).await.unwrap();
    w.tick();
    let carol_pk = w.pk(carol);
    let (invite, o) = w.devices[alice].svc.invite(&w.devices[alice].keys, &g, &carol_pk).await.unwrap();
    w.run(alice, o).await;
    w.wait(ASK_GAP_SECS + 1);
    w.silent_of(alice, carol, true);
    let reply = wire::InviteReply { invite_id: invite.invite_id.clone(), group_id: g.clone(), accept: true };
    let carol_keys = w.devices[carol].keys.clone();
    let now = w.clock.now().secs();
    let put_off = messenger_core::inbound::as_gated(dm_from(&w, &carol_keys, alice, wire::T_INVITE_REPLY, &reply, now)).await;
    assert_eq!(put_off.admit, vec![(g.clone(), carol_pk.clone())], "nothing is known of her: put off out of the gate, protected key or not");
    assert!(put_off.publish.is_empty() && put_off.notes.is_empty(), "{:?}", put_off.notes);
    assert!(!w.is_in(alice, &g, carol).await);
    let put_off_mark = GroupService::put_off_mark(&g, &carol_pk);

    // Bob, to whose device the relays say she has no record, is faster.
    w.tick();
    let o = w.devices[bob].svc.admit(&w.devices[bob].keys, &g, &carol_pk).await.unwrap();
    w.run(bob, o).await;
    assert!(w.is_in(alice, &g, carol).await, "the owner's device has heard of it");

    let mark = w.sent.len();
    let d = &w.devices[alice];
    let waits = d.svc.admit_accepted(&d.keys, &g, &carol_pk).await;
    assert!(matches!(&waits, Err(MessengerError::Transport(e)) if e == crate::service::ERR_KEY_NOT_ASKED), "no welcome into the silence: {waits:?}");
    assert!(messenger_store::settings::get(&d.svc.store, &put_off_mark).await.unwrap().is_some(), "the mark stays");
    assert!(w.tpq(alice).wanted.lock().unwrap().contains(&carol_pk.as_hex().to_string()), "and the word about her is wanted");

    w.silent_of(alice, carol, false);
    let d = &w.devices[alice];
    let o = d.svc.admit_accepted(&d.keys, &g, &carol_pk).await.unwrap();
    assert_eq!(o.publish.len(), 1, "the welcome, by the word");
    w.run(alice, o).await;
    assert_eq!(w.notes_to(mark, carol), 1);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// Row 138, round 8: the same in a public group. Its welcome carries the
/// link, which is the key, so an acceptance of somebody nothing is known
/// of is put off there as well (under the gate the admission would be
/// refused before its operation, and the acceptance lost), is found by
/// the sweep of the next session, and is honoured out of the gate when
/// the relays have spoken.
#[tokio::test]
async fn an_acceptance_of_somebody_unknown_is_put_off_in_a_public_group_too() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Public, "Open", true).await;
    w.tick();
    let carol_pk = w.pk(carol);
    let (invite, o) = w.devices[alice].svc.invite(&w.devices[alice].keys, &g, &carol_pk).await.unwrap();
    w.run(alice, o).await;
    w.wait(ASK_GAP_SECS + 1);
    w.silent_of(alice, carol, true);
    let reply = wire::InviteReply { invite_id: invite.invite_id.clone(), group_id: g.clone(), accept: true };
    let carol_keys = w.devices[carol].keys.clone();
    let now = w.clock.now().secs();
    let put_off = messenger_core::inbound::as_gated(dm_from(&w, &carol_keys, alice, wire::T_INVITE_REPLY, &reply, now)).await;
    assert_eq!(put_off.admit, vec![(g.clone(), carol_pk.clone())]);
    assert!(put_off.notes.is_empty(), "{:?}", put_off.notes);
    let d = &w.devices[alice];
    assert_eq!(d.svc.accepted_waiting(&d.keys).await.unwrap(), vec![(g.clone(), carol_pk.clone())], "the sweep of a session finds it");
    w.silent_of(alice, carol, false);
    w.run(alice, put_off).await;
    assert!(w.is_in(alice, &g, carol).await, "let in when the relays have spoken");
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// Row 138, round 7, the third reason to put an acceptance off (asked
/// for by the re-check of round 7): the admission brings a key — the
/// group closes its history — and nothing is known of one of its
/// holders. Under the gate nobody could be asked, and he would get no
/// envelope; out of the gate the relays are asked first, they answer,
/// and his envelope is in the operation: nothing is owed.
#[tokio::test]
async fn an_acceptance_that_brings_a_key_is_put_off_while_nothing_is_known_of_a_holder() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", false).await;
    w.bring(alice, &g, bob).await;
    w.tick();
    let carol_pk = w.pk(carol);
    let (invite, o) = w.devices[alice].svc.invite(&w.devices[alice].keys, &g, &carol_pk).await.unwrap();
    w.run(alice, o).await;
    let old = w.current_key(alice, &g).await;
    w.wait(ASK_GAP_SECS + 1);
    w.silent_of(alice, bob, true);
    let reply = wire::InviteReply { invite_id: invite.invite_id.clone(), group_id: g.clone(), accept: true };
    let carol_keys = w.devices[carol].keys.clone();
    let now = w.clock.now().secs();
    let put_off = messenger_core::inbound::as_gated(dm_from(&w, &carol_keys, alice, wire::T_INVITE_REPLY, &reply, now)).await;
    assert_eq!(put_off.admit, vec![(g.clone(), carol_pk.clone())], "a holder nothing is known of: the relays are asked out of the gate first");
    assert_eq!(w.current_key(alice, &g).await, old, "no key was brought under the gate");
    assert!(w.devices[alice].svc.pq_owed(&g).await.unwrap().is_empty());

    w.silent_of(alice, bob, false);
    w.run(alice, put_off).await;
    assert!(w.is_in(alice, &g, carol).await);
    let new = w.current_key(alice, &g).await;
    assert_ne!(new, old);
    assert!(w.holds(bob, &g, &new).await, "bob got the key in his envelope");
    assert!(w.devices[alice].svc.pq_owed(&g).await.unwrap().is_empty(), "and nothing is owed");
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// Row 138, round 8 (asked for by the re-check of round 7): somebody
/// who was removed while a key was owed to them gets nothing when the
/// word about them comes, and is owed nothing more.
#[tokio::test]
async fn a_key_owed_to_somebody_who_was_removed_since_is_not_handed_over() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let dave = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    for p in [bob, carol, dave] {
        w.bring(alice, &g, p).await;
    }
    w.wait(ASK_GAP_SECS + 1);
    w.silent_of(alice, carol, true);
    w.act(alice, &g, OpBody::Remove { who: w.pk(dave) }).await.unwrap();
    let owed_key = w.current_key(alice, &g).await;
    assert_eq!(w.devices[alice].svc.pq_owed(&g).await.unwrap(), vec![w.pk(carol).as_hex().to_string()]);
    w.act(alice, &g, OpBody::Remove { who: w.pk(carol) }).await.unwrap();

    let mark = w.sent.len();
    w.silent_of(alice, carol, false);
    assert!(!w.care(alice, &g).await, "nothing waits");
    assert_eq!(w.notes_to(mark, carol), 0, "nothing goes to somebody who is out of the group");
    assert!(!w.holds(carol, &g, &owed_key).await);
    assert!(w.devices[alice].svc.pq_owed(&g).await.unwrap().is_empty(), "and nothing is owed to her");
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// Row 138, round 8 (asked for by the re-check of round 7): a key the
/// journal calls hybrid that is owed — asked for into the silence of the
/// relays — is not handed over when the word that comes is «no record».
/// It never leaves under a classical seal; the debt ends there.
#[tokio::test]
async fn a_protected_key_owed_is_not_handed_over_on_the_word_that_there_is_no_record() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let dave = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.pq_on(alice, 1);
    w.pq_on(bob, 2);
    w.pq_heard(alice);
    w.pq_heard(bob);
    w.tick();
    let upgrade = w.devices[alice].svc.maintain(&w.devices[alice].keys, &g).await.unwrap();
    w.run(alice, upgrade).await;
    let protected_id = w.current_key(alice, &g).await;
    assert!(w.pq_view(alice, &g).await.protected);
    // Dave has no record: he is let in with a new key, and the protected
    // one is not his.
    w.bring(alice, &g, dave).await;
    assert_ne!(w.current_key(alice, &g).await, protected_id);
    assert!(!w.holds(dave, &g, &protected_id).await);

    w.wait(ASK_GAP_SECS + 1);
    w.silent_of(alice, dave, true);
    let ask = wire::KeyRequest { group_id: g.clone(), keys: vec![protected_id.0.clone()] };
    let now = w.clock.now().secs();
    let dave_keys = w.devices[dave].keys.clone();
    let o = dm_from(&w, &dave_keys, alice, wire::T_KEY_REQUEST, &ask, now).await;
    assert!(o.publish.is_empty(), "no answer into the silence");
    assert_eq!(w.devices[alice].svc.pq_owed(&g).await.unwrap(), vec![w.pk(dave).as_hex().to_string()], "the key asked for is owed");

    let mark = w.sent.len();
    w.silent_of(alice, dave, false);
    assert!(!w.care(alice, &g).await, "nothing waits: the word came");
    assert_eq!(w.notes_to(mark, dave), 0, "no note with the protected key on «no record»");
    assert!(!w.holds(dave, &g, &protected_id).await);
    assert!(w.devices[alice].svc.pq_owed(&g).await.unwrap().is_empty(), "and it is owed no more");
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// Row 138, round 8 (asked for by the re-check of round 7): the list of
/// keys owed in a group holds `MAX_OWED_KEYS`; past that the oldest are
/// forgotten first.
#[tokio::test]
async fn the_keys_owed_in_a_group_are_bounded_and_the_oldest_go_first() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    let over = 88;
    let ids: Vec<KeyId> = (0..crate::pq::MAX_OWED_KEYS + over).map(|i| KeyId(format!("{i:032x}"))).collect();
    let d = &w.devices[alice];
    d.svc.owe_keys(&g, &ids[..7], &[w.pk(bob)]).await.unwrap();
    d.svc.owe_keys(&g, &ids, &[w.pk(bob)]).await.unwrap();
    let kept = messenger_store::settings::get(&d.svc.store, &format!("group.{g}.pq.owed")).await.unwrap().expect("kept");
    let kept: Vec<serde_json::Value> = serde_json::from_str(&kept).unwrap();
    assert_eq!(kept.len(), crate::pq::MAX_OWED_KEYS);
    assert_eq!(kept[0]["key"], ids[over].0.as_str(), "the oldest were forgotten");
    assert_eq!(kept.last().unwrap()["key"], ids.last().unwrap().0.as_str());
    assert_eq!(d.svc.pq_owed(&g).await.unwrap(), vec![w.pk(bob).as_hex().to_string()]);
}

/// Row 138, round 8 (a note of the re-check of round 7): a key handed
/// over stays owed until the host has queued its note. The care of the
/// key does not write the debt off first — a process that stopped
/// between the two lost both the note and the debt.
#[tokio::test]
async fn a_key_handed_over_is_owed_until_its_note_is_queued() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let bob = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    let key = w.current_key(alice, &g).await;
    w.wait(ASK_GAP_SECS + 1);
    w.silent_of(alice, bob, true);
    let ask = wire::KeyRequest { group_id: g.clone(), keys: vec![key.0.clone()] };
    let now = w.clock.now().secs();
    let bob_keys = w.devices[bob].keys.clone();
    dm_from(&w, &bob_keys, alice, wire::T_KEY_REQUEST, &ask, now).await;
    let owed = vec![w.pk(bob).as_hex().to_string()];
    assert_eq!(w.devices[alice].svc.pq_owed(&g).await.unwrap(), owed);

    w.silent_of(alice, bob, false);
    w.tick();
    let d = &w.devices[alice];
    let lost = d.svc.maintain(&d.keys, &g).await.unwrap();
    let handed = vec![crate::pq::Handed { group_id: g.clone(), who: owed[0].clone(), keys: vec![key.0.clone()] }];
    assert_eq!((lost.publish.len(), &lost.handed), (1, &handed), "the note, and what it hands over");
    assert_eq!(d.svc.pq_owed(&g).await.unwrap(), owed, "owed until the note is queued");
    // The process stopped before it queued the note: the next care hands
    // the key over once more.
    drop(lost);
    let again = d.svc.maintain(&d.keys, &g).await.unwrap();
    assert_eq!((again.publish.len(), &again.handed, again.waits.is_empty()), (1, &handed, true));
    w.run(alice, again).await;
    assert!(w.devices[alice].svc.pq_owed(&g).await.unwrap().is_empty(), "queued: owed no more");
}

/// Row 138, round 8, B2 and B3: the welcome to myself carries the key of
/// the group to my other devices. While the home relays have said
/// nothing of my own account, the creation of a group withholds my own
/// envelope (round 7) — and sent the very key in the welcome to myself
/// under NIP-44 all the same. Now the welcome waits for the same word:
/// none at the creation, none from the sweep of a later start of a
/// session (`welcomes_owed`), and when the relays have spoken the care
/// of the key sends it, with the key that was owed.
#[tokio::test]
async fn the_welcome_to_myself_waits_for_the_word_about_my_own_account() {
    use messenger_store::groups::self_welcome;
    let mut w = World::with_pq();
    let alice = w.person().await;
    w.silent_of(alice, alice, true);
    let mark = w.sent.len();
    let g = w.create(alice, GroupKind::Private, "Mine", true).await;
    let store = w.devices[alice].svc.store.clone();
    let me = vec![w.pk(alice).as_hex().to_string()];
    assert!(self_welcome(&store, &g).await.unwrap().is_none(), "no welcome to myself is named");
    assert_eq!(w.notes_to(mark, alice), 0, "and no note with the key left for my devices");
    assert_eq!(w.devices[alice].svc.pq_owed(&g).await.unwrap(), me, "the key is owed to my own devices");

    // The start of a later session, the relays as silent: none either.
    let d = &w.devices[alice];
    let o = d.svc.welcomes_owed(&d.keys).await.unwrap();
    assert!(o.publish.is_empty(), "the sweep of a start makes none into the silence");
    assert_eq!(o.waits, vec![g.clone()], "and tells the host to come back");
    assert!(w.care(alice, &g).await, "the care of the key waits");
    assert_eq!(w.notes_to(mark, alice), 0);

    // The relays say my account has no record: the welcome and the key
    // go, by that word.
    w.silent_of(alice, alice, false);
    assert!(!w.care(alice, &g).await, "nothing waits any more");
    assert!(self_welcome(&store, &g).await.unwrap().is_some(), "the welcome to myself is named");
    assert_eq!(w.notes_to(mark, alice), 2, "the key that was owed, and the welcome");
    assert!(w.devices[alice].svc.pq_owed(&g).await.unwrap().is_empty());
    let d = &w.devices[alice];
    assert!(d.svc.welcomes_owed(&d.keys).await.unwrap().publish.is_empty(), "once");
    assert!(!w.care(alice, &g).await);
    assert_eq!(w.notes_to(mark, alice), 2, "and no second one");
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// Row 138, round 9: the admission made under the gate itself. The word
/// «no record» about carol stands when the gate looks whether her
/// acceptance is to be put off — it is not — and its hour runs out
/// before the admission asks for the same word: the admission is
/// refused before its operation (`pq_peer_key_unknown`), and nothing is
/// asked under the gate. Before this round the acceptance was lost there
/// with a line in the log; now it is put off with the mark of a put-off
/// admission, as if the gate had seen the silence, and the task out of
/// the gate honours it when the relays have spoken.
#[tokio::test]
async fn an_acceptance_whose_word_runs_out_under_the_gate_is_put_off_and_not_lost() {
    let mut w = World::with_pq();
    let alice = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.tick();
    let carol_pk = w.pk(carol);
    let (invite, o) = w.devices[alice].svc.invite(&w.devices[alice].keys, &g, &carol_pk).await.unwrap();
    w.run(alice, o).await;
    let put_off_mark = GroupService::put_off_mark(&g, &carol_pk);
    let store = w.devices[alice].svc.store.clone();

    // The word about her stands for the look of the gate and no longer.
    w.tpq(alice).none_once.lock().unwrap().insert(carol_pk.as_hex().to_string());
    let reply = wire::InviteReply { invite_id: invite.invite_id.clone(), group_id: g.clone(), accept: true };
    let carol_keys = w.devices[carol].keys.clone();
    let now = w.clock.now().secs();
    let sent = w.sent.len();
    let o = messenger_core::inbound::as_gated(dm_from(&w, &carol_keys, alice, wire::T_INVITE_REPLY, &reply, now)).await;
    assert!(w.tpq(alice).none_once.lock().unwrap().is_empty(), "the gate looked, and went by the word that stood");
    assert_eq!(o.admit, vec![(g.clone(), carol_pk.clone())], "the admission is put off, not lost");
    assert!(o.publish.is_empty() && o.notes.is_empty(), "{:?}", o.notes);
    assert!(messenger_store::settings::get(&store, &put_off_mark).await.unwrap().is_some(), "with the mark of a put-off admission");
    assert_eq!(messenger_store::groups::invite(&store, &invite.invite_id).await.unwrap().unwrap().status, "accepted");
    assert!(!w.is_in(alice, &g, carol).await, "no admission was made into the silence");

    // Out of the gate: it waits while the relays say nothing of her …
    let d = &w.devices[alice];
    let waits = d.svc.admit_accepted(&d.keys, &g, &carol_pk).await;
    assert!(matches!(&waits, Err(MessengerError::Transport(e)) if e == crate::service::ERR_KEY_NOT_ASKED), "{waits:?}");
    // … and lets her in when they have spoken.
    w.silent_of(alice, carol, false);
    let d = &w.devices[alice];
    let o = d.svc.admit_accepted(&d.keys, &g, &carol_pk).await.unwrap();
    w.run(alice, o).await;
    assert!(w.is_in(alice, &g, carol).await, "she is let in");
    assert_eq!(w.notes_to(sent, carol), 1, "and got her welcome");
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

/// Row 138, round 9: a group that waits for nothing but its welcome to
/// myself is looked at when a word of the relays comes. The look of a
/// word (`pq_refresh`, which the runtime calls on `pq.peer_word` and on
/// a key record) called the care of the key only for a key owed or one
/// to deliver: a group joined before, whose welcome to myself the sweep
/// of a start could not make into the silence, was left to the timer.
#[tokio::test]
async fn a_group_that_waits_for_its_welcome_to_myself_alone_is_looked_at_when_a_word_comes() {
    use messenger_store::groups::self_welcome;
    let mut w = World::with_pq();
    let alice = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Mine", true).await;
    let store = w.devices[alice].svc.store.clone();
    assert!(self_welcome(&store, &g).await.unwrap().is_some());
    // As a group that kept no welcome to myself: the sweep of a start
    // makes one, and the relays say nothing of my own account.
    messenger_store::settings::delete(&store, &format!("groups.self_welcome.{g}")).await.unwrap();
    w.silent_of(alice, alice, true);
    let d = &w.devices[alice];
    let o = d.svc.welcomes_owed(&d.keys).await.unwrap();
    assert!(o.publish.is_empty());
    assert_eq!(o.waits, vec![g.clone()]);
    assert!(d.svc.pq_owed(&g).await.unwrap().is_empty(), "no key is owed in the group: the welcome alone waits");

    // A word comes: the group is among those the care of the key looks at.
    w.silent_of(alice, alice, false);
    let d = &w.devices[alice];
    let o = d.svc.pq_refresh(&d.keys, &g).await.unwrap();
    assert_eq!(o.maintain, vec![g.clone()], "the care of the key is called for the welcome that waits");
    let mark = w.sent.len();
    assert!(!w.care(alice, &g).await);
    assert!(self_welcome(&store, &g).await.unwrap().is_some(), "and the welcome to myself is made");
    assert_eq!(w.notes_to(mark, alice), 1);
    let d = &w.devices[alice];
    assert!(d.svc.pq_refresh(&d.keys, &g).await.unwrap().maintain.is_empty(), "nothing waits any more");
}
