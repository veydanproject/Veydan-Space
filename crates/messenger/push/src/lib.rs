// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Client of a push server (VPush).
//!
//! A push server watches relays for the user and wakes the phone when
//! something arrives. This crate is how the messenger talks to one: what is
//! said ([`dto`]), how a request proves who is asking ([`nip98`]), and the
//! requests themselves ([`client`]).
//!
//! The server is somebody's server. Nothing is sent to it that it does not
//! need: no keys of relays, no contacts, no message. What it does learn is
//! which relays and groups to watch, and what the user calls the groups.

pub mod client;
pub mod dto;
/// NIP-98 lives in `messenger-http`: the access API of a private server signs
/// the same way.
pub use messenger_http::nip98;

pub use client::{PushError, VpushClient};
pub use dto::*;
