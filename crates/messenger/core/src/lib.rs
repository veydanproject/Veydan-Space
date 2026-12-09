// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Messenger contract crate.
//!
//! This is the only crate every other messenger crate may share. It holds:
//!
//! - `types` — identifiers and primitives (`PubKey`, `EventId`, `RelayUrl`, …)
//! - `inbound` / `outbound` — the single seam between transport and the
//!   per-type handlers (`enum Inbound`, `enum Outbound`)
//! - `traits` — `Transport`, `SecretStore`, `Clock`, `Handler`, `Effect`
//! - `config` — `MessengerConfig` (paths and switches passed in by the host)
//! - `error` — `MessengerError`
//! - `emoji` — what may be sent as a reaction
//! - `presence` — the kind and `d` tag of a presence beat
//! - `relations` — the kind and `d` tags of the snapshot of my relations
//! - `pqkey` — the kind of the key record of an account (post-quantum key)
//!
//! Rules (internal/messenger-spec.md §4.2): no Tauri, no application code, no
//! protocol crates beyond plain types. Handlers never see relays; transport
//! never sees message types.

pub mod config;
pub mod emoji;
pub mod envelope;
pub mod error;
pub mod inbound;
pub mod keyboard;
pub mod outbound;
pub mod pqkey;
pub mod presence;
pub mod relations;
pub mod traits;
pub mod types;

pub use config::MessengerConfig;
pub use envelope::{Envelope, Forwarded, TextFormat};
pub use error::{MessengerError, Result};
pub use keyboard::{Button, ButtonStyle, KbError, Keyboard};
pub use inbound::{ChannelInbound, DmInbound, GroupInbound, Inbound, MetaInbound};
pub use outbound::{Outbound, Scope, SyncItem};
pub use traits::{Ack, Body, Clock, Context, Effect, Handler, LinkKind, Notice, SecretStore, Transport};
pub use types::{EventId, EventSource, PubKey, RawEvent, RelayUrl, SubId, Timestamp};

/// Messenger core version, reported by the runtime `status()`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
