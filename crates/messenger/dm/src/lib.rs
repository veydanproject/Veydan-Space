// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Direct messages.
//!
//! - `wrap`: rumor (kind 14) → seal → gift wrap for the peer plus a
//!   self-copy, with an application-controlled `created_at`.
//! - `service`: chats and messages (send, edit, delete, read state,
//!   statuses). Returns `Outbound`s; it never talks to relays.
//! - `handler`: `DmHandler` (`Inbound::Dm`) and `DmRoutesHandler`
//!   (inbox relay lists from `Inbound::Meta`).
//! - `own`: notes between my devices (read chats, messages removed for me,
//!   the emoji I use most, the epoch of my presence key, my phone and the
//!   phones my contacts sent me; the widths of the panes in
//!   `ui_prefs`).
//! - `notes`: notes between me and a peer (delivery and read receipts,
//!   reactions, presence keys).
//! - `reactions`: reactions on messages, the limits, and making one.
//! - `cards`: contact cards sent and received as messages.
//! - `botcard`: the cards of the pinned bot of Veydan Cloud in its chat.
//! - `requests`: the queue of requests of strangers, its term and size, and
//!   whom I take messages from.
//! - `snapshot`: the list of my relations as my devices publish it on my
//!   relays and read it before anything else.
//! - `view`: what the host shows; `body`: what a notification tells of a message.

pub mod body;
pub mod botcard;
pub mod cards;
pub mod handler;
/// Invitations to write to me without a request, and the budget of
/// guesses at them.
pub mod invites;
/// The buttons of a bot under a message: what a row keeps, a press of
/// mine and a press heard.
pub mod keyboard;
pub mod media;
pub mod notes;
/// Who a direct chat is with, and on which server it lives.
pub mod peer;
pub mod own;
pub mod reactions;
pub mod relations;
pub mod relationship;
/// The queue of requests of strangers, its term and size, and whom I take
/// messages from.
pub mod requests;
pub mod service;
/// The list of my relations first: its snapshot on my relays.
pub mod snapshot;
pub mod view;
pub mod pushtags;
/// Whose post-quantum keys this device knows, as the wraps ask it.
pub mod pq;
/// A copy of a message queued under NIP-44, sealed anew once the key of
/// its receiver is here (`DmService::reseal_queued`).
mod reseal;
pub mod wrap;
/// How wide I made the panes of the app, the same on every computer of mine.
pub mod ui_prefs;
/// Notes to a key that is not a contact (the linking of devices).
pub mod keynotes;

pub use notes::{presence_proof, presence_proof_ok, KEY_READ_RECEIPTS, RECEIPT_WINDOW_SECS, UI_EVENT_PRESENCE_KEYS_CHANGED};
pub use ui_prefs::{UiPrefs, UI_EVENT_UI_PREFS_UPDATED};
pub use own::{
    PresenceState, KEY_PRESENCE, KEY_PRESENCE_DEVICES_TOLD, KEY_PRESENCE_EPOCH, KEY_PRESENCE_SINCE, UI_EVENT_CHAT_READ, UI_EVENT_CHAT_RECEIPT,
    UI_EVENT_CONTACT_PRIVATE_UPDATED, UI_EVENT_EMOJI_UPDATED, UI_EVENT_OWN_PRIVATE_UPDATED, UI_EVENT_PRESENCE_EPOCH_CHANGED,
};
pub use reactions::{PreparedReaction, Refusal, MAX_DISTINCT_PER_MESSAGE, MAX_MINE_PER_MESSAGE};
pub use botcard::{BotCard, UI_EVENT_BOT_CARD};
pub use handler::{DmHandler, DmRoutesHandler, UI_EVENT_CHATS_UPDATED, UI_EVENT_DM_MESSAGE, UI_EVENT_DM_UPDATED};
pub use invites::{Invite, InviteKind, InviteNew, UI_EVENT_DM_INVITE_PAUSED};
pub use relations::{contacts_updated, ActionResult, RelationView, UI_EVENT_DM_RELATIONSHIP};
pub use relationship::{Action, DmFrom, InboundKind, MAX_REQUEST_CHARS};
pub use requests::{DmSettings, RequestView, DEFAULT_KEEP_DAYS, KEY_DM_FROM, KEY_KEEP_DAYS, MAX_REQUESTS, UI_EVENT_DM_REQUEST};
pub use snapshot::{Applied as RelationsApplied, Known as RelationsKnown, Piece as RelationsPiece};
pub use service::{DmService, Prepared, UI_EVENT_PQ_PEER_SEAL};
pub use peer::{to_my_devices, DmPeer};
pub use pq::{Ask, PqDirectory, OWN_KEY_UNKNOWN, PEER_KEY_UNKNOWN};
pub use wrap::SealTo;
pub use cards::StoredCard;
pub use view::{CardView, ChatView, MessageView, ReactionView};
pub use keyboard::{KbState, PreparedPress, Pressed, PRESS_TTL_SECS, UI_EVENT_DM_PRESS};
