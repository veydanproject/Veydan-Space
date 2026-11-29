// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Everything a handler wants the transport to do. The transport never
//! inspects event content; it only routes by the variant and the scope.

use crate::types::{EventId, PubKey, RelayUrl, SubId, Timestamp};
use serde::{Deserialize, Serialize};

/// Routing scope for scoped publish/subscribe/sync (internal/messenger-wire.md,
/// «Серверы»). Nothing reaches a private server unless its scope names it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum Scope {
    /// The home set: the enabled relays of no private server.
    Own,
    /// The relays of the group's server. The runtime resolves it before
    /// the pool (`Server` for a group of a private server, `Own` for one of
    /// the home set); the stored request keeps the group, which the outbox
    /// reads.
    Group { id: String },
    Channel { id: String },
    /// Exactly the relays of one server (`msg_servers.id`).
    Server { id: String },
}

/// A signed event ready for the wire. Stage 0 keeps it as JSON; stage 2 swaps
/// the payload for the transport crate's typed event.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WireEvent {
    pub id: EventId,
    pub json: serde_json::Value,
}

/// Relay-side filter. Mirrors NIP-01 REQ semantics; kept as JSON so the
/// contract does not depend on a protocol crate.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Filter(pub serde_json::Value);

/// One locally known event for reconciliation: Negentropy compares
/// `(created_at, id)` pairs, so the timestamp must be the wire `created_at`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncItem {
    pub id: EventId,
    pub created_at: Timestamp,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Outbound {
    /// Deliver to a peer's inbox relays (resolved by transport), with hints
    /// the handler already knows about.
    PublishToInbox { recipient: PubKey, event: WireEvent, hint_relays: Vec<RelayUrl> },
    /// Publish to the user's own relays (self-copies, profile, lists).
    PublishOwn { event: WireEvent },
    PublishScoped { scope: Scope, event: WireEvent },
    Subscribe { id: SubId, filter: Filter, scope: Scope },
    Unsubscribe { id: SubId },
    /// History reconciliation: Negentropy (NIP-77) against `local` when the
    /// relay supports it, otherwise a plain bounded REQ. Events found this
    /// way arrive on the event stream with `EventSource::Sync`. The ack's
    /// `accepted_by`: the relays that answered.
    Sync { scope: Scope, filter: Filter, local: Vec<SyncItem> },
}
