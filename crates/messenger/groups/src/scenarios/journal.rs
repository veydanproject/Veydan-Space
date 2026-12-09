// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The journal of a group against the faults of the backend audit of
//! 2026-12 (the backend audit of 2026-12 §3): a heal decided by
//! the journal and not by one event of its kind (§3.1), an operation that
//! never came asked for again (§3.2), a forged `create` for a row that
//! waits for its journal (§3.6), and a clock far ahead of the others (§3.5).

use super::*;
use crate::op::Op;
use messenger_core::RawEvent;
use messenger_store::events_raw;

impl World {
    /// What the ingress of device `i` stores of an event it got: the local
    /// set `journal_heal` and the reconciliation read.
    async fn stored(&self, i: usize, event: &WireEvent) {
        let ev: Event = serde_json::from_value(event.json.clone()).unwrap();
        let raw = RawEvent {
            id: event.id.clone(),
            kind: ev.kind.as_u16(),
            pubkey: PubKey::parse(&ev.pubkey.to_hex()).unwrap(),
            created_at: Timestamp(ev.created_at.as_secs() as i64),
            json: event.json.clone(),
            source: EventSource::Relay { url: RelayUrl::parse(RELAY).unwrap() },
        };
        events_raw::insert_if_new(&self.devices[i].svc.store, &raw).await.unwrap();
    }

    /// Everything the relay holds under the journal's kind, as stored by `i`.
    async fn stored_journal(&self, i: usize) {
        let journal: Vec<WireEvent> =
            self.relay.iter().filter(|e| e.json["kind"].as_u64() == Some(u64::from(crate::wire::KIND_GROUP_JOURNAL))).cloned().collect();
        for e in &journal {
            self.stored(i, e).await;
        }
    }

    /// An operation of `who` dated `at`, sealed with the group's current
    /// key as `who` holds it: what any member's device makes, whatever
    /// its clock says.
    async fn op_dated(&self, who: usize, group: &str, at: i64, body: OpBody) -> WireEvent {
        let d = &self.devices[who];
        let log = d.svc.need_log(group).await.unwrap();
        let key_id = log.state().current_key.clone().unwrap();
        let key = d.svc.key(group, &key_id).await.unwrap().unwrap();
        let op = log.next(&d.pk(), at, body);
        let signed = crate::wire::sign_op(&d.keys, &op).unwrap();
        crate::wire::seal_op(group, &key, &signed, vec![], &d.keys).unwrap()
    }
}

/// §3.1: a group made before the journal had its own kind, the relay's
/// copy of its journal gone with the term. One event of the group under
/// the journal's kind is here (Bob's Leave of today): that is no journal.
/// The manager's journal is not all inside the events stored here, so
/// the heal publishes it anew; once it is all there, the heal says so and
/// publishes nothing. A member who is no manager decides nothing.
#[tokio::test]
async fn the_heal_publishes_anew_when_the_create_is_not_under_the_journal_kind_though_another_event_is() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let dave = w.person().await;
    let g = w.create(alice, GroupKind::Public, "Town square", true).await;
    let link = w.devices[alice].group(&g).await.unwrap().link.unwrap();
    w.open_link(bob, &link).await;
    w.open_link(dave, &link).await;
    w.catch_up(bob).await;
    w.catch_up(dave).await;
    // As the build before this one published: nothing under the journal's kind.
    w.relay.retain(|e| e.json["kind"].as_u64() != Some(u64::from(crate::wire::KIND_GROUP_JOURNAL)));
    w.clock.0.fetch_add(8 * DAY, Ordering::SeqCst);
    w.relay_forgets_older_than(7 * DAY);
    // Bob leaves today: one word of the journal under its kind, which
    // Alice's device stores as it comes.
    w.act(bob, &g, OpBody::Leave).await.unwrap();
    assert_eq!(w.relay_count(crate::wire::KIND_GROUP_JOURNAL), 1);
    w.stored_journal(alice).await;

    let heal = {
        let d = &w.devices[alice];
        d.svc.journal_heal(&d.keys, &g).await.unwrap().expect("a manager decides")
    };
    assert_eq!((heal.ops, heal.missing), (4, 3), "create and two joins are not under the kind; the leave is");
    assert_eq!(heal.publish.len(), 4, "the whole journal anew");
    let none = {
        let d = &w.devices[dave];
        d.svc.journal_heal(&d.keys, &g).await.unwrap()
    };
    assert!(none.is_none(), "a member who is no manager decides nothing");

    w.tick();
    w.run(alice, Outcome { publish: heal.publish, ..Default::default() }).await;
    // The copies came back to Alice as echoes: the journal is all there.
    w.stored_journal(alice).await;
    let again = {
        let d = &w.devices[alice];
        d.svc.journal_heal(&d.keys, &g).await.unwrap().unwrap()
    };
    assert_eq!((again.ops, again.missing, again.publish.len()), (4, 0, 0));
    // A newcomer by the link gets in by what the relay holds now.
    w.open_link(carol, &link).await;
    assert_eq!(w.devices[carol].group(&g).await.unwrap().membership, "joined");
    w.say(carol, &g, "made it").await;
    assert_eq!(w.devices[alice].texts(&g).await, vec!["made it"]);
}

/// §3.2: Bob never got Carol's join. Alice's edit, on top of it, waits
/// at Bob's for its parent; the group says its journal has a gap, and the
/// operation it waits for is the join. Carol's word is held as an
/// outsider's. When the relay is asked again (as the runtime does on the
/// gap) the join comes: the edit is taken, and Carol's word with it.
#[tokio::test]
async fn an_operation_whose_parent_never_came_makes_the_group_ask_for_it_and_both_apply_when_it_comes() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Public, "Town square", true).await;
    let link = w.devices[alice].group(&g).await.unwrap().link.unwrap();
    w.open_link(bob, &link).await;
    w.catch_up(bob).await;

    // Carol joins while Bob is away; what he missed is lost on its way.
    w.offline(bob);
    w.open_link(carol, &link).await;
    w.devices[bob].missed.clear();
    w.online(bob).await;
    assert_eq!(w.devices[bob].group(&g).await.unwrap().members.len(), 2);
    let join = {
        let log = w.devices[alice].svc.need_log(&g).await.unwrap();
        let id = log.ordered().find(|o| o.body == OpBody::Join && o.author == w.pk(carol)).unwrap().id().0;
        id
    };

    // Alice's edit names the join as its parent.
    w.tick();
    let edit = {
        let d = &w.devices[alice];
        d.svc.act(&d.keys, &g, Settings { about: Some("edited".into()), ..Settings::default() }.body()).await.unwrap()
    };
    let event = match &edit.publish[0] {
        Outbound::PublishScoped { event, .. } => event.clone(),
        other => panic!("{other:?}"),
    };
    w.relay.push(event.clone());
    let o = w.deliver(bob, &Wire::Group(event), false).await;
    assert_eq!(o.gaps, vec![g.clone()], "the journal here has a gap");
    w.run(bob, o).await;
    assert_eq!(w.devices[bob].svc.journal_missing(&g).await.unwrap(), vec![join], "the join is what it waits for");
    assert_eq!(w.devices[bob].group(&g).await.unwrap().about, "", "the edit waits");
    w.say(carol, &g, "hello from carol").await;
    assert!(w.devices[bob].texts(&g).await.is_empty(), "an outsider's word is held");

    // The ask: what the relay holds of the group's journal.
    let journal: Vec<WireEvent> =
        w.relay.iter().filter(|e| e.json["kind"].as_u64() == Some(u64::from(crate::wire::KIND_GROUP_JOURNAL))).cloned().collect();
    for e in journal.into_iter().rev() {
        let o = w.deliver(bob, &Wire::Group(e), true).await;
        w.run(bob, o).await;
    }
    assert!(w.devices[bob].svc.journal_missing(&g).await.unwrap().is_empty());
    let v = w.devices[bob].group(&g).await.unwrap();
    assert_eq!((v.members.len(), v.about.as_str()), (3, "edited"));
    assert_eq!(w.devices[bob].texts(&g).await, vec!["hello from carol"], "the held word was judged again");
}

/// §3.6: a row made before its journal (a welcome without the journal)
/// takes the `create` of the group's maker alone. A member holding the
/// key forges a `create` in their own name; it comes first, and is
/// refused, for the welcome named the maker. The journal that follows is
/// the group's.
#[tokio::test]
async fn a_forged_create_for_a_row_that_waits_for_its_journal_is_refused_when_the_maker_is_known() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let mallory = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, mallory).await;
    w.say(alice, &g, "one").await;

    // Mallory's `create` of the same group, sealed with the key she holds;
    // the world serves the newest first, so it is read before the rest.
    let forged = {
        let d = &w.devices[mallory];
        let log = d.svc.need_log(&g).await.unwrap();
        let key = d.svc.key(&g, log.state().current_key.as_ref().unwrap()).await.unwrap().unwrap();
        let body = OpBody::Create { kind: GroupKind::Private, name: "Mine".into(), about: String::new(), picture: String::new(), history_for_new: true };
        let op = Op::new(&g, &d.pk(), vec![], w.clock.now().secs(), body).with_key(key.id());
        let signed = crate::wire::sign_op(&d.keys, &op).unwrap();
        crate::wire::seal_op(&g, &key, &signed, vec![], &d.keys).unwrap()
    };
    w.relay.push(forged);

    let bob2 = w.device(w.devices[bob].keys.clone()).await;
    w.tick();
    let out = {
        let d = &w.devices[bob];
        let body = d.svc.welcome_body(&g, false, &d.pk(), &d.pk()).await.unwrap();
        assert_eq!(body.creator.as_deref(), Some(w.pk(alice).as_hex()), "the welcome names the maker");
        d.svc.dm(&d.keys, &g, &d.pk(), crate::wire::dm_envelope(crate::wire::T_WELCOME, &body).unwrap(), false, messenger_dm::wrap::Wake::Peer).await.unwrap()
    };
    w.run(bob, Outcome { publish: out, ..Default::default() }).await;
    let v = w.devices[bob2].group(&g).await.expect("the group is here");
    assert_eq!((v.membership.as_str(), v.name.as_str()), ("joined", "Team"));
    assert_eq!(v.owner, w.pk(alice).as_hex());
    assert_eq!(v.members.len(), 3);
    assert_eq!(w.devices[bob2].texts(&g).await, vec!["one"]);
}

/// §3.5: Alice's device runs a day ahead. Her operation, dated tomorrow,
/// waits at Bob's until his clock reaches it: the time line of the group
/// stays at now, and an operation made meanwhile is dated now (a timed
/// mute is no nonsense). A day later it is taken. One dated weeks ahead is
/// dropped.
#[tokio::test]
async fn an_operation_from_a_clock_a_day_ahead_waits_and_the_time_line_stays_at_now() {
    let mut w = World::new();
    let alice = w.person().await;
    let bob = w.person().await;
    let carol = w.person().await;
    let g = w.create(alice, GroupKind::Private, "Team", true).await;
    w.bring(alice, &g, bob).await;
    w.bring(alice, &g, carol).await;
    w.act(alice, &g, OpBody::SetRole { who: w.pk(bob), role: Role::Admin }).await.unwrap();

    let now = w.clock.now().secs();
    let ahead = w.op_dated(alice, &g, now + DAY, Settings { name: Some("Tomorrow".into()), ..Settings::default() }.body()).await;
    let o = w.deliver(bob, &Wire::Group(ahead), false).await;
    assert!(o.notes.iter().any(|n| n.contains("ahead of my clock")), "{:?}", o.notes);
    w.run(bob, o).await;
    assert_eq!(w.devices[bob].group(&g).await.unwrap().name, "Team", "it waits");
    let (held, _) = messenger_store::groups::pending_prefix_size(&w.devices[bob].svc.store, &g, crate::inbound::AHEAD).await.unwrap();
    assert_eq!(held, 1);
    let head = op_time(&w, bob, &g, |_| true).await;
    assert!(head <= w.clock.now().secs(), "the time line stays at now");

    // Bob mutes Carol for an hour: dated now, so the end lies ahead of it.
    w.tick();
    let until = w.clock.now().secs() + 3600;
    w.act(bob, &g, OpBody::SetMuted { who: w.pk(carol), muted: true, until: Some(until) }).await.unwrap();
    let muted_at = op_time(&w, carol, &g, |b| matches!(b, OpBody::SetMuted { .. })).await;
    assert!(muted_at <= w.clock.now().secs() + crate::wire::OP_SKEW_SECS);

    // Weeks ahead: nobody's clock.
    let far = w.op_dated(alice, &g, w.clock.now().secs() + 30 * DAY, Settings { name: Some("Next month".into()), ..Settings::default() }.body()).await;
    let o = w.deliver(bob, &Wire::Group(far), false).await;
    assert!(o.notes.iter().any(|n| n.contains("far ahead")), "{:?}", o.notes);
    let (held, _) = messenger_store::groups::pending_prefix_size(&w.devices[bob].svc.store, &g, crate::inbound::AHEAD).await.unwrap();
    assert_eq!(held, 1, "not kept");

    // A day later Bob's clock reached it: the care of the group takes it.
    w.clock.0.fetch_add(DAY, Ordering::SeqCst);
    w.synced(bob, &g).await;
    assert_eq!(w.devices[bob].group(&g).await.unwrap().name, "Tomorrow");
    let (held, _) = messenger_store::groups::pending_prefix_size(&w.devices[bob].svc.store, &g, crate::inbound::AHEAD).await.unwrap();
    assert_eq!(held, 0);
}
