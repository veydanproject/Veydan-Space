// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! GRP-3.2 of the backend audit of 2026-12: an operation of a
//! group's journal that one member never received is never asked for
//! again. `OpLog::insert` parks what names a missing parent as waiting,
//! and `OpLog::missing` has no caller outside the tests, so the member's
//! journal stays without it: a newcomer whose Join was lost is an outsider
//! there, their messages are held and dropped after a day.
//!
//! a makes a public group, b joins; while c joins by the link, b's proxy
//! drops on the way to b the one new 1009 of the group (c's Join),
//! mid-session, so that no catch-up of a start fetches it again. Then a
//! edits the group, an operation on top of c's Join that b receives and
//! parks as waiting for its parent (what `missing` would name), and c
//! writes: b should come to know c.

use super::heal_journal_latch::link_for;
use crate::probe::{ensure, Log, Outcome, Probe};
use crate::proxy::{event_of, Direction};
use crate::{Device, Stand};
use async_trait::async_trait;
use messenger_runtime::{GroupKind, GroupOp, GroupView};
use nostr::key::Keys;
use nostr_sdk::prelude::{Filter, Kind, SingleLetterTag};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(30);
/// How long b may take to come to know c and read c's text.
const HEAL_WAIT: Duration = Duration::from_secs(60);
const KIND_GROUP_JOURNAL: u64 = 1009;
const FROM_C: &str = "hello from c";
const ABOUT: &str = "edited after c came";
/// The bucket prefix of `msg_group_pending` for what waits for its
/// author's standing (`messenger_groups::inbound::HELD`).
const HELD: &str = "held:";

pub struct LostOpRequested;

#[async_trait]
impl Probe for LostOpRequested {
    fn name(&self) -> &str {
        "lost_op_requested"
    }

    fn audit_ref(&self) -> &str {
        "GRP-3.2"
    }

    fn about(&self) -> &str {
        "b misses c's Join (one 1009 dropped mid-session): b never asks for it, c stays an outsider, c's text is held"
    }

    async fn run(&self, stand: &mut Stand, log: &mut Log) -> Outcome {
        body(stand, log).await.into()
    }
}

async fn body(stand: &mut Stand, log: &mut Log) -> Result<(), String> {
    log.step("a makes a public group, b joins by the link");
    let a = stand.device("a", &Keys::generate()).await?;
    let b = stand.device("b", &Keys::generate()).await?;
    let g = a
        .rt()
        .group_create(GroupKind::Public, "Lost op", "", true, None)
        .await
        .map_err(|e| format!("a: create: {e}"))?;
    let gid = g.id.clone();
    let link = g.link.clone().ok_or("a: the owner got no link")?;
    log.note("group", gid.clone());
    b.rt()
        .group_open_link(&link_for(&link, b.proxy().url()), "")
        .await
        .map_err(|e| format!("b: open the link: {e}"))?;
    wait_joined(&b, &gid, 2).await?;
    wait_members(&a, &gid, 2).await?;

    // The outer event of an operation is not signed by its author (the
    // seal), so what is dropped is every 1009 of the group the relay did
    // not hold before c came, whatever subscription of b's it comes by:
    // c's Join, and the probe checks that nothing else was.
    log.step("c joins, b's proxy drops the new 1009");
    let before: HashSet<String> = journal_ids(stand, &gid).await;
    let dropped: Arc<Mutex<Vec<String>>> = Arc::default();
    {
        let (dropped, before, gid) = (dropped.clone(), before.clone(), gid.clone());
        b.proxy().drop_frames(
            Direction::ToClient,
            Box::new(move |t| {
                let Some(e) = event_of(t) else { return false };
                let id = e["id"].as_str().unwrap_or_default();
                let hit = e["kind"].as_u64() == Some(KIND_GROUP_JOURNAL)
                    && has_h(&e, &gid)
                    && !before.contains(id);
                if hit {
                    dropped.lock().unwrap().push(id.to_string());
                }
                hit
            }),
        );
    }
    let dropped_before = b.proxy().counters().dropped;
    let c = stand.device("c", &Keys::generate()).await?;
    c.rt()
        .group_open_link(&link_for(&link, c.proxy().url()), "")
        .await
        .map_err(|e| format!("c: open the link: {e}"))?;
    wait_joined(&c, &gid, 3).await?;
    wait_members(&a, &gid, 3).await?;
    // a has c, so the Join is on the relay; b's copy is on its way.
    let new: Vec<String> = {
        let mut new: Vec<String> = journal_ids(stand, &gid)
            .await
            .difference(&before)
            .cloned()
            .collect();
        new.sort();
        new
    };
    let dropped_ids = || {
        let mut ids = dropped.lock().unwrap().clone();
        ids.sort();
        ids.dedup();
        ids
    };
    b.wait_until("the new 1009 reached its proxy", WAIT, || async {
        new.iter().all(|id| dropped_ids().contains(id))
    })
    .await?;
    let ids = dropped_ids();
    let frames = b.proxy().counters().dropped - dropped_before;
    b.proxy().clear_rules();
    log.note("new 1009 on the relay", new.len());
    log.note("dropped frames to b", frames);
    log.note("dropped ids", ids.join(","));
    ensure(
        ids.len() == 1 && ids == new,
        format!(
            "expected one new 1009 of the group (c's Join) dropped on the way to b; \
             new on the relay {new:?}, dropped {ids:?}"
        ),
    )?;
    let lost = ids[0].clone();
    let reqs_after_drop = b.proxy().subscriptions().len();
    // From now on nothing is dropped; the 1009 of the group that reach b
    // are only written down.
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    {
        let (seen, gid) = (seen.clone(), gid.clone());
        b.proxy().drop_frames(
            Direction::ToClient,
            Box::new(move |t| {
                if let Some(e) = event_of(t) {
                    if e["kind"].as_u64() == Some(KIND_GROUP_JOURNAL) && has_h(&e, &gid) {
                        let id = e["id"].as_str().unwrap_or_default().to_string();
                        seen.lock().unwrap().push(id);
                    }
                }
                false
            }),
        );
    }

    // An operation whose parent is the lost Join reaches b: b's journal
    // now knows a parent is missing.
    log.step("a edits the group, c writes");
    let edit: GroupOp = serde_json::from_value(serde_json::json!({
        "op": "edit_settings",
        "about": ABOUT,
    }))
    .map_err(|e| format!("the edit: {e}"))?;
    a.rt()
        .group_act(&gid, edit)
        .await
        .map_err(|e| format!("a: edit: {e}"))?;
    c.rt()
        .group_send_text(&gid, FROM_C, None)
        .await
        .map_err(|e| format!("c: send: {e}"))?;
    // a knows c: the text is there to be read by a member whose journal has
    // the Join.
    a.wait_until("c's text", WAIT, || async {
        texts(&a, &gid).await.iter().any(|t| t == FROM_C)
    })
    .await?;

    log.step("b comes to know c");
    let healed = b
        .wait_until("c as a member and c's text", HEAL_WAIT, || async {
            members(&b, &gid).await >= 3 && texts(&b, &gid).await.iter().any(|t| t == FROM_C)
        })
        .await;
    let b_members = members(&b, &gid).await;
    let b_texts = texts(&b, &gid).await;
    let subs = b.proxy().subscriptions();
    let new_reqs = &subs[reqs_after_drop.min(subs.len())..];
    let asked_for_it = new_reqs
        .iter()
        .any(|s| s.filters.to_string().contains(lost.as_str()));
    let asked_1009 = new_reqs.iter().filter(|s| s.asks_kind(1009)).count();
    // What b keeps aside for an author its journal does not know yet.
    let held = messenger_store::groups::pending_prefix_size(b.store(), &gid, HELD)
        .await
        .map_or(-1, |(n, _)| n);
    log.note("b held", held);
    log.note("b members", b_members);
    let later: Vec<String> = seen.lock().unwrap().clone();
    let lost_came = later.contains(&lost);
    log.note("1009 to b after the drop", later.len());
    log.note("the lost Join reached b later", lost_came);
    let b_edit = view(&b, &gid).await.is_some_and(|v| v.about == ABOUT);
    log.note("b has a's edit", b_edit);
    log.note("b has c's text", b_texts.iter().any(|t| t == FROM_C));
    log.note("b REQs after the drop", new_reqs.len());
    log.note("b REQs for 1009 after the drop", asked_1009);
    log.note("b asked for the lost id", asked_for_it);
    if healed.is_err() {
        return Err(format!(
            "b sees {b_members} member(s) and not c's text {} s after c joined: c's Join \
             ({lost}), dropped once on its way to b, never came again ({} REQ(s) of b since, \
             {asked_1009} for 1009, the lost id asked for: {asked_for_it}), though {} later 1009 \
             of the group came, a's edit on top of it (applied at b: {b_edit}), the Join among \
             them: {lost_came}; c is an outsider in b's journal, {held} \
             event(s) held at b",
            HEAL_WAIT.as_secs(),
            new_reqs.len(),
            later.len(),
        ));
    }
    Ok(())
}

/// Whether the event (JSON) carries the group's `h` tag.
fn has_h(e: &serde_json::Value, gid: &str) -> bool {
    e["tags"].as_array().is_some_and(|tags| {
        tags.iter()
            .any(|t| t[0] == "h" && t[1].as_str() == Some(gid))
    })
}

/// The ids of the group's events under 1009 the relay holds.
async fn journal_ids(stand: &Stand, gid: &str) -> HashSet<String> {
    let filter = Filter::new()
        .kind(Kind::from(KIND_GROUP_JOURNAL as u16))
        .custom_tag(SingleLetterTag::LOWERCASE_H, gid);
    stand
        .relay()
        .events(filter)
        .await
        .iter()
        .map(|e| e.id.to_hex())
        .collect()
}

async fn view(d: &Device, gid: &str) -> Option<GroupView> {
    d.rt().group_get(gid).await.ok()
}

async fn members(d: &Device, gid: &str) -> usize {
    view(d, gid).await.map_or(0, |v| v.members.len())
}

/// The texts of the group's chat on `d`, oldest first.
async fn texts(d: &Device, gid: &str) -> Vec<String> {
    let Some(v) = view(d, gid).await else {
        return Vec::new();
    };
    d.rt()
        .dm()
        .messages(&v.chat_id, None, 500)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.content_type == "text")
        .filter_map(|m| m.text)
        .collect()
}

async fn wait_joined(d: &Device, gid: &str, members: usize) -> Result<(), String> {
    d.wait_until("joined", WAIT, || async {
        view(d, gid)
            .await
            .is_some_and(|v| v.membership == "joined" && v.members.len() >= members)
    })
    .await
}

async fn wait_members(d: &Device, gid: &str, n: usize) -> Result<(), String> {
    d.wait_until(&format!("{n} members"), WAIT, || async {
        members(d, gid).await >= n
    })
    .await
}
