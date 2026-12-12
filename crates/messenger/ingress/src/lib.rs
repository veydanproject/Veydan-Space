// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Ingress: the seam between transport and handlers.
//!
//! ```text
//! RawEvent ─▶ dedup (msg_events_raw) ─▶ classify ─▶ Inbound ─▶ Dispatcher ─▶ Handler ─▶ Effects
//! ```
//!
//! - `classify`: signature check, unwrap of gift wraps, mapping of kinds to
//!   `Inbound` families. Never panics, never errors: anything it cannot
//!   place becomes `Inbound::Ignored { reason }`.
//! - `dispatch`: routes `Inbound` to the registered handler with the
//!   ordering rules (one DM peer at a time, historical/live flag) and runs
//!   the returned effects through an `EffectSink`.
//! - `outbox`: persistent queue of `Outbound` requests with backoff; a retry
//!   republishes the same signed event, or what the runtime sealed anew in
//!   its place (`Reseal`).
//! - `filters`: the relay filters the runtime subscribes with.
//! - `push_inbox`: events the push handler showed, left for the app.
//! - `r#loop`: `IngressLoop`, the task that ties the above to a transport;
//!   `Ingress`, its steps, which the archive of the conversation feeds too.

pub mod classify;
pub mod dispatch;
pub mod earlier;
pub mod filters;
pub mod outbox;
pub mod push_inbox;
pub mod r#loop;
pub mod typing;

pub use classify::{classify, classify_noting_earlier, classify_sealed, Classified};
pub use dispatch::{Dispatcher, EffectSink, Fanout};
pub use outbox::{Outbox, Reseal};
pub use r#loop::{is_transient, Ingress, IngressLoop, IngressStats, Kept, KeptSink, Processed, Retried, TRANSIENT_KINDS};
