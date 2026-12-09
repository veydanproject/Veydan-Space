// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Groups.
//!
//! There is no server that owns a group. The group is a log of operations,
//! each made by a member who was allowed to make it, and every device
//! computes the same state from the same set of operations, whatever
//! order they arrived in.
//!
//! - `roles`: owner, admin, moderator, member, and what each may do.
//! - `op`: operations and their identity.
//! - `state`: the state of a group and how one operation changes it.
//! - `schedule`: the hours a group is open for posting, on the clock of a
//!   named time zone.
//! - `marks`: the marks of moderation (hide, unhide, approve, reject),
//!   whether one is in force by the journal now, and what the marks about
//!   one message add up to.
//! - `pages`: the key envelopes of an operation too large for one event,
//!   cut into pages the operation names.
//! - `log`: the set of operations of a group, its linear order, the
//!   resulting state, and whether the current key can still be trusted.
//! - `pq`: the post-quantum care of the key of a private group: hybrid
//!   envelopes, the mark «группа защищена», the request of a key that
//!   never came.
//!
//! Everything in this crate is pure: no network, no storage, no clock.
//! Signatures are checked where operations enter (the wire layer); here an
//! operation's `author` is already known to be genuine.

pub mod keys;
pub mod log;
pub mod marks;
pub mod media;
pub mod moderation;
pub mod op;
pub mod pages;
pub mod pq;
pub mod qr;
pub mod roles;
pub mod schedule;
pub mod handler;
pub mod inbound;
#[cfg(test)]
mod scenarios;
pub mod service;
pub mod state;
pub mod vault;
pub mod wire;

pub use keys::{GroupKey, GroupLink, LinkSecret};
pub use log::{Insert, KeyStatus, OpLog};
pub use op::{GroupKind, JoinProof, KeyId, Op, OpBody, OpId, PageRef, PostMode, Premod, Schedule, OP_VERSION};
pub use roles::{permits, Action, Role};
pub use handler::{GroupDmHandler, GroupHandler, GroupPqKeyHandler, Signal, Signals};
pub use pq::{GroupPq, GroupPqView, UI_EVENT_GROUP_PQ};
pub use service::{GroupCallSink, GroupService, GroupView, InviteView, JoinRequestView, JournalHeal, KeyView, MemberView, Outcome, UI_EVENT_GROUP_PRESS};
pub use marks::{ModNote, Review, REASON_SPAM};
pub use moderation::{LogLine, QueueLine, UI_EVENT_GROUP_MODERATION, UI_EVENT_GROUP_QUEUE};
pub use schedule::{Status as ScheduleStatus, UnknownTz};
pub use state::{Closed, GroupState, Member, Rejection, ReplacedKey};
