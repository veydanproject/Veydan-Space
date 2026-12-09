// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What a push is about, worked out on the phone.
//!
//! A push server sees only the outside of an event. The phone has the keys
//! and the messenger's database, so it is the phone that says who wrote,
//! what, and in which chat, and whether that chat is to be quiet. This
//! crate is that: an event in, a notice out, nothing written to the
//! database. The one thing it leaves is the event of a message it showed,
//! sealed as it came, for the app to take (`messenger_ingress::push_inbox`).
//!
//! It runs where the app does not: in a process a push started, with no
//! window and no runtime. So it opens the database read-only, takes the
//! keys as a bundle the app exported, and uses no network but a short
//! question to a relay when the push could not carry the event, and one to
//! my relays of whether another device of mine is reading the chat
//! ([`focus`]).

pub mod bundle;
pub mod describe;
pub mod fetch;
pub mod focus;
pub mod live;
pub mod net;
pub mod notice;
pub mod push;
pub mod sealed;
pub mod settings;

pub use bundle::{GroupKeyEntry, KeyBundle, PQ_STATE_WAIT};
pub use sealed::{is_sealed, unseal_as, Unsealed};
pub use describe::{call_over, describe, describe_as, describe_on_phone, invite_expired, invite_times, CALL_INVITE_TTL_SECS};
pub use live::{live, Face};
pub use notice::{Body, CallEnd, CallNotice, ChatKind, LinkKind, Notice, Outcome, Plain, Reason};
pub use push::{PushData, PushKind};
pub use settings::{Content, DesktopSettings, Settings, LOCKSCREEN_HIDDEN_BY_DEFAULT};
