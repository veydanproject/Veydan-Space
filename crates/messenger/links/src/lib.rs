// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Links of the messenger.
//!
//! Every internal link is `veydan://<type>/<id>?<parameters>`, and this
//! crate is the only place that knows how such a text is taken apart and
//! put together. What a link of a given type means is decided by whoever
//! owns the type: a contact needs nothing but its key and lives here, a
//! group carries a secret and lives with the groups.
//!
//! - `uri`: the grammar.
//! - `kind`: the types of links there are.
//! - `contact`: the link of a person.
//! - `bridge`: the link of a VLink bridge to the project's servers (`veydan://vlink/…`).
//! - `call_node`: the link of a private call node with an invitation to it (`veydan://call-node/…`).
//! - `recover`: the link to a trusted person of a request of recovery (`veydan://recover/…`).
//! - `server`: the card of a server (`veydan://server/…`), alone or riding on the link of a person or a group (`srv=`).
//! - `web`: a sign-in to the web cabinet of Veydan Cloud (`veydan://web/…`).
//! - `channel`: the link of a channel of a community (`veydan://channel/…`), grammar only.
//! - `outside`: what a link the system hands to the app may be.
//! - `qr`: a link as the picture of a QR code, the same on every screen.
//! - `error`: refusals, as stable codes.
//!
//! Everything in this crate is pure: no network, no storage, no clock.

pub mod bridge;
pub mod call_node;
pub mod channel;
pub mod contact;
pub mod error;
pub mod kind;
pub mod outside;
pub mod qr;
pub mod recover;
pub mod server;
pub mod uri;
pub mod web;

pub use bridge::BridgeLink;
pub use call_node::CallNodeLink;
pub use channel::ChannelLink;
pub use contact::{contact_link, is_invite_secret, ContactLink, INVITE_LINK_CHARS};
pub use error::LinkError;
pub use kind::LinkType;
pub use outside::{from_outside, SCANNER_ONLY};
pub use recover::RecoverLink;
pub use server::{server_id, Access, ServerLink};
pub use uri::{Uri, UriBuilder, MAX_LINK_LEN, SCHEME};
pub use web::{is_web_id, WebLink};
