// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Key envelopes in pages (internal/messenger-wire.md §4, «Страницы
//! конвертов»): large groups rekeyed, a member who has the operation and
//! not its page, pages lost and asked for again, pages somebody made up
//! or carried over from another operation, an author stopped half way, a
//! fresh device, and a device of before the pages.
//!
//! The relay of the world keeps pages and hands them to nobody: a device
//! gets one when it asks for it by its id (`World::fetch_pages`, what the
//! runtime does on `Outcome::pages`).

use super::*;
use crate::keys::{GroupKey, LinkSecret};
use crate::op::{JoinProof, Op, PageRef};
use crate::pages::{Page, PAGE_MAX, SINGLE_MAX};
use crate::wire::{self, Opened, Payload, SecretEnvelope};
use messenger_store::groups as repo;

/// Other limits for one event and for a page while it lives, so that a
/// group of three has pages.
pub(super) struct Budgets;

impl Budgets {
    pub(super) fn set(single: Option<usize>, page: Option<usize>) -> Self {
        SINGLE_MAX.with(|c| c.set(single));
        PAGE_MAX.with(|c| c.set(page));
        Self
    }

    /// Every operation with a key goes in pages, one envelope a page.
    pub(super) fn one_envelope_a_page() -> Self {
        Self::set(Some(0), Some(200))
    }
}

impl Drop for Budgets {
    fn drop(&mut self) {
        SINGLE_MAX.with(|c| c.set(None));
        PAGE_MAX.with(|c| c.set(None));
    }
}

fn kind_of(event: &WireEvent) -> u64 {
    event.json["kind"].as_u64().unwrap()
}

fn content_of(event: &WireEvent) -> &str {
    event.json["content"].as_str().unwrap()
}

impl World {
    /// `n` more members of the group who have no device here: admitted by
    /// the manager (a private group) or joined by the link (a public
    /// one), their operations put straight into the journals of
    /// `devices`. Inviting a thousand people one by one is not what is
    /// tested.
    pub(super) async fn crowd(&self, manager: usize, group: &str, n: usize, devices: &[usize]) -> Vec<Keys> {
        let d = &self.devices[manager];
        let log = d.svc.need_log(group).await.unwrap();
        let epoch = log.state().link_epoch;
        let link = match log.state().kind {
            GroupKind::Public => Some(d.svc.link_secret(group, epoch).await.unwrap().unwrap()),
            GroupKind::Private => None,
        };
        let now = self.clock.now().secs();
        let mut heads = log.next(&d.pk(), now, OpBody::Leave).parents;
        let crowd: Vec<Keys> = (0..n).map(|_| Keys::generate()).collect();
        let mut rows = Vec::with_capacity(n);
        for keys in &crowd {
            let who = me_of(keys);
            let (op, signer) = match &link {
                Some(l) => {
                    let mac = l.group_key(group, epoch).join_mac(group, &who, epoch);
                    (Op::new(group, &who, heads.clone(), now, OpBody::Join).with_proof(JoinProof { epoch, mac }), keys)
                }
                None => (Op::new(group, &d.pk(), heads.clone(), now, OpBody::Admit { who }), &d.keys),
            };
            let signed = serde_json::to_value(wire::sign_op(signer, &op).unwrap()).unwrap().to_string();
            heads = vec![op.id()];
            rows.push((op.id().0, signed));
        }
        for i in devices {
            let svc = &self.devices[*i].svc;
            for (id, json) in &rows {
                assert!(repo::insert_op(&svc.store, group, id, json).await.unwrap());
            }
            svc.forget_log(group).await;
            svc.refresh_row(group, &self.pk(*i), None).await.unwrap();
        }
        crowd
    }

    pub(super) async fn current_key(&self, i: usize, group: &str) -> KeyId {
        self.devices[i].svc.need_log(group).await.unwrap().state().current_key.clone().unwrap()
    }

    pub(super) async fn holds(&self, i: usize, group: &str, key: &KeyId) -> bool {
        self.devices[i].svc.key(group, key).await.unwrap().is_some()
    }

    pub(super) async fn wants(&self, i: usize, group: &str) -> Vec<String> {
        self.devices[i].svc.page_wants(group, &self.pk(i)).await.unwrap().into_iter().map(|w| w.id).collect()
    }

    pub(super) fn pages_on_the_relay(&self) -> Vec<WireEvent> {
        self.relay.iter().filter(|e| is_page(e)).cloned().collect()
    }

    pub(super) fn fetched_by(&self, i: usize) -> Vec<String> {
        self.pages_fetched.iter().filter(|(who, _)| *who == i).map(|(_, id)| id.clone()).collect()
    }

    /// The newest operation with pages the relay holds that `sealing` opens.
    pub(super) fn paged_op(&self, group: &str, sealing: &GroupKey) -> Op {
        self.relay
            .iter()
            .rev()
            .filter(|e| kind_of(e) == u64::from(wire::KIND_GROUP_JOURNAL))
            .find_map(|e| match wire::open(group, sealing, content_of(e)) {
                Ok(Opened::Op { op, envelopes, .. }) if !op.pages.is_empty() => {
                    assert!(envelopes.is_empty(), "no envelope rides beside an operation with pages");
                    Some(op)
                }
                _ => None,
            })
            .expect("an operation with pages")
    }

    /// The pages of `op` as the relay holds them, opened.
    pub(super) fn pages_of(&self, op: &Op, sealing: &GroupKey) -> Vec<Page> {
        op.pages
            .iter()
            .map(|named| {
                let event = self.relay.iter().find(|e| e.id.as_hex() == named.id).expect("the page is on the relay");
                assert!(event.json.to_string().len() < 131_072, "a page fits an event of the relay");
                Page::decode(&sealing.open(content_of(event)).unwrap()).unwrap()
            })
            .collect()
    }
}

/// What somebody with nothing but their own key reads of an operation
/// with pages: their page by the list, the page as the operation names
/// it, their envelope in it.
fn secret_at_the_wire(op: &Op, pages: &[Page], member: &Keys) -> Vec<u8> {
    let who = me_of(member);
    let (index, _) = op.page_of(&who).expect("a page for every holder of the key");
    pages[index].check(op, index).unwrap();
    wire::open_envelope_of(member, None, &wire::EnvelopeContext::of(op).unwrap(), pages[index].envelope_of(&who).expect("their envelope")).unwrap()
}

#[tokio::test]
async fn a_private_group_of_300_is_rekeyed_in_pages_and_every_member_ends_on_the_same_key() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let alice2 = w.device(w.devices[alice].keys.clone()).await;
    let g = w.create(alice, GroupKind::Private, "Crowd", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    w.say(bob, &g, "before").await;
    let crowd = w.crowd(alice, &g, 297, &[alice, alice2, bob, carol]).await;
    for d in [alice, alice2, bob, carol] {
        assert_eq!(w.devices[d].group(&g).await.unwrap().members.len(), 300, "device {d}");
    }
    let old_id = w.current_key(alice, &g).await;
    let old = w.devices[alice].svc.key(&g, &old_id).await.unwrap().unwrap();

    // 299 classical envelopes fit one event; here the limit of one event
    // is what 299 hybrid ones would run into long before.
    let budgets = Budgets::set(Some(40_000), None);
    w.act(alice, &g, OpBody::Remove { who: w.pk(bob) }).await.unwrap();
    drop(budgets);

    let new_id = w.current_key(alice, &g).await;
    assert_ne!(new_id, old_id);
    let new = w.devices[alice].svc.key(&g, &new_id).await.unwrap().unwrap();
    let op = w.paged_op(&g, &old);
    assert_eq!((op.v, op.pages.len(), op.key.as_ref()), (3, 2, Some(&new_id)), "299 envelopes: 198 and 101");
    let pages = w.pages_of(&op, &old);
    assert_eq!(pages.iter().map(|p| p.envelopes.len()).collect::<Vec<_>>(), vec![198, 101]);
    assert_eq!(w.pages_on_the_relay().len(), 2);
    assert!(w.relay.iter().all(|e| e.json.to_string().len() < 131_072));

    // The devices here: each took the key from one page, its own.
    for d in [carol, alice2] {
        assert!(w.holds(d, &g, &new_id).await, "device {d}");
        assert_eq!(w.current_key(d, &g).await, new_id);
        let mine = op.page_of(&w.pk(d)).unwrap().1.id.clone();
        assert_eq!(w.fetched_by(d), vec![mine], "device {d}: one page, the one with its envelope");
        assert!(w.wants(d, &g).await.is_empty());
    }
    assert!(w.fetched_by(alice).is_empty(), "the author holds the key");
    // Bob is out, by the same operation, and has nothing to ask for.
    assert_eq!(w.devices[bob].group(&g).await.unwrap().membership, "removed");
    assert!(!w.holds(bob, &g, &new_id).await && w.fetched_by(bob).is_empty() && w.wants(bob, &g).await.is_empty());
    assert!(pages.iter().all(|p| p.envelope_of(&w.pk(bob)).is_none()), "no envelope for the one removed");

    // Everybody else, by the wire alone: the same key.
    for member in &crowd {
        let bytes = secret_at_the_wire(&op, &pages, member);
        assert_eq!(wire::check_key(&new_id, &bytes).unwrap(), new);
    }
    let holders: usize = pages.iter().map(|p| p.envelopes.len()).sum();
    assert_eq!(holders, 299, "every holder once: the crowd, alice and carol");

    w.say(alice, &g, "without bob").await;
    w.say(carol, &g, "heard").await;
    for d in [alice, alice2, carol] {
        assert_eq!(w.devices[d].texts(&g).await, vec!["before", "without bob", "heard"], "device {d}");
    }
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before"]);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_public_group_of_1000_changes_its_link_in_pages_and_every_member_ends_on_the_same_key() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Public, "Town", true).await;
    let link = w.devices[alice].group(&g).await.unwrap().link.unwrap();
    for p in [bob, carol] {
        w.open_link(p, &link).await;
        w.catch_up(p).await;
    }
    let crowd = w.crowd(alice, &g, 997, &[alice, bob, carol]).await;
    for d in [alice, bob, carol] {
        assert_eq!(w.devices[d].group(&g).await.unwrap().members.len(), 1000, "device {d}");
    }
    let old_id = w.current_key(alice, &g).await;
    let old = w.devices[alice].svc.key(&g, &old_id).await.unwrap().unwrap();

    // Nothing is forced here: a thousand envelopes do not fit an event.
    w.act(alice, &g, OpBody::RotateLink { link_epoch: 1 }).await.unwrap();

    let new_id = w.current_key(alice, &g).await;
    assert_ne!(new_id, old_id);
    let op = w.paged_op(&g, &old);
    assert_eq!((op.v, op.pages.len(), op.key.as_ref()), (3, 6, Some(&new_id)));
    let pages = w.pages_of(&op, &old);
    assert_eq!(pages.iter().map(|p| p.envelopes.len()).sum::<usize>(), 1000);
    assert!(pages.iter().all(|p| p.envelopes.len() <= 198));
    assert!(w.relay.iter().all(|e| e.json.to_string().len() < 131_072));

    let link_of_alice = w.devices[alice].svc.link_secret(&g, 1).await.unwrap().unwrap();
    for d in [bob, carol] {
        assert!(w.holds(d, &g, &new_id).await, "device {d}");
        assert_eq!(w.devices[d].svc.link_secret(&g, 1).await.unwrap().unwrap().as_bytes(), link_of_alice.as_bytes());
        assert_eq!(w.fetched_by(d).len(), 1, "device {d}: one page of six");
        assert!(w.wants(d, &g).await.is_empty());
    }
    for member in &crowd {
        let secret = LinkSecret::from_bytes(&secret_at_the_wire(&op, &pages, member)).unwrap();
        assert_eq!(secret.group_key(&g, 1).id(), new_id);
    }

    w.say(alice, &g, "behind the new link").await;
    w.say(carol, &g, "heard").await;
    for d in [alice, bob, carol] {
        assert_eq!(w.devices[d].texts(&g).await, vec!["behind the new link", "heard"], "device {d}");
    }
    assert_ne!(w.devices[bob].group(&g).await.unwrap().link.unwrap(), link);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn whoever_comes_by_a_new_link_takes_no_page() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let dave = w.person().await;
    let g = w.create(alice, GroupKind::Public, "Town", true).await;
    let link = w.devices[alice].group(&g).await.unwrap().link.unwrap();
    w.open_link(bob, &link).await;
    w.catch_up(bob).await;
    w.say(bob, &g, "before").await;
    let _budgets = Budgets::one_envelope_a_page();
    w.act(alice, &g, OpBody::RotateLink { link_epoch: 1 }).await.unwrap();
    assert_eq!(w.pages_on_the_relay().len(), 2);
    assert_eq!(w.fetched_by(bob).len(), 1, "a member takes the secret of the new link from his page");
    let new_link = w.devices[bob].group(&g).await.unwrap().link.unwrap();
    assert_ne!(new_link, link);
    w.say(alice, &g, "behind the new link").await;
    // The link is the key: the newcomer reads the journal, pages named in
    // it and all, and asks for none.
    w.open_link(dave, &new_link).await;
    w.catch_up(dave).await;
    w.synced(dave, &g).await;
    assert_eq!(w.devices[dave].group(&g).await.unwrap().membership, "joined");
    assert!(w.fetched_by(dave).is_empty() && w.wants(dave, &g).await.is_empty());
    assert_eq!(w.devices[dave].texts(&g).await, vec!["before", "behind the new link"]);
    w.say(dave, &g, "hello").await;
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before", "behind the new link", "hello"]);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_member_who_has_the_operation_and_not_its_page_knows_the_group_and_waits_for_the_key() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    w.say(bob, &g, "before").await;
    let _budgets = Budgets::one_envelope_a_page();
    // The relay is silent about pages for now.
    w.pages_served = false;
    w.act(alice, &g, OpBody::Remove { who: w.pk(carol) }).await.unwrap();
    let new_id = w.current_key(alice, &g).await;
    assert_eq!(w.pages_on_the_relay().len(), 2, "one for alice, one for bob");

    // Who is in the group changed at once, for everybody.
    let v = w.devices[bob].group(&g).await.unwrap();
    assert_eq!((v.membership.as_str(), v.members.len()), ("joined", 2));
    assert_eq!(w.devices[carol].group(&g).await.unwrap().membership, "removed");
    assert_eq!(w.current_key(bob, &g).await, new_id, "the journal names the new key");
    // The key is not here yet: nothing of bob's goes out, under any key.
    assert!(!w.holds(bob, &g, &new_id).await);
    assert_eq!(code(w.try_say(bob, &g, "can you hear me").await), "group_no_key");
    // What others say under the new key waits; nothing unreadable is shown.
    w.say(alice, &g, "under the new key").await;
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before"]);
    assert_eq!(w.devices[bob].group(&g).await.unwrap().undecrypted, 1);
    // Bob waits for one page, his own; carol, removed, for none.
    let op = w.devices[bob].svc.need_log(&g).await.unwrap().ordered().last().cloned().unwrap();
    assert_eq!(w.wants(bob, &g).await, vec![op.page_of(&w.pk(bob)).unwrap().1.id.clone()]);
    assert!(w.wants(carol, &g).await.is_empty() && w.wants(alice, &g).await.is_empty());
    assert!(w.pages_fetched.is_empty());

    // The page is there at the next ask.
    w.pages_served = true;
    w.ask_pages(bob, &g).await;
    assert!(w.holds(bob, &g, &new_id).await);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before", "under the new key"]);
    assert_eq!(w.devices[bob].group(&g).await.unwrap().undecrypted, 0);
    assert!(w.wants(bob, &g).await.is_empty());
    w.say(bob, &g, "here").await;
    assert_eq!(w.devices[alice].texts(&g).await, vec!["before", "under the new key", "here"]);
    assert_eq!(w.devices[carol].texts(&g).await, vec!["before"]);
    assert_eq!(w.pages_fetched.len(), 1, "one page for bob, none for anybody else");
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_page_that_comes_before_its_operation_is_passed_by_and_taken_once_asked_for() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    let _budgets = Budgets::one_envelope_a_page();
    w.offline(bob);
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let new_id = w.current_key(alice, &g).await;
    w.say(alice, &g, "new epoch").await;
    // Every page reaches bob before the operation does: none is his to
    // take yet, none is remembered, none is held against it later.
    for page in w.pages_on_the_relay() {
        let o = w.deliver(bob, &Wire::Group(page), false).await;
        assert!(o.publish.is_empty() && o.events.is_empty() && o.notes.is_empty() && o.pages.is_empty());
    }
    assert!(!w.holds(bob, &g, &new_id).await);
    assert!(w.devices[bob].svc.dead_pages.lock().unwrap().is_empty());
    assert_eq!(repo::pending_buckets(&w.devices[bob].svc.store, &g).await.unwrap(), Vec::<String>::new(), "a page is never held as a word of the group");
    // The operation comes: the page is asked for and taken.
    w.online(bob).await;
    assert!(w.holds(bob, &g, &new_id).await);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["new epoch"]);
    assert_eq!(w.fetched_by(bob).len(), 1);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_lost_page_is_asked_for_again_and_two_changes_of_the_key_are_followed_one_page_each() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    let _budgets = Budgets::one_envelope_a_page();
    w.pages_served = false;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let first = w.current_key(alice, &g).await;
    w.say(alice, &g, "one").await;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let second = w.current_key(alice, &g).await;
    w.say(alice, &g, "two").await;
    // Bob read the first change and nothing after it: the second is
    // sealed with the key the first brought.
    assert_eq!(w.current_key(bob, &g).await, first);
    assert!(w.devices[bob].texts(&g).await.is_empty());
    let wanted = w.wants(bob, &g).await;
    assert_eq!(wanted.len(), 1, "the page of the first change alone");

    // The relay has lost it, or has not got it yet: asked, nothing comes,
    // and the page is still waited for — a page that did not come is not
    // one that was of no use.
    w.pages_served = true;
    w.pages_lost.insert(wanted[0].clone());
    w.ask_pages(bob, &g).await;
    assert!(w.pages_fetched.is_empty());
    assert_eq!(w.wants(bob, &g).await, wanted);
    assert!(w.devices[bob].svc.dead_pages.lock().unwrap().is_empty());
    // After a restart the wait is read from the journal again.
    w.devices[bob].svc.forget_log(&g).await;
    assert_eq!(w.wants(bob, &g).await, wanted);

    // It is there at last: the first key opens the second change, whose
    // page is asked for in turn.
    w.pages_lost.clear();
    w.ask_pages(bob, &g).await;
    assert!(w.holds(bob, &g, &first).await && w.holds(bob, &g, &second).await);
    assert_eq!(w.current_key(bob, &g).await, second);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["one", "two"]);
    assert_eq!(w.fetched_by(bob).len(), 2, "one page per change of the key");
    assert_eq!(w.fetched_by(bob)[0], wanted[0]);
    assert!(w.wants(bob, &g).await.is_empty());
    w.say(bob, &g, "three").await;
    assert_eq!(w.devices[alice].texts(&g).await, vec!["one", "two", "three"]);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_page_made_up_misplaced_or_repeated_brings_no_key_and_spoils_nothing() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let mallory = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, mallory).await;
    let old_id = w.current_key(alice, &g).await;
    let old = w.devices[alice].svc.key(&g, &old_id).await.unwrap().unwrap();
    let _budgets = Budgets::one_envelope_a_page();
    w.pages_served = false;
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let new_id = w.current_key(alice, &g).await;
    let op = w.paged_op(&g, &old);
    let (index, named) = op.page_of(&w.pk(bob)).map(|(i, p)| (i, p.clone())).unwrap();
    assert_eq!(w.wants(bob, &g).await, vec![named.id.clone()]);
    let quiet = |o: &Outcome| o.publish.is_empty() && o.events.is_empty() && o.notes.is_empty() && o.pages.is_empty();

    // Mallory, a member, holds the key the pages are sealed with. A page
    // of her own making, in the place of bob's, with a key of her choice
    // in an envelope from her: another event, so another id, and bob
    // takes pages by the ids the operation names.
    let evil = GroupKey::generate().unwrap();
    let forged = Page {
        group_id: g.clone(),
        key: new_id.clone(),
        author: w.pk(alice),
        index: index as u16,
        count: op.pages.len() as u16,
        envelopes: vec![wire::envelope_for(&w.devices[mallory].keys, &w.pk(bob), evil.as_bytes()).unwrap()],
    };
    let forged = wire::seal_page(&g, &old, &forged.encode().unwrap(), op.created_at, &w.devices[mallory].keys).unwrap();
    assert_ne!(forged.id.as_hex(), named.id);
    assert!(quiet(&w.deliver(bob, &Wire::Group(forged), false).await));
    // The real page altered is the same thing: another event.
    let real = w.relay.iter().find(|e| e.id.as_hex() == named.id).cloned().unwrap();
    let mut altered = Page::decode(&old.open(content_of(&real)).unwrap()).unwrap();
    altered.envelopes[0] = wire::envelope_for(&w.devices[mallory].keys, &w.pk(bob), evil.as_bytes()).unwrap();
    let altered = wire::seal_page(&g, &old, &altered.encode().unwrap(), op.created_at, &w.devices[mallory].keys).unwrap();
    assert!(quiet(&w.deliver(bob, &Wire::Group(altered), false).await));
    // A real page of the same operation that is not bob's (the relay
    // answers with the wrong one, or somebody pushes it).
    for other in w.pages_on_the_relay().into_iter().filter(|e| e.id.as_hex() != named.id) {
        assert!(quiet(&w.deliver(bob, &Wire::Group(other), false).await));
    }
    // The real page under the id of an event that it is not (a carrier
    // that lies about ids is stopped by the ingress, which takes the id
    // from the verified event; here the service is asked directly).
    let mut renamed = real.clone();
    renamed.id = EventId::parse(&"7".repeat(64)).unwrap();
    assert!(quiet(&w.deliver(bob, &Wire::Group(renamed), false).await));
    assert!(!w.holds(bob, &g, &new_id).await && !w.holds(bob, &g, &evil.id()).await);
    assert!(w.devices[bob].svc.dead_pages.lock().unwrap().is_empty(), "none of it counts against the real page");
    assert_eq!(w.wants(bob, &g).await, vec![named.id.clone()]);

    // The real one: taken. Again, and again: nothing happens.
    let o = w.deliver(bob, &Wire::Group(real.clone()), false).await;
    w.run(bob, o).await;
    assert!(w.holds(bob, &g, &new_id).await);
    assert!(w.wants(bob, &g).await.is_empty());
    for _ in 0..2 {
        assert!(quiet(&w.deliver(bob, &Wire::Group(real.clone()), false).await));
    }
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn pages_carried_over_into_another_operation_bring_no_key() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let mallory = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, mallory).await;
    w.act(alice, &g, OpBody::SetRole { who: w.pk(mallory), role: Role::Admin }).await.unwrap();
    let old_id = w.current_key(alice, &g).await;
    let old = w.devices[alice].svc.key(&g, &old_id).await.unwrap().unwrap();
    let _budgets = Budgets::one_envelope_a_page();
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let alices_id = w.current_key(alice, &g).await;
    let alices = w.devices[mallory].svc.key(&g, &alices_id).await.unwrap().expect("mallory took the key by her page");
    let op = w.paged_op(&g, &old);
    assert!(w.holds(bob, &g, &alices_id).await);
    let fetched_before = w.fetched_by(bob).len();

    // Mallory, an admin, changes the key by an operation of her own that
    // names alice's pages as its own. The journal takes it: the list is
    // well formed and she may change the key.
    let hers = GroupKey::generate().unwrap();
    w.tick();
    let d = &w.devices[mallory];
    let log = d.svc.need_log(&g).await.unwrap();
    let replay = log.next(&w.pk(mallory), w.clock.now().secs(), OpBody::RotateKey).with_key(hers.id()).with_pages(op.pages.clone());
    log.check(&replay).unwrap();
    let signed = wire::sign_op(&d.keys, &replay).unwrap();
    let sealed = wire::seal_op(&g, &alices, &signed, vec![], &d.keys).unwrap();
    w.run(mallory, Outcome { publish: vec![GroupService::scoped(&g, sealed)], ..Default::default() }).await;

    // Bob follows the journal: the key is hers now, and the page the
    // operation names for him is asked for. It is alice's page, of
    // another author and another key: no key of anybody's is taken from
    // it, and it is not asked for again.
    assert_eq!(w.current_key(bob, &g).await, hers.id());
    assert_eq!(w.fetched_by(bob).len(), fetched_before + 1);
    assert!(!w.holds(bob, &g, &hers.id()).await);
    assert!(w.wants(bob, &g).await.is_empty(), "given up");
    assert_eq!(w.devices[bob].svc.dead_pages.lock().unwrap().len(), 1);
    assert_eq!(code(w.try_say(bob, &g, "anybody").await), "group_no_key");
    assert!(w.notes.iter().any(|n| n.contains("of another")), "{:?}", w.notes);
    // Asked again by hand, nothing is fetched.
    w.ask_pages(bob, &g).await;
    assert_eq!(w.fetched_by(bob).len(), fetched_before + 1);

    // The same with the very key alice announced, to somebody who does
    // not hold it: the page says whose operation it belongs to.
    let again = Op::new(&g, &w.pk(mallory), vec![replay.id()], replay.created_at + 1, OpBody::RotateKey).with_key(alices_id.clone()).with_pages(op.pages.clone());
    let pages = w.pages_of(&op, &old);
    for (i, page) in pages.iter().enumerate() {
        page.check(&op, i).unwrap();
        assert!(page.check(&again, i).is_err(), "of another author");
        assert!(page.check(&replay, i).is_err(), "of another author and another key");
    }
    // And an envelope of alice's is not one of mallory's: opened as from
    // the author the operation names, it does not open.
    let mine = pages.iter().find_map(|p| p.envelope_of(&w.pk(bob))).unwrap();
    let context = wire::EnvelopeContext::of(&op).unwrap();
    assert!(wire::open_envelope_of(&w.devices[bob].keys, None, &wire::EnvelopeContext { author: w.pk(mallory), ..context.clone() }, mine).is_err());
    assert!(wire::open_envelope_of(&w.devices[bob].keys, None, &context, mine).is_ok());
}

#[tokio::test]
async fn a_page_without_my_envelope_or_with_another_key_is_given_up() {
    let mut w = World::new();
    let alice = w.person().await;
    let (p, q) = (w.person().await, w.person().await);
    // Carol's key is past bob's, so that the one page, which starts at
    // the lower of alice's and bob's, is where she looks for her envelope.
    let (bob, carol) = if w.pk(p).as_hex() < w.pk(q).as_hex() { (p, q) } else { (q, p) };
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    let old_id = w.current_key(alice, &g).await;
    let old = w.devices[alice].svc.key(&g, &old_id).await.unwrap().unwrap();
    // An author's client gone wrong: one page for everybody, in which
    // bob's envelope holds another key than the one announced, and
    // carol's is not there at all.
    w.tick();
    let d = &w.devices[alice];
    let log = d.svc.need_log(&g).await.unwrap();
    let announced = GroupKey::generate().unwrap();
    let other = GroupKey::generate().unwrap();
    let mut envelopes: Vec<SecretEnvelope> = vec![
        wire::envelope_for(&d.keys, &w.pk(alice), announced.as_bytes()).unwrap(),
        wire::envelope_for(&d.keys, &w.pk(bob), other.as_bytes()).unwrap(),
    ];
    envelopes.sort_by(|a, b| a.to.as_hex().cmp(b.to.as_hex()));
    let op = log.next(&w.pk(alice), w.clock.now().secs(), OpBody::RotateKey).with_key(announced.id());
    let page = Page { group_id: g.clone(), key: announced.id(), author: w.pk(alice), index: 0, count: 1, envelopes };
    let page_event = wire::seal_page(&g, &old, &page.encode().unwrap(), op.created_at, &d.keys).unwrap();
    let op = op.with_pages(vec![PageRef { id: page_event.id.as_hex().to_string(), from: page.envelopes[0].to.clone() }]);
    let signed = wire::sign_op(&d.keys, &op).unwrap();
    let sealed = wire::seal_op(&g, &old, &signed, vec![], &d.keys).unwrap();
    let publish = vec![GroupService::scoped(&g, page_event), GroupService::scoped(&g, sealed)];
    w.run(alice, Outcome { publish, ..Default::default() }).await;

    for d in [bob, carol] {
        assert_eq!(w.current_key(d, &g).await, announced.id(), "the journal moved on");
        assert_eq!(w.fetched_by(d).len(), 1, "device {d}: asked for once");
        assert!(!w.holds(d, &g, &announced.id()).await && !w.holds(d, &g, &other.id()).await, "device {d}");
        assert!(w.wants(d, &g).await.is_empty(), "device {d}: given up");
        assert_eq!(code(w.try_say(d, &g, "anybody").await), "group_no_key");
    }
    let said = |what: &str| w.notes.iter().filter(|n| n.contains(what)).count();
    assert_eq!((said("not the one the operation announces"), said("no envelope for this device"), w.notes.len()), (1, 1, 2), "{:?}", w.notes);
    // Alice's own envelope was in order: her device took the key from it.
    assert!(w.holds(alice, &g, &announced.id()).await);
}


#[tokio::test]
async fn an_author_stopped_between_the_pages_finishes_after_a_restart_with_the_same_events() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    let _budgets = Budgets::one_envelope_a_page();
    let before = w.current_key(bob, &g).await;
    let d = &w.devices[alice];
    let mut o = d.svc.act(&d.keys, &g, OpBody::RotateKey).await.unwrap();
    let new_id = w.current_key(alice, &g).await;
    // What goes to the outbox: the pages first, the operation last.
    let kinds: Vec<u64> = o
        .publish
        .iter()
        .map(|p| match p {
            Outbound::PublishScoped { event, .. } => kind_of(event),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(kinds, vec![1010, 1010, 1010, 1009]);
    // The process dies when one page has left. The rest is in the outbox
    // (`Outbox::enqueue_all`: all of it or none), the very events.
    let rest = o.publish.split_off(1);
    w.run(alice, Outcome { publish: std::mem::take(&mut o.publish), ..Default::default() }).await;
    assert_eq!(w.pages_on_the_relay().len(), 1);
    for d in [bob, carol] {
        assert_eq!(w.current_key(d, &g).await, before, "nobody heard of a change");
        assert!(w.wants(d, &g).await.is_empty());
    }
    w.say(bob, &g, "meanwhile").await;
    // After the restart the outbox sends the rest. A page that was sent
    // twice is the same event to the relay.
    let mut again = vec![];
    for out in &rest {
        again.push(out.clone());
    }
    w.run(alice, Outcome { publish: rest, ..Default::default() }).await;
    for d in [bob, carol] {
        assert_eq!(w.current_key(d, &g).await, new_id);
        assert!(w.holds(d, &g, &new_id).await, "device {d}");
        assert_eq!(w.fetched_by(d).len(), 1);
    }
    w.run(alice, Outcome { publish: again, ..Default::default() }).await;
    w.say(carol, &g, "after").await;
    for d in [alice, bob, carol] {
        assert_eq!(w.devices[d].texts(&g).await, vec!["meanwhile", "after"], "device {d}");
        assert_eq!(w.fetched_by(d).len(), usize::from(d != alice));
    }
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_fresh_device_replays_the_journal_and_takes_no_page_of_a_key_it_has_or_never_was_to_have() {
    for history in [true, false] {
        let mut w = World::new();
        let alice = w.person().await;
        let bob = w.person().await;
        let dave = w.person().await;
        let g = w.create(alice, GroupKind::Private, "Team", history).await;
        w.bring(alice, &g, bob).await;
        let _budgets = Budgets::one_envelope_a_page();
        w.act(alice, &g, OpBody::RotateKey).await.unwrap();
        w.say(alice, &g, "one").await;
        w.act(alice, &g, OpBody::RotateKey).await.unwrap();
        w.say(bob, &g, "two").await;
        let pages_before = w.pages_on_the_relay().len();
        assert_eq!(pages_before, 4, "two changes of the key, two holders");
        // Dave comes in. With the history closed his admission brings a
        // key of its own, in pages too.
        w.bring(alice, &g, dave).await;
        assert_eq!(w.pages_on_the_relay().len(), if history { 4 } else { 7 });
        w.catch_up(dave).await;
        w.synced(dave, &g).await;
        w.say(alice, &g, "three").await;
        let v = w.devices[dave].group(&g).await.unwrap();
        assert_eq!((v.membership.as_str(), v.members.len()), ("joined", 3), "history {history}");
        let current = w.current_key(alice, &g).await;
        assert_eq!(w.current_key(dave, &g).await, current);
        assert!(w.holds(dave, &g, &current).await);
        // The journal he replayed names every page there is. He asked for
        // none: the keys he is to have came with the welcome, and the
        // pages of before him hold nothing for him.
        let named: usize = w.devices[dave].svc.need_log(&g).await.unwrap().ordered().map(|o| o.pages.len()).sum();
        assert_eq!(named, w.pages_on_the_relay().len());
        assert!(w.fetched_by(dave).is_empty(), "history {history}: {:?}", w.pages_fetched);
        assert!(w.wants(dave, &g).await.is_empty());
        let want = if history { vec!["one", "two", "three"] } else { vec!["three"] };
        assert_eq!(w.devices[dave].texts(&g).await, want, "history {history}");
        w.say(dave, &g, "four").await;
        assert!(w.devices[bob].texts(&g).await.ends_with(&["three".to_string(), "four".to_string()]));
        assert!(w.notes.is_empty(), "{:?}", w.notes);
    }
}

#[tokio::test]
async fn a_small_operation_is_the_one_event_it_always_was() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    let old_id = w.current_key(alice, &g).await;
    let old = w.devices[alice].svc.key(&g, &old_id).await.unwrap().unwrap();
    let events_before = w.relay.len();
    w.act(alice, &g, OpBody::Remove { who: w.pk(carol) }).await.unwrap();
    let new_id = w.current_key(alice, &g).await;
    // One event, of the journal's kind, and no page anywhere.
    assert_eq!(w.relay.len(), events_before + 1);
    assert!(w.pages_on_the_relay().is_empty() && w.pages_fetched.is_empty());
    let event = w.relay.last().unwrap();
    assert_eq!(kind_of(event), 1009);
    // Its content, out of the seal, is the payload of before to the byte:
    // version 1, the signed operation, the envelopes beside it.
    let plain = String::from_utf8(old.open(content_of(event)).unwrap()).unwrap();
    assert!(plain.starts_with(r#"{"v":1,"t":"op","event":{"#), "{plain}");
    let payload: Payload = serde_json::from_str(&plain).unwrap();
    let again = Payload { v: 1, t: "op".into(), event: payload.event.clone(), envelopes: payload.envelopes.clone(), keys: vec![] };
    assert_eq!(serde_json::to_string(&again).unwrap(), plain);
    assert_eq!(plain.matches(r#"{"to":""#).count(), 2);
    assert!(plain.ends_with(r#""}]}"#) && plain.contains(r#"},"envelopes":[{"to":""#), "{plain}");
    // The operation inside: version 1, no pages, the canonical form of before.
    let content = payload.event["content"].as_str().unwrap();
    let op: Op = serde_json::from_str(content).unwrap();
    assert_eq!((op.v, op.pages.len()), (1, 0));
    assert_eq!(
        content,
        format!(
            r#"{{"v":1,"group_id":"{g}","author":"{}","parents":["{}"],"created_at":{},"key":"{}","op":"remove","who":"{}"}}"#,
            w.pk(alice).as_hex(),
            op.parents[0].0,
            op.created_at,
            new_id.0,
            w.pk(carol).as_hex()
        )
    );
    // The envelopes: NIP-44 from the author, as text, one per holder.
    let mut to: Vec<&str> = payload.envelopes.iter().map(|e| e.to.as_hex()).collect();
    to.sort();
    let mut holders = vec![w.pk(alice).as_hex().to_string(), w.pk(bob).as_hex().to_string()];
    holders.sort();
    assert_eq!(to, holders);
    for e in &payload.envelopes {
        let bytes = e.bytes().unwrap();
        assert_eq!((e.ct.len(), bytes.len(), bytes[0]), (176, 131, wire::ENVELOPE_NIP44));
    }
    assert!(w.holds(bob, &g, &new_id).await);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn a_device_of_before_the_pages_keeps_the_operation_for_its_update_and_reads_it_then() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.say(alice, &g, "before").await;
    let old_id = w.current_key(alice, &g).await;
    let _budgets = Budgets::one_envelope_a_page();
    w.offline(bob);
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let new_id = w.current_key(alice, &g).await;
    w.say(alice, &g, "new epoch").await;

    // Bob's app reads operations up to version 2, as every build before
    // the pages does.
    crate::wire::READS_UP_TO.with(|c| c.set(Some(2)));
    w.online(bob).await;
    let v = w.devices[bob].group(&g).await.unwrap();
    assert_eq!((v.membership.as_str(), v.needs_update, v.members.len()), ("joined", true, 2), "it asks for an update, and nothing else changed");
    assert_eq!(w.parked_ops(bob, &g).await, 1, "the operation is kept, not dropped");
    assert_eq!(w.current_key(bob, &g).await, old_id, "its journal stands where it stood");
    assert_eq!(w.devices[bob].svc.need_log(&g).await.unwrap().ordered().filter(|o| !o.pages.is_empty()).count(), 0);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before"]);
    // It knows nothing of pages: none asked for, none taken.
    assert!(w.wants(bob, &g).await.is_empty() && w.fetched_by(bob).is_empty());
    assert!(!w.holds(bob, &g, &new_id).await);
    assert!(w.notes.is_empty(), "nothing was refused as bad: {:?}", w.notes);
    // The same again changes nothing (the relay sends its history anew).
    w.catch_up(bob).await;
    assert_eq!(w.parked_ops(bob, &g).await, 1);
    assert_eq!(w.current_key(bob, &g).await, old_id);

    // Updated: what was kept is read, the page is asked for, the key comes.
    crate::wire::READS_UP_TO.with(|c| c.set(None));
    w.synced(bob, &g).await;
    let v = w.devices[bob].group(&g).await.unwrap();
    assert_eq!((v.membership.as_str(), v.needs_update), ("joined", false));
    assert_eq!(w.current_key(bob, &g).await, new_id);
    assert!(w.holds(bob, &g, &new_id).await);
    assert_eq!(w.fetched_by(bob).len(), 1);
    assert_eq!(w.devices[bob].texts(&g).await, vec!["before", "new epoch"]);
    w.say(bob, &g, "updated").await;
    assert_eq!(w.devices[alice].texts(&g).await, vec!["before", "new epoch", "updated"]);
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}

#[tokio::test]
async fn two_managers_changing_the_key_at_once_leave_everybody_on_one_key_with_nothing_unread() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let mallory = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    for p in [bob, carol, mallory] {
        w.bring(alice, &g, p).await;
    }
    w.act(alice, &g, OpBody::SetRole { who: w.pk(mallory), role: Role::Admin }).await.unwrap();
    let _budgets = Budgets::one_envelope_a_page();
    // Alice changes the key; mallory, who has not heard of it, changes it
    // too. Carol speaks in between, under alice's key.
    w.offline(mallory);
    w.act(alice, &g, OpBody::RotateKey).await.unwrap();
    let alices = w.current_key(alice, &g).await;
    w.say(carol, &g, "between").await;
    let d = &w.devices[mallory];
    let o = d.svc.act(&d.keys, &g, OpBody::RotateKey).await.unwrap();
    let hers = w.current_key(mallory, &g).await;
    w.run(mallory, o).await;
    w.online(mallory).await;
    for d in [alice, bob, carol, mallory] {
        w.synced(d, &g).await;
    }
    // One order of the two operations for everybody, so one current key;
    // and both keys on every device, each from its own page: the one that
    // is current, and the one something was said under.
    let current = w.current_key(alice, &g).await;
    assert!(current == alices || current == hers);
    for d in [alice, bob, carol, mallory] {
        assert_eq!(w.current_key(d, &g).await, current, "device {d}");
        assert!(w.holds(d, &g, &current).await, "device {d}");
        assert!(w.holds(d, &g, &alices).await, "device {d}: carol spoke under it");
        assert!(w.wants(d, &g).await.is_empty(), "device {d}");
        assert_eq!(w.devices[d].group(&g).await.unwrap().undecrypted, 0, "device {d}");
    }
    w.say(bob, &g, "after").await;
    for d in [alice, bob, carol, mallory] {
        assert_eq!(w.devices[d].texts(&g).await, vec!["between", "after"], "device {d}");
    }
    assert!(w.notes.is_empty(), "{:?}", w.notes);
}
