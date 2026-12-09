// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Inbound consumers owned by the groups module.
//!
//! Two doors: events of the groups themselves, and the direct messages
//! that carry invitations, requests, welcomes and keys. The second one
//! stands in front of the chat handler and lets ordinary messages through.

use crate::service::{GroupService, Outcome};
use async_trait::async_trait;
use messenger_core::{Context, DmInbound, Effect, GroupInbound, Handler, MetaInbound, PubKey, Result};
use sha2::Digest as _;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::mpsc;

/// What a handler cannot do itself and asks its host for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    /// The set of groups to listen to changed.
    Resubscribe,
    /// The key of this group needs a manager, and I am one.
    Maintain(String),
    /// The journal of this group here waits for operations that never
    /// came: the relay is asked for them (`Outcome::gaps`).
    JournalGap(String),
    /// This device is to take a key of this group from a page of
    /// envelopes it has not got: the relay is asked for the page by its
    /// id (`Outcome::pages`, `GroupService::pages_wanted`).
    Pages(String),
    /// A key of this group is missing on this device: when the pages
    /// have had their time, the members are asked for it
    /// (`Outcome::keys`, `GroupService::request_keys`).
    Keys(String),
    /// The post-quantum key record of this account came and is not the
    /// one seen before: the groups they are in look at their mark again
    /// (`GroupService::groups_with`, `GroupService::pq_refresh`).
    PqKey(PubKey),
    /// Somebody came into a group or went out of it: the profiles and
    /// the key records of the members are followed as they now are
    /// (`Outcome::members`).
    Members,
    /// An accepted invitation to honour out of the gate of the ingress
    /// (`Outcome::admit`, `GroupService::admit_accepted`).
    Admit(String, PubKey),
    /// A key of this group waits here for the word of the relays about
    /// somebody it is to go to: the care of the key is called again on a
    /// timer that grows, and when the word came (`Outcome::waits`,
    /// `GroupService::serve_owed`).
    Words(String),
    Note(String),
}

pub type Signals = mpsc::UnboundedSender<Signal>;

/// Publishing, events and notifications become effects; the rest is
/// signalled to the host.
pub fn effects(outcome: Outcome, signals: &Signals) -> Vec<Effect> {
    let mut out: Vec<Effect> = Vec::new();
    out.extend(outcome.publish.into_iter().map(Effect::Send));
    out.extend(outcome.events.into_iter().map(Effect::Emit));
    out.extend(outcome.notify.into_iter().map(Effect::Notify));
    if outcome.resubscribe {
        let _ = signals.send(Signal::Resubscribe);
    }
    for g in outcome.maintain {
        let _ = signals.send(Signal::Maintain(g));
    }
    for g in outcome.gaps {
        let _ = signals.send(Signal::JournalGap(g));
    }
    for g in outcome.pages {
        let _ = signals.send(Signal::Pages(g));
    }
    for g in outcome.keys {
        let _ = signals.send(Signal::Keys(g));
    }
    if outcome.members {
        let _ = signals.send(Signal::Members);
    }
    for (g, who) in outcome.admit {
        let _ = signals.send(Signal::Admit(g, who));
    }
    for g in outcome.waits {
        let _ = signals.send(Signal::Words(g));
    }
    for n in outcome.notes {
        let _ = signals.send(Signal::Note(n));
    }
    out
}

/// `Inbound::Group` → log, keys, messages.
pub struct GroupHandler {
    service: GroupService,
    signals: Signals,
}

impl GroupHandler {
    pub fn new(service: GroupService, signals: Signals) -> Self {
        Self { service, signals }
    }
}

#[async_trait]
impl Handler<GroupInbound> for GroupHandler {
    async fn handle(&self, msg: GroupInbound, ctx: &Context) -> Result<Vec<Effect>> {
        let Some(keys) = self.service.signer() else { return Ok(vec![]) };
        // One group at a time: the log is rebuilt on every operation.
        let lock = self.service.lock_of(&msg.group_id).await;
        let _guard = lock.lock().await;
        let outcome = self.service.on_event(&keys, msg, ctx).await?;
        Ok(effects(outcome, &self.signals))
    }
}

/// `MetaInbound::PqKey` → `Signal::PqKey`, for a record that differs from
/// the one last seen of its author while the process lives (every copy a
/// relay brings comes here, and a copy changes nothing). It stands after
/// the handler that stores the record, so the key is in the cache when
/// the groups look.
pub struct GroupPqKeyHandler {
    signals: Signals,
    seen: std::sync::Mutex<HashMap<PubKey, [u8; 32]>>,
}

impl GroupPqKeyHandler {
    pub fn new(signals: Signals) -> Self {
        Self { signals, seen: std::sync::Mutex::default() }
    }
}

#[async_trait]
impl Handler<MetaInbound> for GroupPqKeyHandler {
    async fn handle(&self, msg: MetaInbound, _ctx: &Context) -> Result<Vec<Effect>> {
        let MetaInbound::PqKey { author, content, .. } = msg else { return Ok(vec![]) };
        let print: [u8; 32] = sha2::Sha256::digest(content.as_bytes()).into();
        let new = self.seen.lock().unwrap().insert(author.clone(), print) != Some(print);
        if new {
            let _ = self.signals.send(Signal::PqKey(author));
        }
        Ok(vec![])
    }
}

/// `Inbound::Dm` → the group protocol, or on to the chats.
pub struct GroupDmHandler {
    service: GroupService,
    signals: Signals,
    next: Arc<dyn Handler<DmInbound>>,
}

impl GroupDmHandler {
    pub fn new(service: GroupService, signals: Signals, next: Arc<dyn Handler<DmInbound>>) -> Self {
        Self { service, signals, next }
    }
}

#[async_trait]
impl Handler<DmInbound> for GroupDmHandler {
    async fn handle(&self, msg: DmInbound, ctx: &Context) -> Result<Vec<Effect>> {
        if let Some(keys) = self.service.signer() {
            if let Some(group_id) = crate::inbound::group_of_dm(&msg.content) {
                let lock = self.service.lock_of(&group_id).await;
                let _guard = lock.lock().await;
                if let Some(outcome) = self.service.on_dm(&keys, &msg, ctx).await? {
                    return Ok(effects(outcome, &self.signals));
                }
            }
        }
        self.next.handle(msg, ctx).await
    }
}
