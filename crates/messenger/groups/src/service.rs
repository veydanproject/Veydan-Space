// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Groups on a device: the log and the keys in storage, what the user
//! does, what goes out. Everything that arrives is in `inbound`.
//!
//! Like the DM service, this one never talks to relays: it returns what
//! has to be published and the events for the UI.

use crate::keys::{GroupKey, GroupLink, LinkSecret};
use crate::log::{KeyStatus, OpLog};
use crate::op::{GroupKind, KeyId, Op, OpBody, PostMode, Premod, Schedule};
use crate::roles::Role;
use crate::state::{Closed, GroupState, Rejection};
use crate::wire::{self, SecretEnvelope};
use messenger_contacts::ContactCard;
use messenger_core::traits::{Notice, UiEvent};
use messenger_core::{Clock, Envelope, Keyboard, MessengerError, Outbound, PubKey, RelayUrl, Result, Scope, SecretStore, TextFormat};
use messenger_dm::pushtags;
use messenger_dm::wrap::{wrap_as, Wake};
use messenger_dm::{DmPeer, DmService, MessageView};
use messenger_store::groups::{self as repo, GroupRow};
use messenger_store::messages::{self as msgs, NewMessage};
use messenger_store::{chats, servers, Store};
use nostr::key::Keys;
use nostr::prelude::Event;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Mutex;

pub const UI_EVENT_GROUP_UPDATED: &str = "group.updated";
pub const UI_EVENT_GROUP_INVITE: &str = "group.invite";
pub const UI_EVENT_GROUP_REQUEST: &str = "group.request";
/// A member is writing in the group: `{"group_id", "member": "<hex>",
/// "until": <secs>}` — shown as «… печатает» until `until`.
pub const UI_EVENT_GROUP_TYPING: &str = "group.typing";
/// A button under a message of mine was pressed in a group (platform-spec
/// §9.7): `{"group_id", "chat_id": "group:<id>", "id": "<my message>",
/// "from": "<hex of the presser>", "d", "created_at", "historical"}` — the
/// payload of `messenger_dm::UI_EVENT_DM_PRESS` with the group. For the
/// bot that wrote the message.
pub const UI_EVENT_GROUP_PRESS: &str = "group.press";

pub const MEMBERSHIP_JOINED: &str = "joined";
/// A public link was opened; the log is being fetched.
pub const MEMBERSHIP_JOINING: &str = "joining";
/// A private group was asked; waiting for a manager.
pub const MEMBERSHIP_REQUESTED: &str = "requested";
/// A manager said no.
pub const MEMBERSHIP_REJECTED: &str = "rejected";
/// The link I came by was replaced before I got in.
pub const MEMBERSHIP_STALE: &str = "stale_link";
pub const MEMBERSHIP_LEFT: &str = "left";
pub const MEMBERSHIP_REMOVED: &str = "removed";
pub const MEMBERSHIP_BANNED: &str = "banned";
pub const MEMBERSHIP_DISBANDED: &str = "disbanded";

/// The word of a refusal to act on a group the network closes
/// ([`GroupService::is_group_banned`]).
pub const ERR_GROUP_BANNED: &str = "group_banned";

/// The word of a refusal to join a group on a server this device does not
/// have (a link whose relay is no server of mine), as the runtime says it
/// of a peer address.
pub const ERR_SERVER_UNKNOWN: &str = servers::ERR_SERVER_UNKNOWN;

/// Members a private group can have: every key goes to each of them
/// inside one event, and an event has a size limit.
pub const MAX_PRIVATE_MEMBERS: usize = 300;

/// What an action or an arrival leads to.
#[derive(Debug, Default)]
pub struct Outcome {
    /// To publish, in order.
    pub publish: Vec<Outbound>,
    pub events: Vec<UiEvent>,
    /// Someone to tell the user about.
    pub notify: Vec<Notice>,
    /// The set of groups to listen to changed.
    pub resubscribe: bool,
    /// Groups whose key needs a manager (me): new key or delivery.
    pub maintain: Vec<String>,
    /// For the log of whoever runs the service.
    pub notes: Vec<String>,
    /// Groups whose journal here names operations that never came (a
    /// parent of an operation that waits for it): the runtime asks the
    /// relay for the journal again (`GroupService::journal_missing`).
    pub gaps: Vec<String>,
}

impl Outcome {
    pub(crate) fn merge(&mut self, mut other: Outcome) {
        self.publish.append(&mut other.publish);
        self.events.append(&mut other.events);
        self.notify.append(&mut other.notify);
        self.resubscribe |= other.resubscribe;
        self.notes.append(&mut other.notes);
        for g in other.maintain {
            if !self.maintain.contains(&g) {
                self.maintain.push(g);
            }
        }
        for g in other.gaps {
            if !self.gaps.contains(&g) {
                self.gaps.push(g);
            }
        }
    }
}

/// What `GroupService::journal_heal` found.
#[derive(Debug, Default)]
pub struct JournalHeal {
    /// The operations of my journal as stored: what the device saw, kept
    /// beside the latch so that a journal grown since is looked at again.
    pub ops: usize,
    /// How many of them no event of `KIND_GROUP_JOURNAL` stored here carries.
    pub missing: usize,
    /// The journal anew (`journal_events`) when any is missing.
    pub publish: Vec<Outbound>,
}

/// A request to join that waits for a manager.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequestView {
    pub requester: String,
    /// The requester's key as people read and copy it (bech32): a stranger
    /// may have no profile that would carry it.
    pub npub: String,
    /// What the requester wrote to the managers: a stranger's text, already
    /// normalized. Empty when they wrote nothing.
    pub note: String,
    /// The date on the request, by the requester's clock.
    pub created_at: i64,
    /// When this device took the request in (or its latest words), by my
    /// clock: the date above is only the requester's claim.
    pub received_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberView {
    pub pubkey: String,
    pub role: String,
    /// Muted now: a mute with an end that has passed does not count.
    pub muted: bool,
    /// When the mute lifts by itself; none for one that stays, or none.
    pub muted_until: Option<i64>,
    /// Their messages are never held for moderation.
    pub trusted: bool,
    pub joined_at: i64,
    pub is_me: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupView {
    pub id: String,
    pub chat_id: String,
    /// `public` | `private`
    pub kind: String,
    pub name: String,
    pub about: String,
    pub picture: String,
    pub relay: String,
    /// The private server the group lives on (internal/messenger-wire.md,
    /// «Группы на сервере»): that of its relay. Absent for the home set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    pub owner: String,
    pub membership: String,
    pub my_role: Option<String>,
    /// Muted now (a mute with an end that has passed does not count).
    pub muted: bool,
    /// When my mute lifts by itself.
    pub muted_until: Option<i64>,
    /// May I write now: a member, not muted, and the group open to me.
    pub can_post: bool,
    /// Who may post: `all` | `managers` (moderators and above).
    pub post_mode: String,
    /// When members may post; none for always.
    pub schedule: Option<Schedule>,
    /// The schedule names a zone this build does not know: it is read
    /// in UTC until the app is updated.
    pub schedule_tz_unknown: bool,
    /// Whose messages wait for a moderator: `off` | `newcomers` | `all`.
    pub premod: String,
    /// The schedule closes the group for me right now: when it opens.
    /// None when it does not (`post_mode` says when only managers write).
    pub closed_until: Option<i64>,
    /// Something of the group is newer than this build reads and waits
    /// for an update of the app.
    pub needs_update: bool,
    /// Messages that wait for a moderator, as I see them: for a moderator
    /// or above; 0 for anyone else.
    pub queue: u32,
    pub history_for_new: bool,
    pub members: Vec<MemberView>,
    pub banned: Vec<String>,
    /// Requests waiting for a manager (managers only).
    pub requests: Vec<JoinRequestView>,
    /// What I wrote to the managers with my request, while it waits (empty
    /// otherwise).
    pub request_note: String,
    /// Link or QR content, for those who may share it.
    pub link: Option<String>,
    /// Events that wait for a key this device does not have yet.
    pub undecrypted: i64,
    /// The key messages are sealed with now (members only).
    pub key: Option<KeyView>,
}

/// What a member may know about the current key: never the key itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyView {
    /// Short fingerprint: the first bytes of a hash of the key.
    pub id: String,
    /// 1 for the key the group was created with, then one more per change.
    pub version: u32,
    pub cipher: String,
    /// `random` (private: handed to each member) | `link` (public: derived from the link).
    pub source: String,
    pub link_epoch: u32,
    /// The operation that brought it, by its author's clock.
    pub since: i64,
    pub by: String,
    /// `create` | `rotate_key` | `rotate_link` | `remove` | `ban` | `admit`
    pub reason: String,
    /// This device holds it.
    pub held: bool,
    /// `good` | `rotate` (a former member knows it) | `deliver` (someone still waits for it)
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteView {
    pub invite_id: String,
    pub group_id: String,
    pub name: String,
    pub about: String,
    pub picture: String,
    pub members: u32,
    /// Who invited (incoming) or who was invited (outgoing).
    pub peer: String,
    pub direction: String,
    pub status: String,
    pub created_at: i64,
    pub expires_at: i64,
    /// Incoming: the inviter was a manager by the log of this device, or
    /// my contact (`InviteStanding::Vouched`); otherwise it is their word
    /// alone. Outgoing: always.
    pub vouched: bool,
    /// The relay of the group, as the invitation names it.
    #[serde(default)]
    pub relay: String,
    /// The relay is a server of mine (of the home set or a private one).
    /// When not, an accept is `server_unknown` and the invitation waits
    /// until the server is added.
    #[serde(default)]
    pub server_known: bool,
}

/// Where the `call.*` notes of a group go (the core of group calls,
/// `messenger-calls`): a member wrote it, as the log here knows, and it
/// is no message of the chat. A note of a muted member counts: muting
/// is of words, not of calls.
#[async_trait::async_trait]
pub trait GroupCallSink: Send + Sync {
    async fn on_group_call(&self, group_id: &str, author: &PubKey, envelope: &Envelope, created_at: i64, historical: bool);

    /// The members of `group_id` changed (somebody was removed, left,
    /// came in, or I am out of it): the core of calls looks at who is in
    /// its room again. Said after the change is in the log here.
    async fn on_members_changed(&self, _group_id: &str) {}
}

#[derive(Clone)]
pub struct GroupService {
    pub(crate) store: Store,
    pub(crate) secrets: Arc<dyn SecretStore>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) dm: DmService,
    pub(crate) logs: Arc<Mutex<HashMap<String, OpLog>>>,
    /// Operations that already have their line in the chat.
    pub(crate) lined: Arc<Mutex<HashMap<String, std::collections::HashSet<String>>>>,
    /// The journal (its length, the version of its state) the marks of
    /// moderation of each group were last read against (`marks_follow_log`).
    pub(crate) marks_seen: Arc<Mutex<HashMap<String, (u64, u64)>>>,
    signer: Arc<std::sync::Mutex<Option<Keys>>>,
    locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    call_sink: Arc<std::sync::Mutex<Option<Arc<dyn GroupCallSink>>>>,
}

/// The log of a group as this device keeps it, or none. An operation
/// stored here that this build cannot read (`keep_op_ahead`) is passed
/// by before it is parsed: one of a known shape under a newer version
/// would parse, be rejected by the state and stand in the log as a hole
/// its children apply over; left out, what names it as a parent waits in
/// the log for it, as on the path of the bucket.
pub(crate) async fn load_log(store: &Store, group_id: &str) -> Result<Option<OpLog>> {
    let mut ops = Vec::new();
    for json in repo::ops(store, group_id).await? {
        let Ok(signed) = serde_json::from_str::<serde_json::Value>(&json) else { continue };
        if wire::is_ahead(&signed) {
            continue;
        }
        let Ok(event) = serde_json::from_value::<Event>(signed) else { continue };
        let Ok(op) = serde_json::from_str::<Op>(&event.content) else { continue };
        ops.push(op);
    }
    Ok(OpLog::from_ops(ops).ok())
}

/// How many stored operations of the group this build cannot read: of a
/// version newer than it, within the window it waits for
/// (`wire::is_ahead`), kept for after an update. One stored that the
/// build neither reads nor waits for does not count: nothing would ever
/// clear the flag it kept up.
pub(crate) async fn ops_ahead(store: &Store, group_id: &str) -> Result<usize> {
    let mut n = 0;
    for json in repo::ops(store, group_id).await? {
        let Ok(signed) = serde_json::from_str::<serde_json::Value>(&json) else { continue };
        if wire::is_ahead(&signed) {
            n += 1;
        }
    }
    Ok(n)
}

/// The code of a refusal to post (`GroupState::can_post_at`), as the
/// commands say it: `group_not_member`, `group_muted`,
/// `group_muted_until` (a mute with an end), `group_closed` (only
/// moderators and above write now, or the hours of the schedule).
pub fn closed_code(closed: &Closed) -> &'static str {
    match closed {
        Closed::NotMember | Closed::Banned => "group_not_member",
        Closed::Muted { until: None } => "group_muted",
        Closed::Muted { until: Some(_) } => "group_muted_until",
        Closed::ManagersOnly | Closed::Schedule { .. } => "group_closed",
    }
}

pub(crate) fn refused(closed: Closed) -> MessengerError {
    MessengerError::Invalid(closed_code(&closed).into())
}

/// How far an invitation to a group is vouched for: one rule for the app
/// (`GroupService::on_invite`) and for the push of a phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InviteStanding {
    /// Not taken: I am in the group already, or the log I hold has the
    /// inviter banned.
    Drop,
    /// A manager by the log I hold, or my approved contact: kept and told of.
    Vouched,
    /// The inviter's word alone (a group I never was in, or one whose log
    /// stopped when I left, so a manager made later is not in it): kept to
    /// be answered, not told of, and few of them.
    Unvouched,
}

/// The rule of [`InviteStanding`], from what this device holds of the group.
pub fn invite_standing(row: Option<&GroupRow>, log: Option<&OpLog>, inviter: &PubKey, contact: bool) -> InviteStanding {
    if row.is_some_and(|g| g.membership == MEMBERSHIP_JOINED) {
        return InviteStanding::Drop;
    }
    if let Some(s) = log.map(OpLog::state) {
        if s.is_banned(inviter) {
            return InviteStanding::Drop;
        }
        if s.role_of(inviter).is_some_and(Role::is_manager) {
            return InviteStanding::Vouched;
        }
    }
    if contact {
        InviteStanding::Vouched
    } else {
        InviteStanding::Unvouched
    }
}

/// Whether a stored invitation was vouched for (`invite_payload`). A row
/// written before the mark existed counts as vouched: nothing tells whose
/// it was, and strangers coming now must not push out what a contact or a
/// manager sent then.
pub(crate) fn vouched_of(row: &repo::InviteRow) -> bool {
    serde_json::from_str::<serde_json::Value>(&row.payload_json)
        .ok()
        .and_then(|v| v.get("vouched").map(|m| m.as_bool().unwrap_or(false)))
        .unwrap_or(true)
}

/// [`invite_standing`] read from the store (the push handler, which has no
/// service).
pub async fn invite_standing_in(store: &Store, group_id: &str, inviter: &PubKey, contact: bool) -> Result<InviteStanding> {
    let row = repo::get(store, group_id).await?;
    let log = load_log(store, group_id).await?;
    Ok(invite_standing(row.as_ref(), log.as_ref(), inviter, contact))
}

/// The note kept in the payload of a request row; empty when there is none
/// or the payload is not what this build wrote.
pub(crate) fn note_of(payload_json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(payload_json)
        .ok()
        .and_then(|v| v.get("note").and_then(|n| n.as_str().map(str::to_string)))
        .unwrap_or_default()
}

pub(crate) fn key_ref(group_id: &str, key_id: &KeyId) -> String {
    format!("group.{group_id}.key.{}", key_id.0)
}

pub(crate) fn link_ref(group_id: &str, epoch: u32) -> String {
    format!("group.{group_id}.link.{epoch}")
}

/// The name in the secret store of an owed entry (`repo::SECRETS_OWED`): a
/// key by its id, a link secret as `link.<epoch>`.
fn owed_ref(group_id: &str, entry: &str) -> String {
    match entry.strip_prefix(repo::OWED_LINK_PREFIX) {
        Some(epoch) => format!("group.{group_id}.link.{epoch}"),
        None => key_ref(group_id, &KeyId(entry.to_string())),
    }
}

pub(crate) fn me_of(keys: &Keys) -> PubKey {
    PubKey::parse(&keys.public_key().to_hex()).expect("valid pubkey")
}

pub(crate) fn rejection(r: Rejection) -> MessengerError {
    let code = serde_json::to_value(&r).ok().and_then(|v| v.get("reason").and_then(|x| x.as_str()).map(String::from));
    MessengerError::Invalid(format!("group_{}", code.unwrap_or_else(|| "rejected".into())))
}

/// An operation that changes who is in the group: the core of calls is
/// told of it ([`GroupCallSink::on_members_changed`]).
pub(crate) fn changes_members(body: &OpBody) -> bool {
    matches!(
        body,
        OpBody::Admit { .. } | OpBody::Join | OpBody::Leave | OpBody::Remove { .. } | OpBody::Ban { .. } | OpBody::Unban { .. } | OpBody::Disband
    )
}

fn new_group_id() -> Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| MessengerError::Crypto(e.to_string()))?;
    Ok(hex::encode(b))
}

impl GroupService {
    pub fn new(store: Store, secrets: Arc<dyn SecretStore>, clock: Arc<dyn Clock>, dm: DmService) -> Self {
        Self {
            store,
            secrets,
            clock,
            dm,
            logs: Arc::default(),
            lined: Arc::default(),
            marks_seen: Arc::default(),
            signer: Arc::default(),
            locks: Arc::default(),
            call_sink: Arc::default(),
        }
    }

    /// Keys of the running session: handlers act with them.
    pub fn set_signer(&self, keys: Option<Keys>) {
        *self.signer.lock().unwrap() = keys;
    }

    pub fn signer(&self) -> Option<Keys> {
        self.signer.lock().unwrap().clone()
    }

    /// Where the `call.*` notes of the groups go; without one they are
    /// dropped (a build without calls).
    pub fn set_call_sink(&self, sink: Option<Arc<dyn GroupCallSink>>) {
        *self.call_sink.lock().unwrap() = sink;
    }

    pub(crate) fn call_sink(&self) -> Option<Arc<dyn GroupCallSink>> {
        self.call_sink.lock().unwrap().clone()
    }

    /// The members of `group_id` as the log here has them, me among
    /// them; an error when the group is unknown or I am not in it. For
    /// the core of group calls (who may be in a room).
    pub async fn members_of(&self, group_id: &str, me: &PubKey) -> Result<Vec<PubKey>> {
        let row = repo::get(&self.store, group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        let log = self.need_log(group_id).await?;
        let s = log.state();
        if row.membership != MEMBERSHIP_JOINED || !s.is_member(me) {
            return Err(MessengerError::Invalid("group_not_member".into()));
        }
        Ok(s.members.keys().filter_map(|k| PubKey::parse(k)).collect())
    }

    /// The call node pinned to the group in its settings
    /// (`EditSettings::call_node`, `address:port#id`) with its access key,
    /// or `None` when there is none. For the core of group calls.
    pub async fn call_node_of(&self, group_id: &str) -> Result<Option<(String, Option<String>)>> {
        let log = self.need_log(group_id).await?;
        let s = log.state();
        if s.call_node.is_empty() {
            return Ok(None);
        }
        let key = Some(s.call_node_key.clone()).filter(|k| !k.is_empty());
        Ok(Some((s.call_node.clone(), key)))
    }

    /// A `call.*` note of mine to the group (the signalling of a group
    /// call): signed by me like a message, sealed quietly with the group
    /// key, kept nowhere here. A muted member may still say it.
    pub async fn prepare_call_note(&self, keys: &Keys, group_id: &str, envelope: &Envelope) -> Result<Outbound> {
        if !envelope.is_call() {
            return Err(MessengerError::Invalid("not a word of a call".into()));
        }
        self.refuse_banned(group_id).await?;
        let me = me_of(keys);
        let row = repo::get(&self.store, group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        let log = self.need_log(group_id).await?;
        let s = log.state();
        if row.membership != MEMBERSHIP_JOINED || s.member(&me).is_none() {
            return Err(MessengerError::Invalid("group_not_member".into()));
        }
        let key = self.sealing_key(group_id, &log).await?;
        let signed = wire::sign_message(keys, group_id, &envelope.encode(), self.now(), None)?;
        let grace = self.grace_key(group_id, s).await?;
        let sealed = wire::seal_note(group_id, &key, grace.as_ref(), &signed, keys)?;
        Ok(Self::scoped(group_id, sealed))
    }

    /// Whoever changes a group holds its lock: what the user does and what
    /// arrives do not interleave.
    pub async fn lock_of(&self, group_id: &str) -> Arc<Mutex<()>> {
        self.locks.lock().await.entry(group_id.to_string()).or_default().clone()
    }

    pub(crate) fn now(&self) -> i64 {
        self.clock.now().secs()
    }

    /// Whether the network closes the group (`banned_groups` of the
    /// manifest, kept by the runtime in `msg_banned_groups`): a confirmed
    /// case of harm to a child, decided by a person. Nothing of such a
    /// group is taken in and nothing goes to it, by anybody's hand, for as
    /// long as the manifest names it; what this device holds of it stays,
    /// and reads as closed. The one question every gate of this crate, the
    /// ingress and the push handler ask.
    pub async fn is_group_banned(&self, group_id: &str) -> Result<bool> {
        messenger_store::banned::group_contains(&self.store, group_id).await
    }

    /// `group_banned` when the network closes the group: before anything
    /// is signed, sealed or stored for it.
    pub(crate) async fn refuse_banned(&self, group_id: &str) -> Result<()> {
        if self.is_group_banned(group_id).await? {
            return Err(MessengerError::Invalid(ERR_GROUP_BANNED.into()));
        }
        Ok(())
    }

    /// The owner and the admins of a group as the journal here has them,
    /// the owner first, then the admins in the order of their keys; `None`
    /// when no journal of the group is here. For a report on the group:
    /// whom its measures may reach.
    pub async fn leaders(&self, group_id: &str) -> Result<Option<(PubKey, Vec<PubKey>)>> {
        let Some(log) = self.log(group_id).await? else { return Ok(None) };
        let s = log.state();
        let mut leaders = vec![s.owner.clone()];
        leaders.extend(s.managers().into_iter().filter(|p| p != &s.owner));
        Ok(Some((s.owner.clone(), leaders)))
    }

    // ─── Storage: keys, secrets, log ────────────────────────────────────────

    pub(crate) async fn key(&self, group_id: &str, key_id: &KeyId) -> Result<Option<GroupKey>> {
        match self.secrets.get(&key_ref(group_id, key_id)).await? {
            Some(bytes) => Ok(Some(GroupKey::from_bytes(&bytes)?)),
            None => Ok(None),
        }
    }

    /// The signed inner message of a sealed event of this group (`outer`,
    /// the event as a relay holds it, kept in `msg_events_raw`), opened with
    /// the key its `k` names: what a report hands over as it is, the
    /// author's signature on it (messenger-evidence `group_proof`). Neither
    /// is checked here; the proof checks the signature, and the server
    /// again. `None` when the event is no message of this group, or its key
    /// is no longer on this device.
    pub async fn inner_message(&self, group_id: &str, outer: &serde_json::Value) -> Result<Option<serde_json::Value>> {
        let tag = |name: &str| -> Option<String> {
            outer["tags"].as_array()?.iter().find_map(|t| {
                let t = t.as_array()?;
                (t.first()?.as_str()? == name).then(|| t.get(1)?.as_str().map(String::from))?
            })
        };
        if outer["kind"].as_u64() != Some(u64::from(wire::KIND_GROUP_EVENT)) || tag("h").as_deref() != Some(group_id) {
            return Ok(None);
        }
        let (Some(key_id), Some(content)) = (tag("k"), outer["content"].as_str()) else { return Ok(None) };
        let Some(key) = self.key(group_id, &KeyId(key_id)).await? else { return Ok(None) };
        let Ok(plain) = key.open(content) else { return Ok(None) };
        let Ok(payload) = serde_json::from_slice::<wire::Payload>(&plain) else { return Ok(None) };
        Ok((payload.t == "msg" && !payload.event.is_null()).then_some(payload.event))
    }

    /// Store a key; `true` when it is new on this device.
    pub(crate) async fn keep_key(&self, group_id: &str, key: &GroupKey) -> Result<bool> {
        let new = self.store_key(group_id, key).await?;
        if new {
            self.trim_keys(group_id, Some(&key.id())).await?;
        }
        Ok(new)
    }

    /// `keep_key` without the trim: for keys that come before the log
    /// they belong to (the first pass of a welcome), which is trimmed
    /// once the log is there (`trim_keys`).
    pub(crate) async fn store_key(&self, group_id: &str, key: &GroupKey) -> Result<bool> {
        let id = key.id();
        if self.key(group_id, &id).await?.is_some() {
            repo::add_key(&self.store, group_id, &id.0).await?;
            return Ok(false);
        }
        self.secrets.put(&key_ref(group_id, &id), key.as_bytes()).await?;
        repo::add_key(&self.store, group_id, &id.0).await?;
        Ok(true)
    }

    /// A group keeps at most `MAX_KEYS` keys. Past that, the oldest go
    /// that the log does not name (`state.keys`): a key anyone with the
    /// current one may hand around (`chain`, `group.keys`, a welcome)
    /// opens events, and what is in them is signed, so it gives nothing,
    /// but it would lie in the store and go on in every welcome. A key the
    /// log names stays, and so does the one just kept: its operation may
    /// not have come yet (a key delivered to a newcomer before the log).
    pub(crate) async fn trim_keys(&self, group_id: &str, kept: Option<&KeyId>) -> Result<()> {
        let ids = repo::key_ids(&self.store, group_id).await?;
        let mut over = ids.len().saturating_sub(crate::inbound::MAX_KEYS);
        if over == 0 {
            return Ok(());
        }
        let named: std::collections::BTreeSet<String> =
            self.log(group_id).await?.map(|l| l.state().keys.iter().map(|k| k.0.clone()).collect()).unwrap_or_default();
        for id in ids {
            if over == 0 {
                break;
            }
            if kept.is_some_and(|k| k.0 == id) || named.contains(&id) {
                continue;
            }
            self.secrets.delete(&key_ref(group_id, &KeyId(id.clone()))).await?;
            repo::remove_key(&self.store, group_id, &id).await?;
            over -= 1;
        }
        Ok(())
    }

    pub(crate) async fn all_keys(&self, group_id: &str) -> Result<Vec<GroupKey>> {
        let mut out = Vec::new();
        for id in repo::key_ids(&self.store, group_id).await? {
            if let Some(k) = self.key(group_id, &KeyId(id)).await? {
                out.push(k);
            }
        }
        Ok(out)
    }

    /// Every key of every group this device is in, for a copy kept where
    /// a process without the vault can read it (the push handler).
    pub async fn export_keys(&self) -> Result<Vec<(String, GroupKey)>> {
        let mut out = Vec::new();
        for row in repo::list(&self.store).await? {
            if row.membership != MEMBERSHIP_JOINED {
                continue;
            }
            for key in self.all_keys(&row.id).await? {
                out.push((row.id.clone(), key));
            }
        }
        Ok(out)
    }

    /// What `export_keys` would give, without the secrets: a fingerprint
    /// that changes when a key is added or a group joined or left.
    pub async fn keys_fingerprint(&self) -> Result<String> {
        let mut ids = Vec::new();
        for row in repo::list(&self.store).await? {
            if row.membership != MEMBERSHIP_JOINED {
                continue;
            }
            for id in repo::key_ids(&self.store, &row.id).await? {
                ids.push(format!("{}:{}", row.id, id));
            }
        }
        ids.sort();
        Ok(ids.join(","))
    }

    /// The key something of mine is sealed with now: the current one, and
    /// never while the log says someone who is no longer a member knows it
    /// (`KeyStatus::Rotate`). Nothing new goes out under such a key; a
    /// manager brings a new one first ([`Self::renew_stale_key`]), the
    /// others wait for it (`group_key_stale`).
    pub(crate) async fn sealing_key(&self, group_id: &str, log: &OpLog) -> Result<GroupKey> {
        if *log.key_status() == KeyStatus::Rotate {
            return Err(MessengerError::Invalid("group_key_stale".into()));
        }
        match &log.state().current_key {
            Some(id) => self.key(group_id, id).await?,
            None => None,
        }
        .ok_or_else(|| MessengerError::Invalid("group_no_key".into()))
    }

    /// The key replaced not long ago, if this device holds it. For a while
    /// both keys make the group's mark, in what is sent and in what the
    /// push server is told to take (`messenger_dm::pushtags`).
    pub(crate) async fn grace_key(&self, group_id: &str, state: &GroupState) -> Result<Option<GroupKey>> {
        match &state.replaced_key {
            Some(replaced) if self.now().saturating_sub(replaced.at) < pushtags::GROUP_GRACE_SECS => {
                self.key(group_id, &replaced.key).await
            }
            _ => Ok(None),
        }
    }

    /// What this device's push server is given to tell the events of those
    /// in the group from the events of strangers: the keys of the marks,
    /// the current one first. None of them opens anything. Empty while
    /// this device waits for the group's key: the phone could not open
    /// what comes either.
    pub async fn push_keys(&self, group_id: &str) -> Result<Vec<String>> {
        let log = self.need_log(group_id).await?;
        let state = log.state();
        let mut out = Vec::new();
        if let Some(id) = &state.current_key {
            if let Some(key) = self.key(group_id, id).await? {
                out.push(pushtags::group_push_key(key.as_bytes()));
            }
        }
        if let Some(key) = self.grace_key(group_id, state).await? {
            out.push(pushtags::group_push_key(key.as_bytes()));
        }
        Ok(out)
    }

    pub(crate) async fn link_secret(&self, group_id: &str, epoch: u32) -> Result<Option<LinkSecret>> {
        match self.secrets.get(&link_ref(group_id, epoch)).await? {
            Some(bytes) => Ok(Some(LinkSecret::from_bytes(&bytes)?)),
            None => Ok(None),
        }
    }

    /// The link secrets of every epoch up to `epoch` leave the secret
    /// store: a group I am out of, or forget, is joined by its link no more
    /// from here, nor is its link published in my archive.
    pub(crate) async fn forget_links(&self, group_id: &str, epoch: i64) {
        for (_, entry) in repo::owed_links(group_id, epoch) {
            let _ = self.secrets.delete(&owed_ref(group_id, &entry)).await;
        }
    }

    pub(crate) async fn keep_link_secret(&self, group_id: &str, epoch: u32, secret: &LinkSecret) -> Result<()> {
        self.secrets.put(&link_ref(group_id, epoch), secret.as_bytes()).await?;
        self.keep_key(group_id, &secret.group_key(group_id, epoch)).await?;
        Ok(())
    }

    /// The log of a group, rebuilt from storage when not in memory.
    /// `None` until the first operation of the group is here.
    pub(crate) async fn log(&self, group_id: &str) -> Result<Option<OpLog>> {
        if let Some(l) = self.logs.lock().await.get(group_id) {
            return Ok(Some(l.clone()));
        }
        let Some(log) = load_log(&self.store, group_id).await? else { return Ok(None) };
        self.logs.lock().await.insert(group_id.to_string(), log.clone());
        Ok(Some(log))
    }

    pub(crate) async fn need_log(&self, group_id: &str) -> Result<OpLog> {
        self.log(group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))
    }

    pub(crate) async fn forget_log(&self, group_id: &str) {
        self.logs.lock().await.remove(group_id);
    }

    /// Store a verified signed operation; `true` when it is new.
    pub(crate) async fn keep_op(&self, op: &Op, signed: &serde_json::Value) -> Result<bool> {
        let new = repo::insert_op(&self.store, &op.group_id, &op.id().0, &signed.to_string()).await?;
        if new {
            self.forget_log(&op.group_id).await;
        }
        Ok(new)
    }

    /// Store a signed operation this build cannot read (of a version
    /// newer than it, its signature checked): its id is the hash of its
    /// canonical form, which the content is (`wire::verify_op`). The log
    /// takes it after an update; welcomes pass it on meanwhile.
    pub(crate) async fn keep_op_ahead(&self, group_id: &str, signed: &serde_json::Value) -> Result<bool> {
        let Some(content) = signed.get("content").and_then(|c| c.as_str()) else { return Ok(false) };
        let id = hex::encode(sha2::Sha256::digest(content.as_bytes()));
        repo::insert_op(&self.store, group_id, &id, &signed.to_string()).await
    }

    /// Signed operations of a group, for a welcome.
    pub(crate) async fn signed_ops(&self, group_id: &str) -> Result<Vec<serde_json::Value>> {
        Ok(repo::ops(&self.store, group_id).await?.iter().filter_map(|j| serde_json::from_str(j).ok()).collect())
    }

    /// Bring the cached row in line with the log.
    pub(crate) async fn refresh_row(&self, group_id: &str, me: &PubKey, membership: Option<&str>) -> Result<Option<GroupRow>> {
        let Some(mut row) = repo::get(&self.store, group_id).await? else { return Ok(None) };
        let was_in = matches!(row.membership.as_str(), MEMBERSHIP_JOINED | MEMBERSHIP_JOINING);
        if let Some(log) = self.log(group_id).await? {
            let s = log.state();
            row.kind = if s.kind == GroupKind::Public { "public".into() } else { "private".into() };
            row.name = s.name.clone();
            // The log takes an `about` with controls and bidi marks in it (older
            // clients wrote such), so it is cleaned for the row, never in `apply`.
            row.about = messenger_richtext::normalize(&s.about);
            row.picture = s.picture.clone();
            row.owner = s.owner.as_hex().to_string();
            row.members = s.members.len() as i64;
            row.link_epoch = s.link_epoch as i64;
            row.my_role = s.role_of(me).map(|r| r.as_str().to_string());
            if row.membership == MEMBERSHIP_JOINED || row.membership == MEMBERSHIP_JOINING {
                if s.disbanded {
                    row.membership = MEMBERSHIP_DISBANDED.into();
                } else if row.membership == MEMBERSHIP_JOINED && s.is_banned(me) {
                    // Joining, what I know may be older than the ban's
                    // lifting: `maintain` decides once the history is here.
                    row.membership = MEMBERSHIP_BANNED.into();
                } else if row.membership == MEMBERSHIP_JOINED && !s.is_member(me) {
                    row.membership = MEMBERSHIP_REMOVED.into();
                }
            }
        }
        if let Some(m) = membership {
            row.membership = m.to_string();
        }
        repo::upsert(&self.store, &row).await?;
        if was_in && !matches!(row.membership.as_str(), MEMBERSHIP_JOINED | MEMBERSHIP_JOINING) {
            // Left, removed, banned, disbanded: the link is not mine to hold.
            self.forget_links(group_id, row.link_epoch).await;
        }
        Ok(Some(row))
    }

    pub(crate) fn updated(group_id: &str) -> UiEvent {
        UiEvent {
            name: UI_EVENT_GROUP_UPDATED.into(),
            payload: serde_json::json!({ "group_id": group_id, "chat_id": repo::group_chat_id(group_id) }),
        }
    }

    // ─── Views ──────────────────────────────────────────────────────────────

    pub async fn list(&self, me: &PubKey) -> Result<Vec<GroupView>> {
        let mut out = Vec::new();
        for row in repo::list(&self.store).await? {
            out.push(self.view_of(row, me).await?);
        }
        Ok(out)
    }

    pub async fn get(&self, group_id: &str, me: &PubKey) -> Result<Option<GroupView>> {
        match repo::get(&self.store, group_id).await? {
            Some(row) => Ok(Some(self.view_of(row, me).await?)),
            None => Ok(None),
        }
    }

    async fn view_of(&self, row: GroupRow, me: &PubKey) -> Result<GroupView> {
        let log = self.log(&row.id).await?;
        let state: Option<&GroupState> = log.as_ref().map(|l| l.state());
        let joined = row.membership == MEMBERSHIP_JOINED;
        let now = self.now();
        let my_role = state.and_then(|s| s.role_of(me));
        let manager = joined && my_role.is_some_and(Role::is_manager);
        let members = state
            .map(|s| {
                let mut list: Vec<MemberView> = s
                    .members
                    .iter()
                    .map(|(k, m)| MemberView {
                        pubkey: k.clone(),
                        role: m.role.as_str().into(),
                        muted: m.muted_at(now),
                        muted_until: m.muted_until.filter(|_| m.muted_at(now)),
                        trusted: m.trusted,
                        joined_at: m.joined_at,
                        is_me: k == me.as_hex(),
                    })
                    .collect();
                list.sort_by(|a, b| {
                    let rank = |v: &MemberView| Role::parse(&v.role).map(|r| r.rank()).unwrap_or(0);
                    rank(b).cmp(&rank(a)).then(a.joined_at.cmp(&b.joined_at)).then(a.pubkey.cmp(&b.pubkey))
                });
                list
            })
            .unwrap_or_default();
        let requests = if manager {
            // One that the log has answered already (another manager let
            // them in or banned them) is no question any more.
            let open = |r: &repo::RequestRow| state.is_some_and(|s| PubKey::parse(&r.requester).is_some_and(|p| !s.is_member(&p) && !s.is_banned(&p)));
            repo::requests(&self.store, &row.id, "in", "pending").await?
                .into_iter()
                .filter(|r| open(r))
                .map(|r| JoinRequestView {
                    npub: PubKey::parse(&r.requester).and_then(|p| messenger_links::contact::npub_of(&p)).unwrap_or_else(|| r.requester.clone()),
                    note: messenger_richtext::normalize(&note_of(&r.payload_json)),
                    requester: r.requester,
                    created_at: r.created_at,
                    received_at: r.updated_at,
                })
                .collect()
        } else {
            vec![]
        };
        let request_note = if row.membership == MEMBERSHIP_REQUESTED {
            match repo::request(&self.store, &row.id, me.as_hex(), "out").await? {
                Some(r) if r.status == "pending" => note_of(&r.payload_json),
                _ => String::new(),
            }
        } else {
            String::new()
        };
        let link = match (state, joined) {
            (Some(s), true) => match log.as_ref().and_then(|l| l.ordered().next()).map(|c| c.author.clone()) {
                Some(creator) => self.link_for(&row, s, &creator, manager).await?,
                None => None,
            },
            _ => None,
        };
        let key = match (log.as_ref(), joined) {
            (Some(l), true) => self.key_view(l).await?,
            _ => None,
        };
        let posting = state.map_or(Err(Closed::NotMember), |s| s.can_post_at(me, now));
        // A group the network closes takes nothing from anybody; its chat
        // says so by `ChatView::banned`.
        // A group of a private server removed on purpose names no server
        // and takes nothing (`servers::group_closed`).
        let (server_id, closed_here) = match self.server_of_relay(&row.relay_url).await {
            Ok(server) => (server, false),
            Err(e) if servers::is_unknown(&e) => (None, true),
            Err(e) => return Err(e),
        };
        let shut_here = self.is_group_banned(&row.id).await? || closed_here;
        Ok(GroupView {
            server_id,
            chat_id: repo::group_chat_id(&row.id),
            kind: row.kind.clone(),
            name: row.name.clone(),
            about: messenger_richtext::normalize(&row.about),
            picture: row.picture.clone(),
            relay: row.relay_url.clone(),
            owner: row.owner.clone(),
            membership: row.membership.clone(),
            my_role: my_role.map(|r| r.as_str().into()),
            muted: state.and_then(|s| s.member(me)).is_some_and(|m| m.muted_at(now)),
            muted_until: state.and_then(|s| s.member(me)).filter(|m| m.muted_at(now)).and_then(|m| m.muted_until),
            can_post: joined && posting.is_ok() && !shut_here,
            post_mode: match state.map(|s| s.post_mode).unwrap_or_default() {
                PostMode::All => "all".into(),
                PostMode::Managers => "managers".into(),
            },
            schedule: state.and_then(|s| s.schedule.clone()),
            schedule_tz_unknown: state.is_some_and(GroupState::schedule_tz_unknown),
            premod: match state.map(|s| s.premod).unwrap_or_default() {
                Premod::Off => "off".into(),
                Premod::Newcomers => "newcomers".into(),
                Premod::All => "all".into(),
            },
            closed_until: match posting {
                Err(Closed::Schedule { opens_at }) => Some(opens_at),
                _ => None,
            },
            needs_update: row.needs_update,
            queue: if joined && my_role.is_some_and(|r| r >= Role::Moderator) {
                msgs::count_pending(&self.store, &repo::group_chat_id(&row.id)).await? as u32
            } else {
                0
            },
            history_for_new: state.is_some_and(|s| s.history_for_new),
            members,
            banned: if manager { state.map(|s| s.banned.iter().cloned().collect()).unwrap_or_default() } else { vec![] },
            requests,
            request_note,
            link,
            // What was said before I came is not mine to read when the
            // group keeps its history closed: that is not a missing key.
            undecrypted: repo::count_pending(&self.store, &row.id, state.and_then(|s| s.member(me)).map(|m| m.joined_at).unwrap_or(0)).await?,
            key,
            id: row.id,
        })
    }

    async fn key_view(&self, log: &OpLog) -> Result<Option<KeyView>> {
        let s = log.state();
        let Some(current) = s.current_key.clone() else { return Ok(None) };
        // The last applied operation that brought it: a key may come back
        // only by an operation that carries it again.
        let Some(op) = log
            .ordered()
            .filter(|o| o.key.as_ref() == Some(&current) && !matches!(o.body, OpBody::Leave) && log.rejection(&o.id()).is_none())
            .last()
        else {
            return Ok(None);
        };
        let reason = match &op.body {
            OpBody::Create { .. } => "create",
            OpBody::RotateKey => "rotate_key",
            OpBody::RotateLink { .. } => "rotate_link",
            OpBody::Remove { .. } => "remove",
            OpBody::Ban { .. } => "ban",
            OpBody::Admit { .. } => "admit",
            _ => "other",
        };
        let version = s.keys.iter().position(|k| k == &current).map_or(s.keys.len(), |i| i + 1);
        Ok(Some(KeyView {
            id: current.0.clone(),
            version: version as u32,
            cipher: "AES-256-GCM".into(),
            source: if s.kind == GroupKind::Public { "link" } else { "random" }.into(),
            link_epoch: s.link_epoch,
            since: op.created_at,
            by: op.author.as_hex().to_string(),
            reason: reason.into(),
            held: self.key(&s.group_id, &current).await?.is_some(),
            status: match log.key_status() {
                KeyStatus::Good => "good",
                KeyStatus::Rotate => "rotate",
                KeyStatus::Deliver(_) => "deliver",
            }
            .into(),
        }))
    }

    /// A public link is shared by any member. A private one (it only says
    /// whom to ask) by managers.
    /// The link names the creator: that is how a newcomer tells the group
    /// from an imitation. Who to ask is in the list of managers.
    /// The card of the private server of `relay_url`, for the `srv=` of
    /// the group's link: whoever opens the link and has not the server
    /// adds it first (internal/messenger-wire.md, «Ссылка»). `None` for a
    /// relay of the home set or of no server of mine.
    async fn server_card(&self, relay_url: &str) -> Result<Option<messenger_links::ServerLink>> {
        let Some(s) = servers::by_relay_url(&self.store, relay_url).await?.filter(|s| s.is_private()) else { return Ok(None) };
        let push_url = servers::push_of(&self.store, &s.id).await?.and_then(|p| p.push_url);
        Ok(messenger_links::ServerLink::of_parts(
            &s.relay_url,
            s.relay_key.as_deref(),
            s.media_url.as_deref(),
            s.call_node.as_deref(),
            push_url.as_deref(),
            &s.push_mode,
            s.name.as_deref(),
            &s.access,
        ))
    }

    async fn link_for(&self, row: &GroupRow, s: &GroupState, creator: &PubKey, manager: bool) -> Result<Option<String>> {
        let Some(relay) = RelayUrl::parse(&row.relay_url) else { return Ok(None) };
        let base = GroupLink {
            group_id: row.id.clone(),
            kind: s.kind,
            relay,
            name: s.name.clone(),
            owner: creator.clone(),
            managers: vec![],
            secret: None,
            link_epoch: s.link_epoch,
            srv: self.server_card(&row.relay_url).await?,
        };
        Ok(match s.kind {
            GroupKind::Public => self.link_secret(&row.id, s.link_epoch).await?.map(|secret| GroupLink { secret: Some(secret), ..base }.encode()),
            GroupKind::Private if manager => {
                let mut managers = vec![s.owner.clone()];
                managers.extend(s.managers().into_iter().filter(|p| p != &s.owner));
                Some(GroupLink { managers, ..base }.encode())
            }
            GroupKind::Private => None,
        })
    }

    pub async fn invites(&self, direction: &str) -> Result<Vec<InviteView>> {
        repo::expire_invites(&self.store, self.now()).await?;
        let statuses: &[&str] = if direction == "in" { &["received"] } else { &["sent", "accepted"] };
        // An invitation of a key the network bans is not offered: the row
        // stays, and comes back if the ban lifts.
        let mut rows = Vec::new();
        // Nor one to a group the network closes, either way.
        for r in repo::invites(&self.store, direction, statuses).await? {
            let banned = match PubKey::parse(&r.peer) {
                Some(pk) if r.direction == "in" => self.dm.is_banned(&pk).await?,
                _ => false,
            } || self.is_group_banned(&r.group_id).await?;
            if !banned {
                rows.push(r);
            }
        }
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let Ok(p) = serde_json::from_str::<wire::Invite>(&r.payload_json) else { continue };
            let vouched = r.direction != "in" || vouched_of(&r);
            let server_known = self.relay_is_mine(&p.relay).await?;
            out.push(InviteView {
                invite_id: r.invite_id,
                group_id: r.group_id,
                name: p.name,
                about: messenger_richtext::normalize(&p.about),
                picture: p.picture,
                members: p.members,
                peer: r.peer,
                direction: r.direction,
                status: r.status,
                created_at: r.created_at,
                expires_at: r.expires_at,
                vouched,
                relay: p.relay,
                server_known,
            });
        }
        Ok(out)
    }

    /// Groups whose events this device wants from the relays. A group the
    /// network closes is not listened to: nothing of it is taken in anyway,
    /// and when the ban lifts it is listened to again and its history asked
    /// for anew (the runtime's `resubscribe`). Nor is a group of a private
    /// server removed on purpose (`servers::group_closed`): it would be
    /// listened to at home.
    pub async fn watched(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for g in repo::list(&self.store).await? {
            // A link held for stale listens on: the journal still coming
            // may end with an epoch I hold (`settle`).
            if matches!(g.membership.as_str(), MEMBERSHIP_JOINED | MEMBERSHIP_JOINING | MEMBERSHIP_STALE)
                && !self.is_group_banned(&g.id).await?
                && !servers::group_closed(&self.store, &g.id).await?
            {
                out.push(g.id);
            }
        }
        Ok(out)
    }

    // ─── Building what goes out ─────────────────────────────────────────────

    /// A direct message of the group protocol, with a copy for my other
    /// devices when they have to know.
    ///
    /// `wake` says whether the one it is for should hear of it at once: an
    /// invitation is for a person, a key is for the app.
    ///
    /// Nothing goes to a key the network bans (`DmService::is_banned`): not
    /// a key of a group, not a welcome, not an answer. Quietly, so that
    /// what goes to every member (a new key) still reaches the others.
    ///
    /// It goes where the group lives (internal/messenger-wire.md, «Группы
    /// на сервере»): for a group of the home set to the inbox relays of the
    /// one it is for and my copy to my relays, as before; for a group of a
    /// private server as in the private chat with that person on that
    /// server (`DmPeer`): the rumor carries the server's `srv` tag, and
    /// both copies go to the server alone, never to an inbox or a relay of
    /// the home set. My welcome to myself, which brings the group to my
    /// other devices, goes the same way.
    pub(crate) async fn dm(
        &self,
        keys: &Keys,
        group_id: &str,
        to: &PubKey,
        content: String,
        self_copy: bool,
        wake: Wake,
    ) -> Result<Vec<Outbound>> {
        let server = self.server_of(group_id).await?;
        self.dm_on(keys, server.as_deref(), to, content, self_copy, wake).await
    }

    /// `dm` for a group of `server` (`None`: the home set), when the group
    /// has no row here to say it: the answer to an invitation, by the relay
    /// the invitation named.
    pub(crate) async fn dm_on(
        &self,
        keys: &Keys,
        server: Option<&str>,
        to: &PubKey,
        content: String,
        self_copy: bool,
        wake: Wake,
    ) -> Result<Vec<Outbound>> {
        if self.dm.is_banned(to).await? {
            return Ok(vec![]);
        }
        let peer = DmPeer::on(to.clone(), server);
        let w = wrap_as(keys, &peer, &content, self.now(), None, wake)?;
        let mut out = vec![self.dm.route_to_peer(&peer, w.to_peer).await?];
        if self_copy {
            if let Some(event) = w.to_self {
                out.push(peer.to_self(event));
            }
        }
        Ok(out)
    }

    /// The private server group `group_id` lives on; `None` for the home
    /// set (`servers::of_group`).
    pub async fn server_of(&self, group_id: &str) -> Result<Option<String>> {
        servers::of_group(&self.store, group_id).await
    }

    /// The private server of the relay `relay` (a link's `r=`, the `relay`
    /// of an invitation or a welcome); `None` for the home set, an empty
    /// one, and a relay that is no server of mine.
    pub(crate) async fn server_of_relay(&self, relay: &str) -> Result<Option<String>> {
        if relay.trim().is_empty() {
            return Ok(None);
        }
        servers::private_of_relay(&self.store, relay).await
    }

    /// The server of the group an invitation of mine is to, by the relay it
    /// names (the group has no row here until I am in it).
    pub(crate) async fn server_of_invite(&self, row: &repo::InviteRow) -> Result<Option<String>> {
        self.server_of_relay(&Self::relay_of_invite(row)).await
    }

    /// The relay an invitation names (the group's); empty when it names none.
    pub(crate) fn relay_of_invite(row: &repo::InviteRow) -> String {
        serde_json::from_str::<serde_json::Value>(&row.payload_json)
            .ok()
            .and_then(|v| v.get("relay").and_then(|r| r.as_str()).map(String::from))
            .unwrap_or_default()
    }

    /// Whether `relay` is the relay of a server of mine, of the home set
    /// or a private one (a row of `msg_servers`): where a group I come
    /// into by a link, an invitation or a welcome may live. An empty one
    /// (a word of before relays were named) is the home set's.
    pub(crate) async fn relay_is_mine(&self, relay: &str) -> Result<bool> {
        Ok(relay.trim().is_empty() || servers::by_relay_url(&self.store, relay).await?.is_some())
    }

    pub(crate) fn scoped(group_id: &str, event: messenger_core::outbound::WireEvent) -> Outbound {
        Outbound::PublishScoped { scope: Scope::Group { id: group_id.to_string() }, event }
    }

    pub(crate) fn scoped_all(group_id: &str, events: Vec<messenger_core::outbound::WireEvent>) -> Vec<Outbound> {
        events.into_iter().map(|e| Self::scoped(group_id, e)).collect()
    }

    /// Forget what came of the group over the relays, under every kind of
    /// a group event.
    async fn forget_raw(&self, group_id: &str) -> Result<()> {
        for kind in [wire::KIND_GROUP_EVENT, wire::KIND_GROUP_JOURNAL] {
            messenger_store::events_raw::forget_tagged(&self.store, kind, group_id).await?;
        }
        Ok(())
    }

    /// The whole journal of the group as events of `KIND_GROUP_JOURNAL`,
    /// sealed with the current key and without secrets: for a group made
    /// before the journal had its own kind, whose journal the relay holds
    /// as kind 9 only and deletes by its term (2026-12-02). A manager
    /// publishes it once (the runtime decides when: nothing of the journal
    /// under its kind has come from the relay); whoever holds the current
    /// key reads it, a newcomer by the link among them. Empty when I am no
    /// manager of the group, or it has no key here.
    pub async fn journal_events(&self, keys: &Keys, group_id: &str) -> Result<Vec<Outbound>> {
        let me = me_of(keys);
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(vec![]) };
        if row.membership != MEMBERSHIP_JOINED {
            return Ok(vec![]);
        }
        let Some(log) = self.log(group_id).await? else { return Ok(vec![]) };
        let s = log.state();
        if !s.role_of(&me).is_some_and(Role::is_manager) || s.disbanded {
            return Ok(vec![]);
        }
        let key = match &s.current_key {
            Some(id) => self.key(group_id, id).await?,
            None => None,
        };
        let Some(key) = key else { return Ok(vec![]) };
        let mut out = Vec::new();
        // The words of before are sealed with the keys of their day: the
        // chain gives them to whoever comes by the current link, as a
        // rotation of the link does. It goes first, and the operations in
        // the order of the journal: a reader hearing them live reads each
        // as it comes (a relay serves them newest first, the chain among
        // them, and holds what waits for a key).
        let mut older: Vec<GroupKey> = self.all_keys(group_id).await?.into_iter().filter(|k| k.id() != key.id()).collect();
        if !older.is_empty() {
            let skip = older.len().saturating_sub(wire::MAX_CHAIN_KEYS);
            older.drain(..skip);
            out.push(Self::scoped(group_id, wire::seal_chain(group_id, &key, &older, self.now(), keys)?));
        }
        let order: std::collections::HashMap<String, usize> = log.ordered().enumerate().map(|(i, o)| (o.id().0, i)).collect();
        let mut ops: Vec<(usize, Event)> = Vec::new();
        for signed in self.signed_ops(group_id).await? {
            let Ok(event) = serde_json::from_value::<Event>(signed) else { continue };
            let Ok(op) = wire::verify_op(&serde_json::to_value(&event)?, group_id) else { continue };
            ops.push((order.get(&op.id().0).copied().unwrap_or(usize::MAX), event));
        }
        ops.sort_by_key(|(i, _)| *i);
        for (_, event) in ops {
            out.push(Self::scoped(group_id, wire::seal_op(group_id, &key, &event, vec![], keys)?));
        }
        Ok(out)
    }

    /// Whether this device sees the journal of the group on the relay under
    /// `KIND_GROUP_JOURNAL`, and what to publish when it does not: the
    /// heal of a group made before the journal had its own kind
    /// (`journal_events`), decided by the journal itself. Every operation
    /// of my journal has to be inside some event of that kind stored here
    /// (from the relay, or my own echo); one event alone proves nothing,
    /// for a Leave of today is one while the `create` went with the term
    /// of the relay (audit §3.1). `None` when this device cannot decide:
    /// I am no manager of the group, or it has no key here.
    pub async fn journal_heal(&self, keys: &Keys, group_id: &str) -> Result<Option<JournalHeal>> {
        let me = me_of(keys);
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(None) };
        if row.membership != MEMBERSHIP_JOINED {
            return Ok(None);
        }
        let Some(log) = self.log(group_id).await? else { return Ok(None) };
        let s = log.state();
        if !s.role_of(&me).is_some_and(Role::is_manager) || s.disbanded || s.current_key.is_none() {
            return Ok(None);
        }
        // Every stored operation counts for the latch; those this build
        // reads are looked for (one of a newer version is published by
        // whoever reads it).
        let signed = self.signed_ops(group_id).await?;
        let mine: Vec<String> = signed.iter().filter_map(|signed| wire::verify_op(signed, group_id).ok()).map(|op| op.id().0).collect();
        let on_relay = self.journal_seen(group_id).await?;
        let missing = mine.iter().filter(|id| !on_relay.contains(*id)).count();
        let publish = if missing == 0 { vec![] } else { self.journal_events(keys, group_id).await? };
        Ok(Some(JournalHeal { ops: signed.len(), missing, publish }))
    }

    /// The ids of the operations inside the events of the group under
    /// `KIND_GROUP_JOURNAL` stored here, each opened with its key. One
    /// sealed with a key this device lacks counts as nothing.
    async fn journal_seen(&self, group_id: &str) -> Result<HashSet<String>> {
        let mut keys: HashMap<String, Option<GroupKey>> = HashMap::new();
        let mut seen = HashSet::new();
        for (id, _) in messenger_store::events_raw::items_tagged_since(&self.store, wire::KIND_GROUP_JOURNAL, group_id, 0).await? {
            let Some(json) = messenger_store::events_raw::raw_json(&self.store, id.as_hex()).await? else { continue };
            let Ok(event) = serde_json::from_str::<Event>(&json) else { continue };
            let Some(key_id) = event.tags.iter().find(|t| t.kind() == "k").and_then(|t| t.as_slice().get(1)).cloned() else { continue };
            if !keys.contains_key(&key_id) {
                let key = self.key(group_id, &KeyId(key_id.clone())).await?;
                keys.insert(key_id.clone(), key);
            }
            let Some(Some(key)) = keys.get(&key_id) else { continue };
            if let Ok(wire::Opened::Op { op, .. }) = wire::open(group_id, key, &event.content) {
                seen.insert(op.id().0);
            }
        }
        Ok(seen)
    }

    /// The operations my journal of the group names as parents and has
    /// not got: what the relay is asked for again.
    pub async fn journal_missing(&self, group_id: &str) -> Result<Vec<String>> {
        Ok(self.log(group_id).await?.map(|l| l.missing().into_iter().map(|id| id.0).collect()).unwrap_or_default())
    }

    /// A line in the chat about something that happened to the group.
    pub(crate) async fn system_line(&self, group_id: &str, op: &Op) -> Result<Option<UiEvent>> {
        let (what, target): (&str, Option<&PubKey>) = match &op.body {
            OpBody::Create { .. } => ("group_created", None),
            OpBody::Admit { who } => ("group_admitted", Some(who)),
            OpBody::Join => ("group_joined", None),
            OpBody::Leave => ("group_left", None),
            OpBody::Remove { who } => ("group_removed", Some(who)),
            OpBody::Ban { who } => ("group_banned", Some(who)),
            OpBody::Unban { who } => ("group_unbanned", Some(who)),
            OpBody::SetRole { who, .. } => ("group_role", Some(who)),
            OpBody::SetMuted { who, muted: true, until: Some(_) } => ("group_muted_until", Some(who)),
            OpBody::SetMuted { who, muted, .. } => (if *muted { "group_muted" } else { "group_unmuted" }, Some(who)),
            OpBody::SetTrusted { who, trusted } => (if *trusted { "group_trusted" } else { "group_untrusted" }, Some(who)),
            // One line per operation: the rule of posting it sets names
            // the line, the rest of the edit is in the details.
            OpBody::EditSettings { post_mode: Some(_), .. } => ("group_post_mode", None),
            OpBody::EditSettings { premod: Some(_), .. } => ("group_premod", None),
            OpBody::EditSettings { post_schedule: Some(_), .. } => ("group_schedule", None),
            OpBody::EditSettings { .. } => ("group_edited", None),
            OpBody::TransferOwnership { to } => ("group_owner", Some(to)),
            OpBody::RotateLink { .. } => ("group_link_changed", None),
            OpBody::Disband => ("group_disbanded", None),
            OpBody::RotateKey => return Ok(None),
        };
        let chat_id = repo::group_chat_id(group_id);
        let id = format!("sys:{}", op.id().0);
        let mut details = serde_json::json!({
            "actor": op.author.as_hex(),
            "target": target.map(|p| p.as_hex()),
            "role": if let OpBody::SetRole { role, .. } = &op.body { Some(role.as_str()) } else { None },
        });
        match &op.body {
            OpBody::SetMuted { until: Some(until), .. } => details["until"] = serde_json::json!(until),
            OpBody::EditSettings { post_mode, post_schedule, premod, .. } => {
                if let Some(p) = post_mode {
                    details["post_mode"] = serde_json::to_value(p)?;
                }
                if let Some(p) = premod {
                    details["premod"] = serde_json::to_value(p)?;
                }
                if let Some(s) = post_schedule {
                    details["schedule"] = if s.is_empty() { serde_json::Value::Null } else { serde_json::to_value(s)? };
                }
            }
            _ => {}
        }
        let inserted = msgs::insert(
            &self.store,
            &NewMessage {
                id: id.clone(),
                chat_id: chat_id.clone(),
                wire_id: None,
                direction: msgs::DIR_OUT.into(),
                status: msgs::STATUS_SENT.into(),
                content_type: msgs::CT_SYSTEM.into(),
                text: Some(what.into()),
                envelope_json: "{}".into(),
                sender_pubkey: op.author.as_hex().to_string(),
                reply_to_id: None,
                target_id: None,
                created_at: op.created_at,
                is_hidden: false,
                outbox_local_id: None,
                media_json: Some(details.to_string()),
            },
        )
        .await?;
        if !inserted {
            return Ok(None);
        }
        let view = self.dm.message(&id).await?;
        Ok(view.map(|v| UiEvent {
            name: messenger_dm::UI_EVENT_DM_MESSAGE.into(),
            payload: serde_json::json!({ "chat_id": chat_id, "message": v, "historical": true }),
        }))
    }

    /// Make an operation of mine, with a new key when the rules ask for
    /// one, check it, apply it, store it, and seal it for the relay.
    pub(crate) async fn operate(&self, keys: &Keys, group_id: &str, body: OpBody) -> Result<(Op, Outcome)> {
        // Every operation goes to the group's relay, a leave or a disband
        // too: to a group the network closes nothing goes, whoever acts.
        self.refuse_banned(group_id).await?;
        let me = me_of(keys);
        let row = repo::get(&self.store, group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        if row.membership != MEMBERSHIP_JOINED && !(row.membership == MEMBERSHIP_JOINING && body == OpBody::Join) {
            return Err(MessengerError::Invalid("group_not_member".into()));
        }
        let log = self.need_log(group_id).await?;
        let before = log.state().clone();
        // Sealed with the key members hold now, so that those who are
        // leaving with this operation can still read that they are.
        let sealing = match &before.current_key {
            Some(id) => self.key(group_id, id).await?,
            None => None,
        }
        .ok_or_else(|| MessengerError::Invalid("group_no_key".into()))?;

        // After the newest operation, so that people see them in order, but
        // never further ahead of my clock than another's would be taken
        // (`wire::OP_SKEW_SECS`): one member's clock does not drag mine.
        let now = self.now();
        let mut op = log.next(&me, now.max((before_time(&log) + 1).min(now + wire::OP_SKEW_SECS)), body);
        if op.body == OpBody::Join {
            let epoch = before.link_epoch;
            let link = self.link_secret(group_id, epoch).await?.ok_or_else(|| MessengerError::Invalid("group_stale_link".into()))?;
            let mac = link.group_key(group_id, epoch).join_mac(group_id, &me, epoch);
            op = op.with_proof(crate::op::JoinProof { epoch, mac });
        }
        let mut secret: Option<Vec<u8>> = None;
        let mut new_key: Option<GroupKey> = None;
        if before.requires_key(&op.body) {
            if !before.role_of(&me).is_some_and(Role::is_manager) {
                return Err(rejection(Rejection::NotPermitted));
            }
            let key = match &op.body {
                OpBody::RotateLink { link_epoch } => {
                    let link = LinkSecret::generate()?;
                    let key = link.group_key(group_id, *link_epoch);
                    secret = Some(link.as_bytes().to_vec());
                    self.keep_link_secret(group_id, *link_epoch, &link).await?;
                    key
                }
                _ => {
                    let key = GroupKey::generate()?;
                    secret = Some(key.as_bytes().to_vec());
                    key
                }
            };
            op = op.with_key(key.id());
            new_key = Some(key);
        }
        log.check(&op).map_err(rejection)?;
        let mut after = before.clone();
        after.apply(&op).map_err(rejection)?;
        if after.kind == GroupKind::Private && after.members.len() > MAX_PRIVATE_MEMBERS {
            return Err(MessengerError::Invalid("group_full".into()));
        }

        let mut envelopes: Vec<SecretEnvelope> = Vec::new();
        if let Some(bytes) = &secret {
            for holder in after.key_holders() {
                envelopes.push(wire::envelope_for(keys, &holder, bytes)?);
            }
        }
        let signed = wire::sign_op(keys, &op)?;
        let sealed = wire::seal_op_all(group_id, &sealing, &signed, envelopes, keys)?;
        if let Some(k) = &new_key {
            self.keep_key(group_id, k).await?;
        }
        self.keep_op(&op, &serde_json::to_value(&signed)?).await?;

        let mut outcome = Outcome { publish: Self::scoped_all(group_id, sealed), ..Default::default() };
        if let (OpBody::RotateLink { .. }, Some(new)) = (&op.body, &new_key) {
            // Whoever comes by the new link reads the group from its start.
            let mut older: Vec<GroupKey> = self.all_keys(group_id).await?.into_iter().filter(|k| k.id() != new.id()).collect();
            let skip = older.len().saturating_sub(wire::MAX_CHAIN_KEYS);
            older.drain(..skip);
            outcome.publish.extend(Self::scoped_all(group_id, wire::seal_chain_all(group_id, new, &older, op.created_at, keys)?));
        }
        let membership = match &op.body {
            OpBody::Leave => Some(MEMBERSHIP_LEFT),
            OpBody::Join => Some(MEMBERSHIP_JOINED),
            _ => None,
        };
        self.refresh_row(group_id, &me, membership).await?;
        if let Some(ev) = self.system_line(group_id, &op).await? {
            outcome.events.push(ev);
        }
        if let Some(ev) = crate::moderation::op_event(group_id, &op) {
            outcome.events.push(ev);
        }
        // The journal changed by my hand: the marks of moderation follow it
        // here as they do when a change arrives (`settle`).
        if let Some(log) = self.log(group_id).await? {
            self.marks_follow_log(group_id, &log, &mut outcome).await?;
        }
        outcome.events.push(Self::updated(group_id));
        outcome.resubscribe = matches!(op.body, OpBody::Leave | OpBody::Disband | OpBody::Join);
        if changes_members(&op.body) {
            if let Some(sink) = self.call_sink() {
                sink.on_members_changed(group_id).await;
            }
        }
        Ok((op, outcome))
    }

    /// The welcome for someone who was just admitted.
    pub(crate) async fn welcome(&self, keys: &Keys, group_id: &str, to: &PubKey) -> Result<Vec<Outbound>> {
        let body = self.welcome_body(group_id, wire::WELCOME_CARRIES_JOURNAL).await?;
        self.dm(keys, group_id, to, wire::dm_envelope(wire::T_WELCOME, &body)?, false, Wake::Peer).await
    }

    /// What a welcome says: the keys, the link of a public group, and the
    /// journal — or, without `carries_journal`, the word that the journal
    /// is on the relay (`KIND_GROUP_JOURNAL`) and the epoch of the link.
    pub(crate) async fn welcome_body(&self, group_id: &str, carries_journal: bool) -> Result<wire::Welcome> {
        // A welcome hands over the journal and the keys: nobody is brought
        // into a group the network closes.
        self.refuse_banned(group_id).await?;
        let row = repo::get(&self.store, group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        let log = self.need_log(group_id).await?;
        let s = log.state();
        let creator = log.ordered().find(|o| matches!(o.body, OpBody::Create { .. })).map(|c| c.author.as_hex().to_string());
        let held = if s.history_for_new {
            self.all_keys(group_id).await?
        } else {
            match &s.current_key {
                Some(id) => self.key(group_id, id).await?.into_iter().collect(),
                None => vec![],
            }
        };
        Ok(wire::Welcome {
            group_id: group_id.to_string(),
            relay: row.relay_url,
            ops: if carries_journal { self.signed_ops(group_id).await? } else { vec![] },
            keys: wire::encode_keys(&held),
            link: match s.kind {
                GroupKind::Public => self.link_secret(group_id, s.link_epoch).await?.map(|l| wire::encode_secret(l.as_bytes())),
                GroupKind::Private => None,
            },
            journal_on_relay: !carries_journal,
            link_epoch: (!carries_journal).then_some(s.link_epoch),
            creator,
        })
    }

    /// A group of mine whose journal is to come from the relay
    /// (`KIND_GROUP_JOURNAL`): a welcome without the journal, or the
    /// snapshot of my relations naming a group this device has not got
    /// (its welcome to myself gone with the relay's term; the archive
    /// brings the keys). The row is made as one I am getting into, so that
    /// the session listens to the group and asks its history; `keys` and
    /// `link` are kept. Once the journal says I am a member, `try_join`
    /// (from `settle`) makes me joined. A group that is here already as one
    /// I am in or getting into is left as it is; one I stood outside of
    /// (asked to join, left, removed, banned) is one I am getting into
    /// again, as a welcome with the journal would make me a member again.
    /// `creator`, when the welcome names it, is whose `create` the row
    /// takes (`on_op`); a row without it takes the first that comes.
    pub async fn await_journal(
        &self,
        me: &PubKey,
        group_id: &str,
        relay: &str,
        keys: Vec<GroupKey>,
        link: Option<(u32, LinkSecret)>,
        creator: Option<&PubKey>,
    ) -> Result<Outcome> {
        if let Some(row) = repo::get(&self.store, group_id).await? {
            // A row still without its journal learns whose group it is.
            if let (Some(creator), true) = (creator, row.owner.is_empty()) {
                repo::upsert(&self.store, &GroupRow { owner: creator.as_hex().to_string(), ..row.clone() }).await?;
            }
            if matches!(row.membership.as_str(), MEMBERSHIP_JOINED | MEMBERSHIP_JOINING | MEMBERSHIP_DISBANDED) {
                return Ok(Outcome::default());
            }
            for key in &keys {
                self.store_key(group_id, key).await?;
            }
            if let Some((epoch, secret)) = &link {
                self.keep_link_secret(group_id, *epoch, secret).await?;
            }
            self.refresh_row(group_id, me, Some(MEMBERSHIP_JOINING)).await?;
            return Ok(Outcome { resubscribe: true, events: vec![Self::updated(group_id)], ..Default::default() });
        }
        repo::upsert(
            &self.store,
            &GroupRow {
                id: group_id.to_string(),
                kind: "private".into(),
                name: String::new(),
                about: String::new(),
                picture: String::new(),
                relay_url: relay.to_string(),
                owner: creator.map(|c| c.as_hex().to_string()).unwrap_or_default(),
                membership: MEMBERSHIP_JOINING.into(),
                my_role: None,
                members: 0,
                link_epoch: link.as_ref().map(|(e, _)| i64::from(*e)).unwrap_or(0),
                created_at: 0,
                updated_at: 0,
                needs_update: false,
            },
        )
        .await?;
        self.forget_log(group_id).await;
        for key in &keys {
            self.store_key(group_id, key).await?;
        }
        if let Some((epoch, secret)) = &link {
            self.keep_link_secret(group_id, *epoch, secret).await?;
        }
        Ok(Outcome { resubscribe: true, events: vec![Self::updated(group_id)], ..Default::default() })
    }

    /// The welcome to myself: how my other devices get the group, now and
    /// later — a new device of mine reads the newest window of my inbox
    /// only, so the snapshot of my relations names this welcome by its id
    /// and the new device fetches it by that id. The snapshot owes it.
    pub(crate) async fn welcome_myself(&self, keys: &Keys, group_id: &str) -> Result<Vec<Outbound>> {
        let out = self.welcome(keys, group_id, &me_of(keys)).await?;
        let id = out.iter().find_map(|o| match o {
            Outbound::PublishToInbox { event, .. } | Outbound::PublishScoped { event, .. } | Outbound::PublishOwn { event } => Some(event.id.as_hex().to_string()),
            _ => None,
        });
        if let Some(id) = id {
            repo::set_self_welcome(&self.store, group_id, &id).await?;
            self.dm.mark_relations_owed().await?;
        }
        Ok(out)
    }

    /// The groups I am in that no welcome to myself names yet (joined by
    /// an invitation or a request, or before this build kept the id): one
    /// welcome each, once. One that cannot be made (a group the network
    /// closes, a journal too big for one message) is left out alone.
    pub async fn welcomes_owed(&self, keys: &Keys) -> Result<Vec<Outbound>> {
        let mut out = Vec::new();
        for g in repo::list(&self.store).await? {
            if g.membership != MEMBERSHIP_JOINED || repo::self_welcome(&self.store, &g.id).await?.is_some() {
                continue;
            }
            match self.welcome_myself(keys, &g.id).await {
                Ok(o) => out.extend(o),
                Err(e) => eprintln!("messenger groups: no welcome to myself for {}: {e}", &g.id[..8.min(g.id.len())]),
            }
        }
        Ok(out)
    }

    // ─── What the user does ─────────────────────────────────────────────────

    pub async fn create(
        &self,
        keys: &Keys,
        kind: GroupKind,
        name: &str,
        about: &str,
        history_for_new: bool,
        relay: &RelayUrl,
    ) -> Result<(GroupView, Outcome)> {
        let me = me_of(keys);
        let group_id = new_group_id()?;
        let (key, link) = match kind {
            GroupKind::Public => {
                let link = LinkSecret::generate()?;
                (link.group_key(&group_id, 0), Some(link))
            }
            GroupKind::Private => (GroupKey::generate()?, None),
        };
        let op = Op::new(
            &group_id,
            &me,
            vec![],
            self.now(),
            OpBody::Create { kind, name: name.trim().to_string(), about: about.to_string(), picture: String::new(), history_for_new },
        )
        .with_key(key.id());
        OpLog::create(op.clone()).map_err(rejection)?;

        repo::upsert(
            &self.store,
            &GroupRow {
                id: group_id.clone(),
                kind: if kind == GroupKind::Public { "public".into() } else { "private".into() },
                name: name.trim().to_string(),
                about: about.to_string(),
                picture: String::new(),
                relay_url: relay.as_str().to_string(),
                owner: me.as_hex().to_string(),
                membership: MEMBERSHIP_JOINED.into(),
                my_role: Some("owner".into()),
                members: 1,
                link_epoch: 0,
                created_at: 0,
                updated_at: 0,
                needs_update: false,
            },
        )
        .await?;
        match &link {
            Some(l) => self.keep_link_secret(&group_id, 0, l).await?,
            None => {
                self.keep_key(&group_id, &key).await?;
            }
        }
        let signed = wire::sign_op(keys, &op)?;
        // My own envelope: my other devices learn the key from the log.
        let envelopes = match kind {
            GroupKind::Private => vec![wire::envelope_for(keys, &me, key.as_bytes())?],
            GroupKind::Public => vec![],
        };
        let sealed = wire::seal_op_all(&group_id, &key, &signed, envelopes, keys)?;
        self.keep_op(&op, &serde_json::to_value(&signed)?).await?;

        let mut outcome = Outcome { publish: Self::scoped_all(&group_id, sealed), resubscribe: true, ..Default::default() };
        // The welcome to myself is how my other devices get the group.
        outcome.publish.extend(self.welcome_myself(keys, &group_id).await?);
        if let Some(ev) = self.system_line(&group_id, &op).await? {
            outcome.events.push(ev);
        }
        outcome.events.push(Self::updated(&group_id));
        let view = self.get(&group_id, &me).await?.ok_or_else(|| MessengerError::Storage("group vanished".into()))?;
        Ok((view, outcome))
    }

    /// Any operation on the group: remove, ban, role, mute, settings,
    /// transfer, leave, disband, new link.
    pub async fn act(&self, keys: &Keys, group_id: &str, body: OpBody) -> Result<Outcome> {
        // In a public group the key is the link: there is no other.
        if body == OpBody::RotateKey && self.need_log(group_id).await?.state().kind == GroupKind::Public {
            return Err(rejection(Rejection::WrongKind));
        }
        if matches!(body, OpBody::Create { .. } | OpBody::Join | OpBody::Admit { .. }) {
            return Err(MessengerError::Invalid("group_wrong_action".into()));
        }
        Ok(self.operate(keys, group_id, body).await?.1)
    }

    /// Admit someone and send them the welcome.
    pub(crate) async fn admit(&self, keys: &Keys, group_id: &str, who: &PubKey) -> Result<Outcome> {
        let (_, mut outcome) = self.operate(keys, group_id, OpBody::Admit { who: who.clone() }).await?;
        outcome.publish.extend(self.welcome(keys, group_id, who).await?);
        Ok(outcome)
    }

    pub async fn invite(&self, keys: &Keys, group_id: &str, who: &PubKey) -> Result<(InviteView, Outcome)> {
        self.refuse_banned(group_id).await?;
        let me = me_of(keys);
        let row = repo::get(&self.store, group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        let log = self.need_log(group_id).await?;
        let s = log.state();
        if row.membership != MEMBERSHIP_JOINED || !s.role_of(&me).is_some_and(Role::is_manager) {
            return Err(MessengerError::Invalid("group_not_permitted".into()));
        }
        if who == &me || s.is_member(who) {
            return Err(MessengerError::Invalid("group_already_member".into()));
        }
        if s.is_banned(who) {
            return Err(MessengerError::Invalid("group_target_banned".into()));
        }
        // Banned by the network, not by the group: nothing would reach them.
        if self.dm.is_banned(who).await? {
            return Err(MessengerError::Invalid("peer_banned".into()));
        }
        let now = self.now();
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|e| MessengerError::Crypto(e.to_string()))?;
        let body = wire::Invite {
            invite_id: hex::encode(id),
            group_id: group_id.to_string(),
            name: s.name.clone(),
            about: s.about.clone(),
            picture: s.picture.clone(),
            relay: row.relay_url.clone(),
            members: s.members.len() as u32,
            created_at: now,
            expires_at: now + wire::INVITE_TTL_SECS,
        };
        repo::insert_invite(
            &self.store,
            &repo::InviteRow {
                invite_id: body.invite_id.clone(),
                group_id: group_id.to_string(),
                direction: "out".into(),
                peer: who.as_hex().to_string(),
                status: "sent".into(),
                payload_json: serde_json::to_string(&body)?,
                created_at: now,
                expires_at: body.expires_at,
                updated_at: 0,
            },
        )
        .await?;
        let publish = self.dm(keys, group_id, who, wire::dm_envelope(wire::T_INVITE, &body)?, false, Wake::Peer).await?;
        let view = self.invites("out").await?.into_iter().find(|i| i.invite_id == body.invite_id);
        Ok((
            view.ok_or_else(|| MessengerError::Storage("invite vanished".into()))?,
            Outcome { publish, events: vec![Self::updated(group_id)], ..Default::default() },
        ))
    }

    /// Accept or decline an invitation I received.
    pub async fn answer_invite(&self, keys: &Keys, invite_id: &str, accept: bool) -> Result<Outcome> {
        let inv = repo::invite(&self.store, invite_id)
            .await?
            .filter(|i| i.direction == "in")
            .ok_or_else(|| MessengerError::Invalid("group_invite_unknown".into()))?;
        if inv.status != "received" {
            return Err(MessengerError::Invalid("group_invite_answered".into()));
        }
        if inv.expires_at <= self.now() {
            repo::set_invite_status(&self.store, invite_id, "expired").await?;
            return Err(MessengerError::Invalid("group_invite_expired".into()));
        }
        let inviter = PubKey::parse(&inv.peer).ok_or_else(|| MessengerError::Storage("bad inviter".into()))?;
        // An invitation that came before its sender was banned is taken by
        // nothing: to accept it would let the banned key bring me in.
        if accept && self.dm.is_banned(&inviter).await? {
            return Err(MessengerError::Invalid("peer_banned".into()));
        }
        // Nor into a group the network closes, whoever invites. A decline
        // goes to the inviter alone and is let through.
        if accept {
            self.refuse_banned(&inv.group_id).await?;
            // Nor into a group whose relay is no server of mine, as a link
            // to it leads nowhere (`open_link`): it would become a group of
            // the home set. The invitation waits, listed with its relay,
            // until the server is added; then it is accepted as any.
            if !self.relay_is_mine(&Self::relay_of_invite(&inv)).await? {
                return Err(MessengerError::Invalid(ERR_SERVER_UNKNOWN.into()));
            }
        }
        repo::set_invite_status(&self.store, invite_id, if accept { "accepted" } else { "declined" }).await?;
        let reply = wire::InviteReply { invite_id: invite_id.to_string(), group_id: inv.group_id.clone(), accept };
        // Where the invitation came from: the server of the group.
        let server = self.server_of_invite(&inv).await?;
        let publish = self.dm_on(keys, server.as_deref(), &inviter, wire::dm_envelope(wire::T_INVITE_REPLY, &reply)?, true, Wake::Nobody).await?;
        Ok(Outcome { publish, events: vec![Self::updated(&inv.group_id)], ..Default::default() })
    }

    /// Open a link. Public: the group appears at once and joins as soon as
    /// its log is here. Private: the managers named in the link are asked.
    pub async fn open_link(&self, keys: &Keys, link: &str, note: &str) -> Result<(GroupView, Outcome)> {
        let me = me_of(keys);
        let link = GroupLink::parse(link)?;
        // A link to a group the network closes leads nowhere: no row, no
        // request to its managers, no join.
        self.refuse_banned(&link.group_id).await?;
        if let Some(existing) = repo::get(&self.store, &link.group_id).await? {
            if existing.membership == MEMBERSHIP_JOINED {
                let view = self.view_of(existing, &me).await?;
                return Ok((view, Outcome::default()));
            }
            // A ban here is only what I knew when I stopped listening: it
            // may be lifted since. The group's log answers, not this row.
        }
        // A group lives on the server of its relay (internal/messenger-wire.md,
        // «Группы на сервере»): the link's `r=` names one of mine, of the
        // home set or a private one, and the group is joined there; a relay
        // that is no server of mine leads nowhere yet (a server card adds
        // it), and nothing is written for it.
        if servers::by_relay_url(&self.store, link.relay.as_str()).await?.is_none() {
            return Err(MessengerError::Invalid(ERR_SERVER_UNKNOWN.into()));
        }
        let mut row = GroupRow {
            id: link.group_id.clone(),
            kind: if link.kind == GroupKind::Public { "public".into() } else { "private".into() },
            name: if link.name.trim().is_empty() { "…".into() } else { link.name.clone() },
            about: String::new(),
            picture: String::new(),
            relay_url: link.relay.as_str().to_string(),
            owner: link.owner.as_hex().to_string(),
            membership: MEMBERSHIP_REQUESTED.into(),
            my_role: None,
            members: 0,
            link_epoch: link.link_epoch as i64,
            created_at: 0,
            updated_at: 0,
            needs_update: false,
        };
        let mut outcome = Outcome::default();
        match (&link.kind, &link.secret) {
            (GroupKind::Public, Some(secret)) => {
                row.membership = MEMBERSHIP_JOINING.into();
                repo::upsert(&self.store, &row).await?;
                self.forget_log(&link.group_id).await;
                self.keep_link_secret(&link.group_id, link.link_epoch, secret).await?;
                outcome.resubscribe = true;
                // The log may be here already (a second attempt).
                outcome.merge(self.try_join(keys, &link.group_id).await?);
            }
            _ => {
                repo::upsert(&self.store, &row).await?;
                let mut ask: Vec<PubKey> = vec![link.owner.clone()];
                ask.extend(link.managers.iter().filter(|m| *m != &link.owner).cloned());
                let body = wire::JoinRequest { group_id: link.group_id.clone(), note: note.chars().take(300).collect(), created_at: self.now() };
                repo::put_request(
                    &self.store,
                    &repo::RequestRow {
                        group_id: link.group_id.clone(),
                        requester: me.as_hex().to_string(),
                        direction: "out".into(),
                        status: "pending".into(),
                        payload_json: serde_json::json!({ "asked": ask.iter().map(|p| p.as_hex()).collect::<Vec<_>>(), "note": body.note }).to_string(),
                        created_at: self.now(),
                        updated_at: 0,
                    },
                )
                .await?;
                let content = wire::dm_envelope(wire::T_JOIN_REQUEST, &body)?;
                for (i, manager) in ask.iter().enumerate() {
                    outcome.publish.extend(self.dm(keys, &link.group_id, manager, content.clone(), i == 0, Wake::Peer).await?);
                }
            }
        }
        outcome.events.push(Self::updated(&link.group_id));
        let view = self.get(&link.group_id, &me).await?.ok_or_else(|| MessengerError::Storage("group vanished".into()))?;
        Ok((view, outcome))
    }

    /// Public group whose link was opened: join once the log is here.
    pub(crate) async fn try_join(&self, keys: &Keys, group_id: &str) -> Result<Outcome> {
        let me = me_of(keys);
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(Outcome::default()) };
        if row.membership != MEMBERSHIP_JOINING {
            return Ok(Outcome::default());
        }
        let Some(log) = self.log(group_id).await? else { return Ok(Outcome::default()) };
        let s = log.state();
        if s.is_member(&me) && !s.disbanded {
            // The journal says I am in: by my join from another device, by
            // an admission, or as the journal of a group I am getting back
            // (`await_journal`) tells it, public or private.
            self.refresh_row(group_id, &me, Some(MEMBERSHIP_JOINED)).await?;
            return Ok(Outcome { events: vec![Self::updated(group_id)], resubscribe: true, ..Default::default() });
        }
        if s.kind != GroupKind::Public || s.disbanded {
            self.refresh_row(group_id, &me, None).await?;
            return Ok(Outcome { events: vec![Self::updated(group_id)], ..Default::default() });
        }
        if s.is_banned(&me) {
            // Perhaps not any more: the history that is coming may lift it.
            // `maintain` gives the answer once it is here.
            return Ok(Outcome::default());
        }
        if self.link_secret(group_id, s.link_epoch).await?.is_none() {
            // Words of the journal still wait for a key (a join whose link
            // I never held, until the chain brings it): the epoch the
            // journal ends with is not known yet.
            if self.holds_words(group_id).await? {
                return Ok(Outcome::default());
            }
            // The group has a newer link than the one I hold.
            self.refresh_row(group_id, &me, Some(MEMBERSHIP_STALE)).await?;
            return Ok(Outcome { events: vec![Self::updated(group_id)], resubscribe: true, ..Default::default() });
        }
        let mut outcome = self.operate(keys, group_id, OpBody::Join).await?.1;
        // The link was opened here, not on my other devices: the welcome to
        // myself brings them the group, as it does at its creation (on the
        // group's server, `dm`).
        outcome.publish.extend(self.welcome_myself(keys, group_id).await?);
        Ok(outcome)
    }

    /// Whether anything of the group waits under a key I hold (`drain`
    /// tries it again whenever something is learned).
    pub(crate) async fn holds_words(&self, group_id: &str) -> Result<bool> {
        for id in repo::key_ids(&self.store, group_id).await? {
            for bucket in [id.clone(), format!("{}{id}", crate::inbound::HELD)] {
                if !repo::pending_in(&self.store, group_id, &bucket).await?.is_empty() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub async fn approve_request(&self, keys: &Keys, group_id: &str, requester: &PubKey) -> Result<Outcome> {
        if self.need_log(group_id).await?.state().is_member(requester) {
            // Let in already, by another manager or my other device: a
            // late click only closes the request here.
            return self.answered_request(group_id, requester).await;
        }
        let req = repo::request(&self.store, group_id, requester.as_hex(), "in")
            .await?
            .filter(|r| r.status == "pending")
            .ok_or_else(|| MessengerError::Invalid("group_request_unknown".into()))?;
        let outcome = self.admit(keys, group_id, requester).await?;
        repo::put_request(&self.store, &repo::RequestRow { status: "approved".into(), ..req }).await?;
        Ok(outcome)
    }

    pub async fn reject_request(&self, keys: &Keys, group_id: &str, requester: &PubKey) -> Result<Outcome> {
        self.refuse_banned(group_id).await?;
        let me = me_of(keys);
        let log = self.need_log(group_id).await?;
        if !log.state().role_of(&me).is_some_and(Role::is_manager) {
            return Err(MessengerError::Invalid("group_not_permitted".into()));
        }
        if log.state().is_member(requester) {
            // Another manager let them in first: no "rejected" to a member.
            return self.answered_request(group_id, requester).await;
        }
        let req = repo::request(&self.store, group_id, requester.as_hex(), "in")
            .await?
            .filter(|r| r.status == "pending")
            .ok_or_else(|| MessengerError::Invalid("group_request_unknown".into()))?;
        repo::put_request(&self.store, &repo::RequestRow { status: "rejected".into(), ..req }).await?;
        let body = wire::Rejected { group_id: group_id.to_string() };
        let publish = self.dm(keys, group_id, requester, wire::dm_envelope(wire::T_REJECTED, &body)?, false, Wake::Nobody).await?;
        Ok(Outcome { publish, events: vec![Self::updated(group_id)], ..Default::default() })
    }

    /// A request whose requester is a member already: closed as approved
    /// here, nothing sent.
    async fn answered_request(&self, group_id: &str, requester: &PubKey) -> Result<Outcome> {
        if let Some(req) = repo::request(&self.store, group_id, requester.as_hex(), "in").await?.filter(|r| r.status == "pending") {
            repo::put_request(&self.store, &repo::RequestRow { status: "approved".into(), ..req }).await?;
        }
        Ok(Outcome { events: vec![Self::updated(group_id)], ..Default::default() })
    }

    /// Requests here that the log has answered meanwhile (another manager
    /// or my other device let them in or banned them) are closed too, so
    /// that the lists of all managers agree. Whether one was.
    pub(crate) async fn close_answered_requests(&self, group_id: &str, s: &GroupState) -> Result<bool> {
        let mut changed = false;
        for req in repo::requests(&self.store, group_id, "in", "pending").await? {
            let Some(who) = PubKey::parse(&req.requester) else { continue };
            let status = if s.is_member(&who) {
                "approved"
            } else if s.is_banned(&who) {
                "rejected"
            } else {
                continue;
            };
            repo::put_request(&self.store, &repo::RequestRow { status: status.into(), ..req }).await?;
            changed = true;
        }
        Ok(changed)
    }

    /// Remove a group from this device (after leaving it, or a request
    /// that was never answered), and from my other devices: the mark of
    /// the forgetting (`repo::mark_forgotten`) goes with my relations.
    pub async fn forget(&self, group_id: &str) -> Result<Outcome> {
        if repo::get(&self.store, group_id).await?.is_some_and(|g| g.membership == MEMBERSHIP_JOINED) {
            return Err(MessengerError::Invalid("group_leave_first".into()));
        }
        for id in repo::key_ids(&self.store, group_id).await? {
            let _ = self.secrets.delete(&key_ref(group_id, &KeyId(id))).await;
        }
        if let Some(row) = repo::get(&self.store, group_id).await? {
            self.forget_links(group_id, row.link_epoch).await;
        }
        // What came of the group before now brings it back no more — from
        // the archive, a relay, a welcome to myself another device points
        // to — here and, by the snapshot of my relations, on my other
        // devices; a welcome after it is a new entry.
        repo::mark_forgotten(&self.store, group_id, self.clock.now().secs()).await?;
        self.dm.mark_relations_owed().await?;
        repo::delete(&self.store, group_id).await?;
        self.forget_raw(group_id).await?;
        self.forget_log(group_id).await;
        Ok(Outcome { events: vec![Self::updated(group_id)], resubscribe: true, ..Default::default() })
    }

    /// I forgot the group on another device of mine, and this one heard I
    /// was out of it only after the mark came (the snapshot of my
    /// relations before the leave): it goes here as there — its keys and
    /// links, its rows and archive, what is held of it in memory. The mark
    /// stays as it came.
    pub(crate) async fn let_go_forgotten(&self, group_id: &str) -> Result<()> {
        for id in repo::key_ids(&self.store, group_id).await? {
            let _ = self.secrets.delete(&key_ref(group_id, &KeyId(id))).await;
        }
        if let Some(row) = repo::get(&self.store, group_id).await? {
            self.forget_links(group_id, row.link_epoch).await;
        }
        repo::forget_copy(&self.store, group_id).await?;
        self.forget_raw(group_id).await?;
        self.forget_log(group_id).await;
        Ok(())
    }

    /// What the groups that went with a removed private server
    /// (`servers::remove_private`, by hand or by the snapshot of my
    /// relations) left outside the store: their keys in the secret store
    /// (`repo::SECRETS_OWED`), and what this service holds in memory of a
    /// group no longer here. A key the secret store does not let go of
    /// (locked) stays owed for the next time. Cheap when nothing went.
    pub async fn forget_gone(&self) -> Result<()> {
        // A welcome read while the server went wrote its group back after
        // the removal: under the group's lock it is done, and the group
        // goes as the others did (a welcome after this one is held, its
        // relay no server of mine). One that fails waits for the next time,
        // and the keys below go all the same.
        for group_id in servers::groups_of_removed(&self.store).await.unwrap_or_default() {
            let lock = self.lock_of(&group_id).await;
            let _guard = lock.lock().await;
            if let Err(e) = servers::forget_group_of_removed(&self.store, &group_id).await {
                eprintln!("messenger groups: a group of a removed server was not forgotten: {e}");
            }
        }
        let owed = repo::secrets_owed(&self.store).await?;
        let mut done = Vec::new();
        for (group_id, entry) in owed {
            if self.secrets.delete(&owed_ref(&group_id, &entry)).await.is_ok() {
                done.push((group_id, entry));
            }
        }
        if !done.is_empty() {
            repo::secrets_forgotten(&self.store, &done).await?;
        }
        // One lock at a time: never two held together.
        let mut held: std::collections::BTreeSet<String> = self.logs.lock().await.keys().cloned().collect();
        held.extend(self.lined.lock().await.keys().cloned());
        held.extend(self.marks_seen.lock().await.keys().cloned());
        for group_id in held {
            if repo::get(&self.store, &group_id).await?.is_none() {
                self.forget_log(&group_id).await;
                self.lined.lock().await.remove(&group_id);
                self.marks_seen.lock().await.remove(&group_id);
            }
        }
        Ok(())
    }

    /// What a manager's device does by itself when the key needs care.
    /// Also, the history of a group I am joining is here: if its log
    /// still bans me, that is the answer.
    pub async fn maintain(&self, keys: &Keys, group_id: &str) -> Result<Outcome> {
        // The care of a closed group would send new keys and welcomes to
        // it: it waits, quietly, for the ban to lift.
        if self.is_group_banned(group_id).await? {
            return Ok(Outcome::default());
        }
        let me = me_of(keys);
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(Outcome::default()) };
        // The runtime comes here for every group at the start of a session:
        // what was parked as newer than the build (a welcome, events) is
        // tried again, since the app may have been updated in between.
        let mut outcome = Outcome::default();
        if row.needs_update && matches!(row.membership.as_str(), MEMBERSHIP_JOINED | MEMBERSHIP_JOINING) {
            let ctx = messenger_core::Context { my_pubkey: me.clone(), session_started_at: self.clock.now(), clock: self.clock.clone() };
            outcome.merge(self.replay_parked_welcomes(keys, group_id, &ctx).await?);
            self.drain(keys, group_id, &ctx, &mut outcome).await?;
            self.settle(keys, group_id, true, &ctx, &mut outcome).await?;
        } else if matches!(row.membership.as_str(), MEMBERSHIP_JOINED | MEMBERSHIP_JOINING)
            && repo::pending_prefix_size(&self.store, group_id, crate::inbound::AHEAD).await?.0 > 0
        {
            // Operations dated ahead of my clock wait for it: those it has
            // reached since are taken now.
            let ctx = messenger_core::Context { my_pubkey: me.clone(), session_started_at: self.clock.now(), clock: self.clock.clone() };
            self.drain(keys, group_id, &ctx, &mut outcome).await?;
            self.settle(keys, group_id, true, &ctx, &mut outcome).await?;
        }
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(outcome) };
        if row.membership == MEMBERSHIP_JOINING {
            if !self.log(group_id).await?.is_some_and(|l| l.state().is_banned(&me)) {
                return Ok(outcome);
            }
            self.refresh_row(group_id, &me, Some(MEMBERSHIP_BANNED)).await?;
            outcome.events.push(Self::updated(group_id));
            outcome.resubscribe = true;
            return Ok(outcome);
        }
        if row.membership != MEMBERSHIP_JOINED {
            return Ok(outcome);
        }
        let Some(log) = self.log(group_id).await? else { return Ok(outcome) };
        if !log.state().role_of(&me).is_some_and(Role::is_manager) {
            return Ok(outcome);
        }
        match log.key_status().clone() {
            KeyStatus::Good => Ok(outcome),
            KeyStatus::Rotate => {
                outcome.merge(self.operate(keys, group_id, OpBody::RotateKey).await?.1);
                Ok(outcome)
            }
            KeyStatus::Deliver(list) => {
                let held = if log.state().history_for_new {
                    self.all_keys(group_id).await?
                } else {
                    match &log.state().current_key {
                        Some(id) => self.key(group_id, id).await?.into_iter().collect(),
                        None => vec![],
                    }
                };
                let body = wire::KeyDelivery { group_id: group_id.to_string(), keys: wire::encode_keys(&held) };
                let content = wire::dm_envelope(wire::T_KEYS, &body)?;
                for who in list {
                    outcome.publish.extend(self.dm(keys, group_id, &who, content.clone(), false, Wake::Nobody).await?);
                }
                Ok(outcome)
            }
        }
    }

    /// Does someone who is no longer a member know the current key? Then
    /// nothing of mine is sealed with it (`group_key_stale`).
    pub async fn key_stale(&self, group_id: &str) -> Result<bool> {
        Ok(*self.need_log(group_id).await?.key_status() == KeyStatus::Rotate)
    }

    /// Before something of mine is sealed with the group key: when someone
    /// who left still knows the current key and I manage the group, the new
    /// key `maintain` would bring a moment later, now. Nothing otherwise:
    /// a member who manages nothing waits for a manager. The caller holds
    /// the group's lock.
    pub async fn renew_stale_key(&self, keys: &Keys, group_id: &str) -> Result<Outcome> {
        let me = me_of(keys);
        let Some(row) = repo::get(&self.store, group_id).await? else { return Ok(Outcome::default()) };
        if row.membership != MEMBERSHIP_JOINED {
            return Ok(Outcome::default());
        }
        let Some(log) = self.log(group_id).await? else { return Ok(Outcome::default()) };
        if *log.key_status() != KeyStatus::Rotate || !log.state().role_of(&me).is_some_and(Role::is_manager) {
            return Ok(Outcome::default());
        }
        Ok(self.operate(keys, group_id, OpBody::RotateKey).await?.1)
    }

    // ─── Messages ───────────────────────────────────────────────────────────

    /// Store and seal a message of mine. Returns the stored message, what
    /// to publish, and the id whose publication the message status follows.
    #[allow(clippy::too_many_arguments)]
    pub async fn prepare_message(
        &self,
        keys: &Keys,
        group_id: &str,
        envelope: Envelope,
        content_type: &str,
        text: Option<String>,
        reply_to: Option<&str>,
        media_json: Option<String>,
    ) -> Result<(MessageView, Outbound)> {
        // Messages, edits, deletions and cards all come through here.
        self.refuse_banned(group_id).await?;
        let me = me_of(keys);
        let row = repo::get(&self.store, group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        if row.membership != MEMBERSHIP_JOINED {
            return Err(MessengerError::Invalid("group_not_member".into()));
        }
        let log = self.need_log(group_id).await?;
        let s = log.state();
        s.can_post_at(&me, self.now()).map_err(refused)?;
        let key = self.sealing_key(group_id, &log).await?;
        let chat_id = repo::group_chat_id(group_id);
        if let Some(id) = reply_to {
            match msgs::get(&self.store, id).await? {
                Some(t) if t.chat_id == chat_id && !t.is_hidden => {}
                _ => return Err(MessengerError::Invalid("reply target is not in this chat".into())),
            }
        }
        let now = self.now();
        let created_at = match msgs::last_created_at(&self.store, &chat_id).await? {
            Some(last) if last >= now => last + 1,
            _ => now,
        };
        let content = envelope.encode();
        let signed = wire::sign_message(keys, group_id, &content, created_at, reply_to)?;
        let grace = self.grace_key(group_id, s).await?;
        let sealed = wire::seal_message(group_id, &key, grace.as_ref(), &signed, keys)?;
        let id = signed.id.to_hex();
        let hidden = matches!(content_type, msgs::CT_EDIT | msgs::CT_DELETE);
        let card: Option<ContactCard> = media_json.as_deref().and_then(|j| serde_json::from_str(j).ok());
        msgs::insert(
            &self.store,
            &NewMessage {
                id: id.clone(),
                chat_id: chat_id.clone(),
                wire_id: Some(sealed.id.as_hex().to_string()),
                direction: msgs::DIR_OUT.into(),
                status: msgs::STATUS_QUEUED.into(),
                content_type: content_type.into(),
                text: text.clone(),
                envelope_json: content,
                sender_pubkey: me.as_hex().to_string(),
                reply_to_id: reply_to.map(String::from),
                target_id: envelope.str_field("target").map(String::from),
                created_at,
                is_hidden: hidden,
                outbox_local_id: None,
                media_json,
            },
        )
        .await?;
        // Held for a moderator by the rules now: the others see it once
        // one approves it; I see it with the mark of waiting.
        if !hidden && s.subject_to_premod(&me) {
            msgs::set_review(&self.store, &id, msgs::REVIEW_PENDING).await?;
        }
        if !hidden {
            let card = card.filter(|_| content_type == msgs::CT_CONTACT);
            let line = match (&text, content_type, card) {
                (_, _, Some(card)) => messenger_dm::view::card_line(&card),
                (Some(t), msgs::CT_MEDIA, _) => format!("📎 {}", messenger_dm::view::preview_of(t, envelope.format())),
                (Some(t), _, _) => messenger_dm::view::preview_of(t, envelope.format()),
                (None, _, _) => format!("📎 {}", envelope.str_field("name").unwrap_or("file")),
            };
            chats::touch(&self.store, &chat_id, created_at, Some(&line), false).await?;
        }
        let view = self.dm.message(&id).await?.ok_or_else(|| MessengerError::Storage("message vanished".into()))?;
        Ok((view, Self::scoped(group_id, sealed)))
    }

    /// Tell the members that I read the group up to `at`. Signed by me like
    /// a message, sealed quietly, and kept nowhere here: it is no message of
    /// the chat. A muted member may still say it.
    pub async fn prepare_read_receipt(&self, keys: &Keys, group_id: &str, at: i64) -> Result<Outbound> {
        self.refuse_banned(group_id).await?;
        let me = me_of(keys);
        let row = repo::get(&self.store, group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        let log = self.need_log(group_id).await?;
        let s = log.state();
        if row.membership != MEMBERSHIP_JOINED || s.member(&me).is_none() {
            return Err(MessengerError::Invalid("group_not_member".into()));
        }
        let key = self.sealing_key(group_id, &log).await?;
        let signed = wire::sign_message(keys, group_id, &Envelope::receipt_read(at).encode(), self.now(), None)?;
        let grace = self.grace_key(group_id, s).await?;
        let sealed = wire::seal_note(group_id, &key, grace.as_ref(), &signed, keys)?;
        Ok(Self::scoped(group_id, sealed))
    }

    /// Tell the members I am writing (a bot answering): signed by me like
    /// a message, sealed under the ephemeral kind, kept nowhere, waking
    /// nobody. Who may not speak says nothing.
    pub async fn prepare_typing(&self, keys: &Keys, group_id: &str) -> Result<Outbound> {
        self.refuse_banned(group_id).await?;
        let me = me_of(keys);
        let row = repo::get(&self.store, group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        let log = self.need_log(group_id).await?;
        let s = log.state();
        if row.membership != MEMBERSHIP_JOINED || s.member(&me).is_none() {
            return Err(MessengerError::Invalid("group_not_member".into()));
        }
        let key = self.sealing_key(group_id, &log).await?;
        let signed = wire::sign_message(keys, group_id, &Envelope::typing(messenger_core::envelope::TYPING_TTL_SECS).encode(), self.now(), None)?;
        let grace = self.grace_key(group_id, s).await?;
        let sealed = wire::seal_typing(group_id, &key, grace.as_ref(), &signed, keys)?;
        Ok(Self::scoped(group_id, sealed))
    }

    /// Put `emoji` on a message of a group, or take mine back if it is
    /// there: the rules of `messenger_dm::reactions`, applied here at once.
    /// Who may write may react; a muted member may not. Signed by me and
    /// sealed quietly, like a read receipt, with the time it was applied
    /// here, so its echo changes nothing. Returns the chat and what to publish.
    pub async fn prepare_reaction(&self, keys: &Keys, message_id: &str, emoji: &str) -> Result<(String, Outbound)> {
        let me = me_of(keys);
        let row = msgs::get(&self.store, message_id)
            .await?
            .filter(|r| !r.is_hidden && r.content_type != msgs::CT_SYSTEM)
            .ok_or_else(|| MessengerError::Invalid("unknown message".into()))?;
        if row.deleted_at.is_some() {
            return Err(MessengerError::Invalid("message is deleted".into()));
        }
        let group_id = Self::group_of(&row.chat_id)?.to_string();
        // Before the reaction is applied here: one that never leaves must
        // not stand under the message as if it had.
        self.refuse_banned(&group_id).await?;
        let group = repo::get(&self.store, &group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        if group.membership != MEMBERSHIP_JOINED {
            return Err(MessengerError::Invalid("group_not_member".into()));
        }
        let log = self.need_log(&group_id).await?;
        let s = log.state();
        s.can_post_at(&me, self.now()).map_err(refused)?;
        let key = self.sealing_key(&group_id, &log).await?;
        let grace = self.grace_key(&group_id, s).await?;
        let (set, at) = self.dm.react_locally(&row.chat_id, &me, &row.id, emoji).await?;
        let signed = wire::sign_message(keys, &group_id, &Envelope::reaction(&row.id, emoji, set).encode(), at, None)?;
        let sealed = wire::seal_note(&group_id, &key, grace.as_ref(), &signed, keys)?;
        Ok((row.chat_id, Self::scoped(&group_id, sealed)))
    }

    /// Press the button `d` under a message of a bot in a group
    /// (platform-spec §9.7): the checks of `DmService::press_check`, and
    /// those of a reaction (a member who may write now). The press is
    /// signed by me and sealed quietly to the group, as a reaction is:
    /// the author hears it, every other member drops it. Returns the chat
    /// and what to publish; the press is recorded on the message.
    pub async fn prepare_press(&self, keys: &Keys, message_id: &str, d: &str) -> Result<(String, Outbound)> {
        let me = me_of(keys);
        let row = msgs::get(&self.store, message_id).await?.ok_or_else(|| MessengerError::Invalid("press_unknown".into()))?;
        let group_id = Self::group_of(&row.chat_id)?.to_string();
        let now = self.now();
        let state = self.dm.press_check(&row, d, now).await?;
        self.refuse_banned(&group_id).await?;
        let group = repo::get(&self.store, &group_id).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        if group.membership != MEMBERSHIP_JOINED {
            return Err(MessengerError::Invalid("group_not_member".into()));
        }
        let log = self.need_log(&group_id).await?;
        let s = log.state();
        s.can_post_at(&me, now).map_err(refused)?;
        let key = self.sealing_key(&group_id, &log).await?;
        let grace = self.grace_key(&group_id, s).await?;
        let signed = wire::sign_message(keys, &group_id, &Envelope::press(&row.id, d).encode(), now, None)?;
        let sealed = wire::seal_note(&group_id, &key, grace.as_ref(), &signed, keys)?;
        self.dm.record_press(&row.id, state, d, now).await?;
        Ok((row.chat_id, Self::scoped(&group_id, sealed)))
    }

    pub async fn prepare_text(&self, keys: &Keys, group_id: &str, text: &str, reply_to: Option<&str>) -> Result<(MessageView, Outbound)> {
        self.prepare_text_as(keys, group_id, text, TextFormat::Plain, reply_to).await
    }

    /// A text written as `format`.
    pub async fn prepare_text_as(
        &self,
        keys: &Keys,
        group_id: &str,
        text: &str,
        format: TextFormat,
        reply_to: Option<&str>,
    ) -> Result<(MessageView, Outbound)> {
        let text = text.trim();
        if text.is_empty() {
            return Err(MessengerError::Invalid("message is empty".into()));
        }
        if text.len() > messenger_dm::service::MAX_TEXT_BYTES {
            return Err(MessengerError::Invalid("message is too long".into()));
        }
        self.prepare_text_with(keys, group_id, text, format, reply_to, None).await
    }

    /// A text with the buttons of a bot under it: `kb` held to every limit
    /// (`Keyboard::checked`), refused with its code otherwise.
    pub async fn prepare_text_with(
        &self,
        keys: &Keys,
        group_id: &str,
        text: &str,
        format: TextFormat,
        reply_to: Option<&str>,
        kb: Option<&Keyboard>,
    ) -> Result<(MessageView, Outbound)> {
        let kb = kb.map(Keyboard::checked).transpose()?;
        let text = text.trim();
        if text.is_empty() {
            return Err(MessengerError::Invalid("message is empty".into()));
        }
        if text.len() > messenger_dm::service::MAX_TEXT_BYTES {
            return Err(MessengerError::Invalid("message is too long".into()));
        }
        let envelope = Envelope::text(text).with_format(format).with_kb(kb.as_ref());
        self.prepare_message(keys, group_id, envelope, msgs::CT_TEXT, Some(text.to_string()), reply_to, messenger_dm::KbState::json_of(kb)).await
    }

    /// Send a contact card to the group. The card is sent as it is: the
    /// host decides what it holds.
    pub async fn prepare_card(&self, keys: &Keys, group_id: &str, card: &ContactCard) -> Result<(MessageView, Outbound)> {
        let json = card.to_json();
        let envelope = Envelope::contact(json.clone());
        self.prepare_message(keys, group_id, envelope, msgs::CT_CONTACT, None, None, Some(json.to_string())).await
    }

    fn group_of(chat_id: &str) -> Result<&str> {
        chat_id.strip_prefix("group:").ok_or_else(|| MessengerError::Invalid("not a group message".into()))
    }

    /// Change the text of my own message into plain text.
    pub async fn prepare_edit(&self, keys: &Keys, message_id: &str, text: &str) -> Result<(MessageView, String, Outbound)> {
        self.prepare_edit_as(keys, message_id, text, TextFormat::Plain).await
    }

    /// Change the text of my own message and how it is written.
    pub async fn prepare_edit_as(&self, keys: &Keys, message_id: &str, text: &str, format: TextFormat) -> Result<(MessageView, String, Outbound)> {
        self.prepare_edit_with(keys, message_id, text, format, None).await
    }

    /// Change the text of my own message and its buttons: `kb` replaces
    /// the keyboard, none takes it away.
    pub async fn prepare_edit_with(
        &self,
        keys: &Keys,
        message_id: &str,
        text: &str,
        format: TextFormat,
        kb: Option<&Keyboard>,
    ) -> Result<(MessageView, String, Outbound)> {
        let kb = kb.map(Keyboard::checked).transpose()?;
        let me = me_of(keys);
        let text = text.trim();
        if text.is_empty() || text.len() > messenger_dm::service::MAX_TEXT_BYTES {
            return Err(MessengerError::Invalid("message is empty or too long".into()));
        }
        let row = msgs::get(&self.store, message_id).await?.filter(|r| !r.is_hidden).ok_or_else(|| MessengerError::Invalid("unknown message".into()))?;
        if row.sender_pubkey != me.as_hex() || row.deleted_at.is_some() || !messenger_dm::service::editable_row(&row) {
            return Err(MessengerError::Invalid("only your own text messages and captions can be edited".into()));
        }
        let group_id = Self::group_of(&row.chat_id)?.to_string();
        let edit = Envelope::edit(message_id, text).with_format(format).with_kb(kb.as_ref());
        let (hidden, out) = self.prepare_message(keys, &group_id, edit, msgs::CT_EDIT, None, None, None).await?;
        msgs::set_text(&self.store, message_id, text, format, hidden.created_at).await?;
        self.dm.edit_keyboard(message_id, kb).await?;
        // A new version: an approval of the old one no longer holds.
        let log = self.need_log(&group_id).await?;
        self.after_edit(&group_id, &log, &row, hidden.created_at).await?;
        chats::recompute_last(&self.store, &row.chat_id).await?;
        let view = self.dm.message(message_id).await?.ok_or_else(|| MessengerError::Storage("message vanished".into()))?;
        Ok((view, hidden.id, out))
    }

    /// Remove a message for everyone: my own, or as a moderator.
    pub async fn prepare_delete(&self, keys: &Keys, message_id: &str) -> Result<(String, String, Outbound)> {
        let me = me_of(keys);
        let row = msgs::get(&self.store, message_id).await?.filter(|r| !r.is_hidden).ok_or_else(|| MessengerError::Invalid("unknown message".into()))?;
        if row.deleted_at.is_some() || row.content_type == msgs::CT_SYSTEM {
            return Err(MessengerError::Invalid("nothing to delete".into()));
        }
        let group_id = Self::group_of(&row.chat_id)?.to_string();
        let author = PubKey::parse(&row.sender_pubkey).ok_or_else(|| MessengerError::Storage("bad author".into()))?;
        if !self.need_log(&group_id).await?.state().can_delete_message(&me, &author) {
            return Err(MessengerError::Invalid("group_not_permitted".into()));
        }
        let (hidden, out) = self.prepare_message(keys, &group_id, Envelope::delete(message_id), msgs::CT_DELETE, None, None, None).await?;
        msgs::mark_deleted(&self.store, message_id, hidden.created_at).await?;
        chats::recompute_last(&self.store, &row.chat_id).await?;
        Ok((row.chat_id, hidden.id, out))
    }
}

/// Newest `created_at` in the log: my next operation is dated after it,
/// so people see events in the order they happened.
fn before_time(log: &OpLog) -> i64 {
    log.ordered().map(|o| o.created_at).max().unwrap_or(0)
}

#[cfg(test)]
mod call_note_tests {
    use super::*;
    use async_trait::async_trait;
    use messenger_contacts::{ContactService, ProfileService};
    use messenger_core::inbound::Envelope as WireEnvelope;
    use messenger_core::{Context, EventSource, GroupInbound, Timestamp};
    use std::sync::atomic::{AtomicI64, Ordering};
    use zeroize::Zeroizing;

    struct TestClock(AtomicI64);
    impl Clock for TestClock {
        fn now(&self) -> Timestamp {
            Timestamp(self.0.load(Ordering::SeqCst))
        }
    }

    #[derive(Default)]
    struct Secrets(std::sync::Mutex<HashMap<String, Vec<u8>>>);
    #[async_trait]
    impl SecretStore for Secrets {
        async fn get(&self, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
            Ok(self.0.lock().unwrap().get(key).cloned().map(Zeroizing::new))
        }
        async fn put(&self, key: &str, value: &[u8]) -> Result<()> {
            self.0.lock().unwrap().insert(key.into(), value.to_vec());
            Ok(())
        }
        async fn delete(&self, key: &str) -> Result<()> {
            self.0.lock().unwrap().remove(key);
            Ok(())
        }
        async fn is_unlocked(&self) -> bool {
            true
        }
    }

    #[derive(Default)]
    struct Sink(std::sync::Mutex<Vec<(String, String, String, bool)>>);
    #[async_trait]
    impl GroupCallSink for Sink {
        async fn on_group_call(&self, group_id: &str, author: &PubKey, envelope: &Envelope, _created_at: i64, historical: bool) {
            self.0.lock().unwrap().push((group_id.into(), author.as_hex().into(), envelope.t.clone(), historical));
        }
    }

    #[tokio::test]
    async fn a_word_of_a_call_is_sealed_quietly_and_goes_to_the_sink_not_the_chat() {
        let clock = Arc::new(TestClock(AtomicI64::new(2_000)));
        let store = Store::open_in_memory().await.unwrap();
        let profiles = ProfileService::new(store.clone());
        let contacts = ContactService::new(store.clone(), profiles.clone());
        let dm = DmService::new(store.clone(), contacts, profiles, clock.clone());
        let keys = Keys::generate();
        dm.set_signer(Some(keys.clone()));
        let svc = GroupService::new(store, Arc::new(Secrets::default()), clock.clone(), dm.clone());
        let sink = Arc::new(Sink::default());
        svc.set_call_sink(Some(sink.clone()));
        let (view, _) = svc.create(&keys, GroupKind::Private, "Team", "", true, &RelayUrl::parse("wss://relay.example").unwrap()).await.unwrap();
        let me = me_of(&keys);
        assert_eq!(svc.members_of(&view.id, &me).await.unwrap(), vec![me.clone()]);
        assert!(svc.members_of("nope", &me).await.is_err());

        assert!(svc.prepare_call_note(&keys, &view.id, &Envelope::text("hi")).await.is_err(), "only a word of a call");
        let note = Envelope::call_join(&"ab".repeat(16), 3);
        let out = svc.prepare_call_note(&keys, &view.id, &note).await.unwrap();
        let Outbound::PublishScoped { scope: Scope::Group { id }, event } = &out else { panic!("{out:?}") };
        assert_eq!(id, &view.id);
        let ev: Event = serde_json::from_value(event.json.clone()).unwrap();
        assert!(ev.tags.iter().any(|t| t.kind() == "silent"), "quiet: it wakes nobody");
        assert!(!event.json.to_string().contains("call.join"), "sealed");

        // Delivered as the relay would: the sink hears it, the chat does not.
        let tag = |name: &str| ev.tags.iter().filter(|t| t.kind() == name).filter_map(|t| t.as_slice().get(1)).next().cloned();
        let url = RelayUrl::parse("wss://relay.example").unwrap();
        let msg = GroupInbound {
            envelope: WireEnvelope { wire_id: event.id.clone(), source: EventSource::Relay { url }, wire_created_at: Timestamp(2_000) },
            group_id: tag("h").unwrap(),
            sender: PubKey::parse(&ev.pubkey.to_hex()).unwrap(),
            created_at: Timestamp(ev.created_at.as_secs() as i64),
            kind: 9,
            key_id: tag("k"),
            ciphertext: ev.content.clone(),
            reply_to: None,
        };
        let ctx = Context { my_pubkey: me.clone(), session_started_at: Timestamp(1_000), clock: clock.clone() };
        let outcome = svc.on_event(&keys, msg, &ctx).await.unwrap();
        assert!(outcome.events.is_empty() && outcome.publish.is_empty(), "{outcome:?}");
        assert_eq!(*sink.0.lock().unwrap(), vec![(view.id.clone(), me.as_hex().to_string(), "call.join".to_string(), false)]);
        let messages = dm.messages(&repo::group_chat_id(&view.id), None, 50).await.unwrap();
        assert!(messages.iter().all(|m| m.content_type != "text" && m.text.as_deref() != Some("call")), "no line of it: {messages:?}");
    }
}
