// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! GRP-3.1 of the backend audit of 2026-12: `heal_journal` of
//! the runtime decides that a group's journal is on the relay when one
//! event of the group under kind 1009 is in the device's own
//! `msg_events_raw`, writes `groups.journal_published.<id> = "seen"` and
//! never looks again. A group made before 1009 had its journal under
//! kind 9, which the relay's term deletes; a single later 1009 (a member's
//! Leave) then latches the heal, the `create` is never published anew,
//! and a newcomer by the link stays «joining» for ever.
//!
//! The group of the stand is made by this build, so its journal is under
//! 1009 from the start; the probe turns it into a group of before: the
//! relay loses every event of the group (the term), and the owner's device
//! loses the 1009 rows of the group in `msg_events_raw` and the latch (a
//! device that got the journal under kind 9 and never healed), while its
//! journal of operations stays. Then one 1009 comes: b leaves while a is
//! closed. a opens again, heals or not, and c opens the link.

use crate::probe::{ensure, Log, Outcome, Probe};
use crate::{Device, Stand};
use async_trait::async_trait;
use messenger_runtime::{GroupKind, GroupOp, GroupView};
use messenger_store::{events_raw, settings};
use nostr::key::Keys;
use nostr_sdk::prelude::{Filter, Kind, SingleLetterTag};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(30);
/// How long c may wait for the journal after opening the link.
const JOIN_WAIT: Duration = Duration::from_secs(90);
const KIND_GROUP_EVENT: u16 = 9;
const KIND_GROUP_JOURNAL: u16 = 1009;

pub struct HealJournalLatch;

#[async_trait]
impl Probe for HealJournalLatch {
    fn name(&self) -> &str {
        "heal_journal_latch"
    }

    fn audit_ref(&self) -> &str {
        "GRP-3.1"
    }

    fn about(&self) -> &str {
        "a group whose journal the relay lost: one later 1009 (a Leave) latches heal_journal, a newcomer by the link stays joining"
    }

    async fn run(&self, stand: &mut Stand, log: &mut Log) -> Outcome {
        body(stand, log).await.into()
    }
}

async fn body(stand: &mut Stand, log: &mut Log) -> Result<(), String> {
    log.step("a makes a public group, b joins by the link");
    let mut a = stand.device("a", &Keys::generate()).await?;
    let b = stand.device("b", &Keys::generate()).await?;
    let g = a
        .rt()
        .group_create(GroupKind::Public, "Before 1009", "", true, None)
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
    log.note(
        "a latch after the join",
        latch(&a, &gid).await.unwrap_or_else(|| "none".into()),
    );

    // The term of the relay: nothing of the group is left there.
    log.step("the relay and a forget the journal");
    let on_relay = group_filter(&gid);
    log.note(
        "relay 1009 at first",
        count(stand, &gid, KIND_GROUP_JOURNAL).await,
    );
    stand.relay().delete(on_relay.clone()).await;
    ensure(
        stand.relay().events(on_relay).await.is_empty(),
        "the relay kept events of the group after the delete",
    )?;
    // a got its journal under kind 9 and never healed: no 1009 row of the
    // group in msg_events_raw, no latch. The journal of operations stays.
    let rows = events_raw::forget_tagged(a.store(), KIND_GROUP_JOURNAL, &gid)
        .await
        .map_err(|e| format!("a: msg_events_raw not cleared: {e}"))?;
    settings::delete(a.store(), &latch_key(&gid))
        .await
        .map_err(|e| format!("a: latch not cleared: {e}"))?;
    log.note("a 1009 rows removed", rows);
    a.stop().await;

    // One 1009 of the group after that: b's Leave, while a is closed.
    log.step("b leaves while a is closed");
    b.rt()
        .group_act(&gid, GroupOp::Leave)
        .await
        .map_err(|e| format!("b: leave: {e}"))?;
    wait_until_relay(stand, &gid, 1).await?;
    let before = count(stand, &gid, KIND_GROUP_JOURNAL).await;
    log.note("relay 1009 after the leave", before);

    // heal_journal runs after the catch-up and SETTLE_AFTER_SYNC.
    log.step("a opens again and looks after its group");
    a.restart().await?;
    a.wait_until("the heal of the group decided", WAIT, || async {
        latch(&a, &gid).await.is_some()
    })
    .await?;
    let latched = latch(&a, &gid).await.unwrap_or_default();
    log.note("a latch after the restart", latched.clone());
    log.note(
        "relay 1009 after the heal",
        count(stand, &gid, KIND_GROUP_JOURNAL).await,
    );

    log.step("c opens the link");
    let c = stand.device("c", &Keys::generate()).await?;
    c.rt()
        .group_open_link(&link_for(&link, c.proxy().url()), "")
        .await
        .map_err(|e| format!("c: open the link: {e}"))?;
    let joined = c
        .wait_until("joined by the link", JOIN_WAIT, || async {
            view(&c, &gid)
                .await
                .is_some_and(|v| v.membership == "joined" && v.members.len() >= 2)
        })
        .await;
    let after = count(stand, &gid, KIND_GROUP_JOURNAL).await;
    let c_view = view(&c, &gid).await;
    let c_state = c_view
        .as_ref()
        .map_or("none".to_string(), |v| v.membership.clone());
    log.note("relay 1009 at the end", after);
    log.note("c state", c_state.clone());
    log.note("c members", c_view.as_ref().map_or(0, |v| v.members.len()));
    if joined.is_err() || after <= before {
        return Err(format!(
            "c is «{c_state}» {} s after opening the link: the relay holds {after} event(s) of the \
             group under 1009 ({before} after b's Leave), no `create`; a's heal_journal wrote \
             groups.journal_published = {latched:?} on the one 1009 it stored and published \
             nothing anew",
            JOIN_WAIT.as_secs()
        ));
    }
    Ok(())
}

/// The link of a group as `device` would get it from its own home set:
/// a device of the stand knows its proxy alone, and a link whose `r=`
/// names another proxy is `server_unknown` there. Same relay behind both.
pub(crate) fn link_for(link: &str, relay: &str) -> String {
    let Some((head, query)) = link.split_once('?') else {
        return link.to_string();
    };
    let params: Vec<String> = query
        .split('&')
        .map(|p| {
            if p.starts_with("r=") {
                format!("r={}", encode(relay))
            } else {
                p.to_string()
            }
        })
        .collect();
    format!("{head}?{}", params.join("&"))
}

/// Percent-encoding as `messenger_links::uri::encode` writes a link.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn group_filter(gid: &str) -> Filter {
    Filter::new()
        .kinds([Kind::from(KIND_GROUP_EVENT), Kind::from(KIND_GROUP_JOURNAL)])
        .custom_tag(SingleLetterTag::LOWERCASE_H, gid)
}

async fn count(stand: &Stand, gid: &str, kind: u16) -> usize {
    stand
        .relay()
        .events(group_filter(gid))
        .await
        .iter()
        .filter(|e| e.kind.as_u16() == kind)
        .count()
}

async fn wait_until_relay(stand: &Stand, gid: &str, n: usize) -> Result<(), String> {
    crate::wait_until("relay: the leave of b", WAIT, || async {
        count(stand, gid, KIND_GROUP_JOURNAL).await >= n
    })
    .await
}

fn latch_key(gid: &str) -> String {
    format!("groups.journal_published.{gid}")
}

async fn latch(d: &Device, gid: &str) -> Option<String> {
    settings::get(d.store(), &latch_key(gid))
        .await
        .ok()
        .flatten()
}

async fn view(d: &Device, gid: &str) -> Option<GroupView> {
    d.rt().group_get(gid).await.ok()
}

async fn wait_joined(d: &Device, gid: &str, members: usize) -> Result<(), String> {
    d.wait_until("joined", WAIT, || async {
        view(d, gid)
            .await
            .is_some_and(|v| v.membership == "joined" && v.members.len() >= members)
    })
    .await
}

async fn wait_members(d: &Device, gid: &str, members: usize) -> Result<(), String> {
    d.wait_until(&format!("{members} members"), WAIT, || async {
        view(d, gid)
            .await
            .is_some_and(|v| v.members.len() >= members)
    })
    .await
}
