// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Everything that arrived from the network, already validated and
//! classified. Produced by `messenger-ingress`, consumed by handlers.
//!
//! Adding a message family means adding a variant here and a handler for it;
//! nothing else changes. Variants that no handler claims yet are still
//! present so the dispatcher can log them as `Ignored` with a reason.

use crate::types::{EventId, EventSource, PubKey, RelayUrl, Timestamp};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "family", rename_all = "snake_case")]
pub enum Inbound {
    Dm(DmInbound),
    Group(GroupInbound),
    /// Reserved for public channels / feed. Not implemented in alpha.
    Channel(ChannelInbound),
    Meta(MetaInbound),
    Ignored { kind: u16, reason: String },
}

tokio::task_local! {
    /// Set while a gift wrap that waited for the post-quantum secret of
    /// the account goes through its handler ([`as_waited`]): how many of
    /// its kind landed as messages not read yet.
    static WAITED: std::sync::Arc<std::sync::atomic::AtomicU64>;
}

/// `work` as the handling of a gift wrap that waited for the post-quantum
/// secret of the account on this device (`msg_pq_pending`) and opens only
/// now. It came while the device could not read it, so what it brings is
/// history to everything that tells live from old (no ring, no receipt
/// of «just now») and yet news to the person: a handler asks [`waited`]
/// and counts an incoming message as not read whatever its date, and says
/// so with [`waited_landed`], which `landed` adds up.
pub async fn as_waited<T>(landed: std::sync::Arc<std::sync::atomic::AtomicU64>, work: impl std::future::Future<Output = T>) -> T {
    WAITED.scope(landed, work).await
}

/// Whether the caller handles a wrap that waited ([`as_waited`]).
pub fn waited() -> bool {
    WAITED.try_with(|_| ()).is_ok()
}

/// A message of a wrap that waited landed as one not read yet. Nothing
/// outside [`as_waited`].
pub fn waited_landed() {
    let _ = WAITED.try_with(|landed| landed.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
}

tokio::task_local! {
    /// Set while an event goes through its handler under the gate of the
    /// ingress ([`as_gated`]).
    static GATED: ();
}

/// `work` as the handling of one inbound event under the gate of the
/// ingress: events go through one at a time, so whatever `work` waits for
/// every other event waits for too. Nothing in it may wait for a relay —
/// whoever could asks [`gated`] and does not; what needs such an answer
/// (a note to my own devices on a device that does not know the key of
/// its account yet) is handed out of the handler and built outside it.
pub async fn as_gated<T>(work: impl std::future::Future<Output = T>) -> T {
    GATED.scope((), work).await
}

/// Whether the caller runs under the gate of the ingress ([`as_gated`]).
/// A task it spawns does not.
pub fn gated() -> bool {
    GATED.try_with(|_| ()).is_ok()
}

impl Inbound {
    pub fn ignored(kind: u16, reason: impl Into<String>) -> Self {
        Self::Ignored { kind, reason: reason.into() }
    }

    /// Family name for logs and metrics.
    pub fn family(&self) -> &'static str {
        match self {
            Self::Dm(_) => "dm",
            Self::Group(_) => "group",
            Self::Channel(_) => "channel",
            Self::Meta(_) => "meta",
            Self::Ignored { .. } => "ignored",
        }
    }
}

/// Common envelope facts shared by every family.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Envelope {
    /// Id of the outer (wire) event — what relays and dedup see.
    pub wire_id: EventId,
    pub source: EventSource,
    /// `created_at` of the outer event.
    pub wire_created_at: Timestamp,
}

/// A NIP-17 direct message after unwrapping. `content` is the decrypted
/// application envelope (`{"v","t",…}`); parsing it is the DM handler's job.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DmInbound {
    pub envelope: Envelope,
    /// Stable inner-rumor id — the same on every copy of the message.
    pub rumor_id: EventId,
    pub sender: PubKey,
    pub recipients: Vec<PubKey>,
    /// `created_at` of the rumor: the application-controlled message time.
    pub created_at: Timestamp,
    pub content: String,
    pub reply_to: Option<EventId>,
    /// Kind of the rumor: 14 for a message, `KIND_OWN_RUMOR` for a note
    /// from one of my devices to the others, `KIND_PEER_NOTE_RUMOR` for a
    /// note from a peer that is not a message.
    #[serde(default = "dm_rumor_kind")]
    pub rumor_kind: u16,
    /// The server id of the rumor's `srv` tag (`envelope::TAG_SERVER`): the
    /// sender's word that it belongs to the private chat on that server.
    /// `None` on a rumor of the home chat and of other clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srv: Option<String>,
    /// The gift wrap that brought the rumor was the hybrid one
    /// (`messenger_giftwrap::Opened::hybrid`): known of a wrap the ingress
    /// opened, false for anything else. Never serialized: the archive
    /// keeps the rumor as it kept it before, and a rumor read again from
    /// it (`EventSource::Archive`) says nothing of how its wrap came.
    #[serde(skip)]
    pub hybrid: bool,
}

fn dm_rumor_kind() -> u16 {
    14
}

/// A group event (kind 9 or its companions). Content is still ciphertext:
/// the group handler owns the key lookup.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroupInbound {
    pub envelope: Envelope,
    pub group_id: String,
    pub sender: PubKey,
    pub created_at: Timestamp,
    pub kind: u16,
    /// Which group key encrypts the content (tag `k`).
    pub key_id: Option<String>,
    pub ciphertext: String,
    pub reply_to: Option<EventId>,
}

/// Placeholder for channel/feed events. Carried through untouched.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChannelInbound {
    pub envelope: Envelope,
    pub kind: u16,
}

/// Public metadata events that need no decryption.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "meta", rename_all = "snake_case")]
pub enum MetaInbound {
    Profile { author: PubKey, created_at: Timestamp, content: String },
    Follows { author: PubKey, created_at: Timestamp, follows: Vec<PubKey> },
    /// `via`: the relay the list came by, when known; a list heard on a
    /// private server's relay is that server's (internal/messenger-wire.md,
    /// «Частный чат»), never the home one.
    RelayList {
        author: PubKey,
        created_at: Timestamp,
        relays: Vec<(String, Option<String>)>,
        #[serde(default)]
        via: Option<RelayUrl>,
    },
    /// NIP-17 inbox relay list (kind 10050): where to deliver DMs to `author`.
    DmRelays {
        author: PubKey,
        created_at: Timestamp,
        relays: Vec<String>,
        #[serde(default)]
        via: Option<RelayUrl>,
    },
    /// A presence beat (kind 30315, `d = veydan`). `author` is a presence
    /// key, not a user: only the presence handler knows whose it is.
    /// `expires_at` is the NIP-40 `expiration` tag, when it parses.
    Presence { author: PubKey, created_at: Timestamp, expires_at: Option<Timestamp> },
    /// A focus event (kind 30315, `d = veydan-focus`): which chat one of my
    /// devices is in, sealed. `author` is a focus key; `content` is as the
    /// relay has it, and only the presence crate, with my focus keys, opens
    /// it. `id` tells the copy of this device's own from another device's.
    Focus { author: PubKey, id: EventId, created_at: Timestamp, expires_at: Option<Timestamp>, content: String },
    /// One event of the snapshot of my relations (kind 30078 signed by my
    /// key, `d` of `crate::relations`): the header (`page` 0) or a page.
    /// `content` is as the relay has it, NIP-44 to myself; only the DM
    /// service, with the keys, reads it. `id` tells a revision of another
    /// device from the echo of my own.
    Relations { author: PubKey, id: EventId, created_at: Timestamp, page: usize, content: String },
    /// The key record of an account (kind 10390, `crate::pqkey`), checked
    /// for its signature and nothing more: `content` is as the relay has
    /// it, and only the runtime reads it (`veydan_pq::KeyRecord::parse`).
    PqKey { author: PubKey, id: EventId, created_at: Timestamp, content: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_carries_kind_and_reason() {
        let i = Inbound::ignored(1234, "no handler");
        assert_eq!(i.family(), "ignored");
        match i {
            Inbound::Ignored { kind, reason } => {
                assert_eq!(kind, 1234);
                assert_eq!(reason, "no handler");
            }
            _ => panic!("expected Ignored"),
        }
    }

    #[test]
    fn inbound_is_serializable_for_ui_and_logs() {
        let i = Inbound::ignored(1, "x");
        let s = serde_json::to_string(&i).unwrap();
        assert!(s.contains("\"family\":\"ignored\""));
        let back: Inbound = serde_json::from_str(&s).unwrap();
        assert_eq!(back.family(), "ignored");
    }
}
