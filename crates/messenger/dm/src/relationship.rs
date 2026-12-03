// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The DM relationship matrix as pure functions.
//!
//! There is no server that knows "A and B are contacts". Each device keeps
//! four independent facts about a peer and derives everything else:
//!
//! - `my_contact`: what I decided (none / approved / declined / expired)
//! - `blocked`: my block (the only block flag)
//! - `peer_signal`: the last will of the peer, learned from control
//!   messages; cleared locally when I decline, remove or re-request
//! - `was_ever_mutual`: both were approved at some point
//! - `decided_at`: when I last decided (my clock), so that a copy of a
//!   decision from another device applies only when it is newer
//!
//! No transition table: each fact changes on its own, and the screen mode,
//! the inbound decision and the outbound permission are computed. Nothing
//! here touches storage or the network.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MyContact {
    None,
    Approved,
    Declined,
    /// Their request ran out by its term (a setting of mine): nothing of
    /// theirs comes through until I add them myself. A request pushed out
    /// of a full queue is not shut so (`DmService::cap_requests`).
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerSignal {
    None,
    Approved,
    Blocked,
    Left,
    Declined,
    Revoked,
}

macro_rules! str_enum {
    ($t:ty { $($v:ident => $s:literal),+ $(,)? }) => {
        impl $t {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$v => $s),+ }
            }
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($s => Some(Self::$v),)+ _ => None }
            }
        }
    };
}

str_enum!(MyContact { None => "none", Approved => "approved", Declined => "declined", Expired => "expired" });
str_enum!(PeerSignal {
    None => "none", Approved => "approved", Blocked => "blocked",
    Left => "left", Declined => "declined", Revoked => "revoked",
});

/// Control actions carried in `{"t":"control","action":…}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    Accept,
    Decline,
    Block,
    Unblock,
    ContactRemoved,
    RequestCancelled,
}

str_enum!(Signal {
    Accept => "dm_accept", Decline => "dm_decline", Block => "dm_block", Unblock => "dm_unblock",
    ContactRemoved => "contact_removed", RequestCancelled => "request_cancelled",
});

impl Signal {
    /// From the peer, it closes the current episode (a no, a removal, a
    /// withdrawn request): what they write after it is a new request.
    pub fn ends_episode(self) -> bool {
        matches!(self, Signal::Decline | Signal::ContactRemoved | Signal::RequestCancelled)
    }

    /// From me (another device of mine), it closes the episode: a removal
    /// or a withdrawal, also the one that ends an unblock of a stranger.
    /// Not my no: the peer I declined gets no further message through.
    pub fn ends_episode_for_me(self) -> bool {
        matches!(self, Signal::ContactRemoved | Signal::RequestCancelled)
    }
}

/// How far ahead of my clock a request floor may go. The floor is in the
/// peer's clock, so an honest skew is allowed; a far-future time is not,
/// or a row dated in the future would fall behind the floor and one forged
/// time would lift the one-message limit for good.
pub const FLOOR_SKEW_SECS: i64 = 300;

/// The request floor raised toward `candidate` (the time of a stored
/// message of the peer, never a bare signal time), capped at my clock plus
/// the skew. It never goes down.
pub fn raise_floor(floor: i64, candidate: i64, now: i64) -> i64 {
    floor.max(candidate.min(now.saturating_add(FLOOR_SKEW_SECS)))
}

/// The floor once a message of the peer dated `at` is stored, while the end
/// of an episode at `pending` waits for one (the peer ended it before any
/// message of it was stored here; 0 = none waits). A message dated before
/// that end belonged to it: the floor goes up to the message. A newer one
/// is the next request and leaves the floor. Either way the wait is over,
/// so one signal moves the floor once.
pub fn floor_after_pending_end(floor: i64, pending: i64, at: i64, now: i64) -> i64 {
    if pending > 0 && at < pending {
        raise_floor(floor, at, now)
    } else {
        floor
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Relationship {
    pub my_contact: MyContact,
    pub blocked: bool,
    pub peer_signal: PeerSignal,
    pub was_ever_mutual: bool,
    /// Rumor time of the newest peer signal applied.
    pub last_signal_at: i64,
    /// Rumor time of my newest action.
    pub last_my_signal_at: i64,
    /// Where the last episode ended, in the peer's clock: only the peer's
    /// messages after it count toward "one message before approval".
    pub request_floor: i64,
    /// When `my_contact` or `blocked` was last decided: by me here (my
    /// clock, never twice the same), or the time a copy of my decision
    /// from another device carried (`merge_decision`). 0: never.
    pub decided_at: i64,
}

impl Default for Relationship {
    fn default() -> Self {
        Self {
            my_contact: MyContact::None,
            blocked: false,
            peer_signal: PeerSignal::None,
            was_ever_mutual: false,
            last_signal_at: 0,
            last_my_signal_at: 0,
            request_floor: 0,
            decided_at: 0,
        }
    }
}

/// The time of a decision taken here, after the one before: my clock,
/// and one more when the clock has not moved since.
pub fn decided_now(prev: i64, now: i64) -> i64 {
    now.max(prev.saturating_add(1))
}

/// How much a decision of mine shuts: a block over anything, then an
/// expiry, a no, a yes, nothing. A difference in the block ranks above
/// one in `my_contact`.
fn strictness(r: &Relationship) -> (bool, u8) {
    let mine = match r.my_contact {
        MyContact::None => 0,
        MyContact::Approved => 1,
        MyContact::Declined => 2,
        MyContact::Expired => 3,
    };
    (r.blocked, mine)
}

/// My decision as another device of mine holds it (`incoming`: `local`
/// with their `my_contact`, `blocked` and `decided_at`) against the one
/// here. The newer decision stands; of two taken in the same second on
/// two devices the stricter one, so both end the same whichever copy
/// comes first. A copy is never a new decision: nothing is bumped.
pub fn merge_decision(local: &Relationship, incoming: &Relationship) -> Relationship {
    let newer = incoming.decided_at > local.decided_at;
    let stricter = incoming.decided_at == local.decided_at && strictness(incoming) > strictness(local);
    if newer || stricter {
        *incoming
    } else {
        *local
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenMode {
    FullChat,
    FirstContact,
    RequestSent,
    RequestReceived,
    /// The peer declined or withdrew; I still have them as a contact.
    RequestDeclined,
    RequestDeclinedByMe,
    RequestRevokedByPeer,
    RemovedByPeer,
    BothRemoved,
    MutualReconnect,
    Blocked,
    BlockedByPeer,
}

str_enum!(ScreenMode {
    FullChat => "full_chat", FirstContact => "first_contact", RequestSent => "request_sent",
    RequestReceived => "request_received", RequestDeclined => "request_declined",
    RequestDeclinedByMe => "request_declined_by_me", RequestRevokedByPeer => "request_revoked_by_peer",
    RemovedByPeer => "removed_by_peer", BothRemoved => "both_removed", MutualReconnect => "mutual_reconnect",
    Blocked => "blocked", BlockedByPeer => "blocked_by_peer",
});

/// What the chat screen shows. My block beats everything.
pub fn screen_mode(r: &Relationship) -> ScreenMode {
    use MyContact as M;
    use PeerSignal as P;
    if r.blocked {
        return ScreenMode::Blocked;
    }
    if r.peer_signal == P::Blocked {
        return ScreenMode::BlockedByPeer;
    }
    if r.my_contact == M::Approved {
        return match r.peer_signal {
            P::Approved => ScreenMode::FullChat,
            P::Left => ScreenMode::RemovedByPeer,
            P::Declined | P::Revoked => ScreenMode::RequestDeclined,
            P::None | P::Blocked => ScreenMode::RequestSent,
        };
    }
    // A request that ran out is never a request again, whatever the peer
    // signals: only my own "Add" opens the way back.
    if r.my_contact == M::Expired {
        return ScreenMode::RequestDeclinedByMe;
    }
    if r.peer_signal == P::Approved {
        // Even if I declined before: a fresh accept is a fresh request.
        return ScreenMode::RequestReceived;
    }
    if r.my_contact == M::Declined {
        return ScreenMode::RequestDeclinedByMe;
    }
    match r.peer_signal {
        P::Left => ScreenMode::BothRemoved,
        P::Revoked => ScreenMode::RequestRevokedByPeer,
        _ if r.was_ever_mutual => ScreenMode::MutualReconnect,
        _ => ScreenMode::FirstContact,
    }
}

// ─── Inbound ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboundDecision {
    /// Store and show.
    Save,
    /// Store and show as the one message a stranger may send.
    SaveAsRequest,
    /// Discard silently; the reason is for logs and tests.
    Drop(DropReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropReason {
    BlockedByMe,
    BlockedByPeer,
    ConnectionEnded,
    SecondMessageBeforeApproval,
    /// Before approval only a short plain text comes through: no file, no
    /// card, no unknown type, nothing long, nothing with a link in it.
    NotPlainTextBeforeApproval,
    /// Their request ran out: nothing until I add them myself.
    RequestExpired,
    /// I take messages from my contacts only (`DmFrom::Contacts`).
    StrangersNotAllowed,
}

/// The most a request may say: longer is spam or a paste, and the queue
/// shows one line of it anyway.
pub const MAX_REQUEST_CHARS: usize = 1000;

/// What a message of the peer is, as far as the gate cares: a plain text
/// with its length and whether a link is in it, or anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboundKind {
    PlainText { chars: usize, has_link: bool },
    Other,
}

impl InboundKind {
    /// A text the gate lets a stranger say: short, nothing to click.
    pub fn is_request_text(self) -> bool {
        matches!(self, InboundKind::PlainText { chars, has_link: false } if chars <= MAX_REQUEST_CHARS)
    }
}

/// Whose messages I take (`privacy.dm_from`): anybody's, into the queue
/// of requests, or my contacts' only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DmFrom {
    #[default]
    Anyone,
    Contacts,
}

str_enum!(DmFrom { Anyone => "anyone", Contacts => "contacts" });

/// Decision for a regular (non-control) message from the peer.
///
/// A block beats everything: mine, then the peer's, whatever the message
/// is dated (its rumor time is the sender's to choose, so a backdated one
/// is no way around it). Then what I decided of strangers: a request that
/// ran out, and `dm_from`. `enforced` is false only for the history a
/// fresh database restores in its first session: past those, it is stored
/// as it was. Before approval the message must be a short plain text
/// (`kind`). `visible_incoming` counts the messages of this peer already
/// shown in the chat after `request_floor`; `at` is the message's rumor
/// time. A message dated up to the floor belongs to an ended episode and
/// is dropped. The caller holds (does not discard) a second message before
/// approval: a later end of the episode may let it through.
pub fn inbound_decision(
    r: &Relationship,
    enforced: bool,
    visible_incoming: i64,
    at: i64,
    kind: InboundKind,
    dm_from: DmFrom,
) -> InboundDecision {
    use InboundDecision as D;
    if r.blocked {
        return D::Drop(DropReason::BlockedByMe);
    }
    if r.peer_signal == PeerSignal::Blocked {
        return D::Drop(DropReason::BlockedByPeer);
    }
    if r.my_contact == MyContact::Expired {
        return D::Drop(DropReason::RequestExpired);
    }
    if dm_from == DmFrom::Contacts && r.my_contact != MyContact::Approved {
        return D::Drop(DropReason::StrangersNotAllowed);
    }
    if !enforced {
        return D::Save;
    }
    if r.my_contact == MyContact::Approved {
        // Whatever the peer's last signal was, they are my contact: deliver.
        return D::Save;
    }
    if !kind.is_request_text() {
        return D::Drop(DropReason::NotPlainTextBeforeApproval);
    }
    // Written before the peer left: that connection is over. Written after
    // it: a new request, counted like any other.
    if r.peer_signal == PeerSignal::Left && at <= r.last_signal_at {
        return D::Drop(DropReason::ConnectionEnded);
    }
    // Not after the floor: it belongs to an episode that ended, which had
    // its message. (Counting only what is above the floor, a message dated
    // below it was let in each time, as many as the peer backdated.)
    if r.request_floor > 0 && at <= r.request_floor {
        return D::Drop(DropReason::ConnectionEnded);
    }
    if visible_incoming == 0 {
        D::SaveAsRequest
    } else {
        D::Drop(DropReason::SecondMessageBeforeApproval)
    }
}

/// A regular message from the peer says something about the peer's will
/// when no explicit signal did (clients that never send control messages):
/// writing to me means "approved". Explicit negative signals are kept.
pub fn signal_implied_by_message(r: &Relationship) -> Option<PeerSignal> {
    match r.peer_signal {
        PeerSignal::None | PeerSignal::Revoked => Some(PeerSignal::Approved),
        _ => None,
    }
}

// ─── Outbound ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboundPermission {
    Allow,
    /// Allowed as the single request message: I become `approved` and a
    /// `dm_accept` follows the text.
    AllowAsRequest,
    Deny(DenyReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyReason {
    Blocked,
    BlockedByPeer,
    /// The peer asked first; accept or decline before writing.
    AnswerRequestFirst,
    WaitingApproval,
    RequestDeclined,
    RemovedByPeer,
    FirstMessageMustBeText,
    /// I declined their request; "Add" is the way back, not a message.
    DeclinedByMe,
}

str_enum!(DenyReason {
    Blocked => "dm_blocked", BlockedByPeer => "dm_blocked_by_peer",
    AnswerRequestFirst => "dm_answer_request_first", WaitingApproval => "dm_waiting_approval",
    RequestDeclined => "dm_request_declined", RemovedByPeer => "dm_contact_removed_by_peer",
    FirstMessageMustBeText => "dm_first_message_must_be_text", DeclinedByMe => "dm_declined_by_me",
});

/// May I send a regular message now? `visible_outgoing` counts my messages
/// already in the chat; `is_text` is false for media.
pub fn outbound_permission(r: &Relationship, visible_outgoing: i64, is_text: bool) -> OutboundPermission {
    use OutboundPermission as O;
    if r.blocked {
        return O::Deny(DenyReason::Blocked);
    }
    // Their request ran out: as after my no, "Add" is the way back, and
    // their accept makes no request to answer first.
    if r.my_contact == MyContact::Expired && r.peer_signal != PeerSignal::Blocked {
        return O::Deny(DenyReason::DeclinedByMe);
    }
    match r.peer_signal {
        PeerSignal::Blocked => return O::Deny(DenyReason::BlockedByPeer),
        PeerSignal::Approved if r.my_contact == MyContact::Approved => return O::Allow,
        PeerSignal::Approved => return O::Deny(DenyReason::AnswerRequestFirst),
        PeerSignal::Declined if r.my_contact == MyContact::Approved => return O::Deny(DenyReason::RequestDeclined),
        PeerSignal::Left if r.my_contact == MyContact::Approved => return O::Deny(DenyReason::RemovedByPeer),
        _ => {}
    }
    // I said no: "Add" (Action::Request) takes it back and tells the peer at
    // once; a typed message must not undo my decision behind my back.
    if r.my_contact == MyContact::Declined {
        return O::Deny(DenyReason::DeclinedByMe);
    }
    // No approval from the peer (none, revoked, or a negative signal that I
    // answered by removing them): one text message may go out as a request.
    if r.my_contact == MyContact::Approved && visible_outgoing > 0 {
        return O::Deny(DenyReason::WaitingApproval);
    }
    if !is_text {
        return O::Deny(DenyReason::FirstMessageMustBeText);
    }
    O::AllowAsRequest
}

// ─── Peer signals ───────────────────────────────────────────────────────────

/// System line shown in the chat as a consequence of a signal or action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemLine {
    RequestSent,
    RequestReceived,
    RequestAccepted,
    RequestDeclined,
    RequestCancelled,
    ContactRemoved,
    ContactLeft,
    Blocked,
    Unblocked,
    /// The peer came in by an invitation of mine: no request, a full chat.
    Invited,
}

str_enum!(SystemLine {
    RequestSent => "request_sent", RequestReceived => "request_received", RequestAccepted => "request_accepted",
    RequestDeclined => "request_declined", RequestCancelled => "request_cancelled",
    ContactRemoved => "contact_removed", ContactLeft => "contact_left", Blocked => "blocked", Unblocked => "unblocked",
    Invited => "invited",
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalOutcome {
    pub next: Relationship,
    /// False when the signal was stale or not applicable: nothing changes.
    pub applied: bool,
    /// Answer with my own `dm_accept` so the peer leaves "request sent".
    pub confirm_back: bool,
    /// My answer is owed whether or not it can go now: the peer's accept
    /// made us mutual here. `confirm_back` is it when the accept is live;
    /// a historical one is answered once the history caught up, unless a
    /// newer accept of mine is known by then (`DmService::pay_confirm`).
    pub owes_confirm: bool,
    pub system_line: Option<SystemLine>,
}

/// Apply a control signal from the peer. `at` is the rumor time, `live`
/// is false for anything older than the running session, `now` is my
/// clock.
///
/// Order is decided by `at` against the stored `last_signal_at` (a replay
/// of history in any order cannot undo a newer signal), and historical
/// signals never trigger an answer at once (`owes_confirm` keeps it for
/// later). `at` counts no further than my clock
/// plus the skew (`FLOOR_SKEW_SECS`): a signal dated in the far future
/// would stay the newest for good, and every later word of the peer,
/// written with an honest clock, would be stale.
pub fn apply_peer_signal(r: &Relationship, signal: Signal, at: i64, live: bool, now: i64) -> SignalOutcome {
    use PeerSignal as P;
    let at = at.min(now.saturating_add(FLOOR_SKEW_SECS));
    let unchanged = SignalOutcome { next: *r, applied: false, confirm_back: false, owes_confirm: false, system_line: None };
    if at < r.last_signal_at {
        return unchanged;
    }
    // The request floor is not moved here: `at` is whatever the peer chose.
    // The caller raises it from what is stored (see `raise_floor`).
    let target = match signal {
        Signal::Accept => Some(P::Approved),
        Signal::Decline if r.peer_signal != P::Approved => Some(P::Declined),
        Signal::Block => Some(P::Blocked),
        Signal::Unblock if r.peer_signal == P::Blocked => Some(P::None),
        Signal::ContactRemoved if matches!(r.peer_signal, P::Approved | P::None) => Some(P::Left),
        Signal::RequestCancelled if r.peer_signal != P::Approved => Some(P::Revoked),
        _ => None,
    };
    let Some(target) = target else {
        // Not applicable, but it still is the newest word of the peer.
        let mut next = *r;
        next.last_signal_at = at;
        return SignalOutcome { next, applied: false, confirm_back: false, owes_confirm: false, system_line: None };
    };
    let changed = target != r.peer_signal;
    let mut next = *r;
    next.peer_signal = target;
    next.last_signal_at = at;
    let mine_approved = r.my_contact == MyContact::Approved && !r.blocked;
    if target == P::Approved && r.my_contact == MyContact::Approved {
        next.was_ever_mutual = true;
    }
    let system_line = if !changed || r.blocked {
        None
    } else {
        match target {
            // Re-approval after a block or a pause is not news.
            P::Approved if r.my_contact == MyContact::Approved && r.was_ever_mutual => None,
            P::Approved if r.my_contact == MyContact::Approved => Some(SystemLine::RequestAccepted),
            P::Approved => Some(SystemLine::RequestReceived),
            P::Declined => Some(SystemLine::RequestDeclined),
            P::Left => Some(SystemLine::ContactLeft),
            P::Revoked => Some(SystemLine::RequestCancelled),
            P::Blocked | P::None => None,
        }
    };
    let owes_confirm = changed && target == P::Approved && mine_approved;
    SignalOutcome { next, applied: true, confirm_back: live && owes_confirm, owes_confirm, system_line }
}

// ─── My actions ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Add to contacts / send a request / first message to a stranger.
    Request,
    Accept,
    Decline,
    Block,
    Unblock,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionOutcome {
    pub next: Relationship,
    /// Signals to send, in order.
    pub signals: Vec<Signal>,
    pub system_line: Option<SystemLine>,
}

/// What one of my actions does. `has_history` = the chat has any visible
/// message; `with_message` = the action accompanies my first text.
pub fn apply_my_action(r: &Relationship, action: Action, has_history: bool, with_message: bool) -> ActionOutcome {
    use PeerSignal as P;
    let mut next = *r;
    let mut signals = Vec::new();
    let mut system_line = None;
    match action {
        Action::Request => {
            // An expired request is taken back the way a declined one is.
            let was_declined = matches!(r.my_contact, MyContact::Declined | MyContact::Expired);
            next.my_contact = MyContact::Approved;
            // A new request of mine supersedes the peer's old "no".
            if matches!(r.peer_signal, P::Declined | P::Left | P::Revoked) {
                next.peer_signal = P::None;
            }
            if r.blocked {
                // Adding a blocked peer to contacts changes nothing for them.
            } else if r.peer_signal == P::Approved {
                next.was_ever_mutual = true;
                signals.push(Signal::Accept);
                system_line = Some(SystemLine::RequestAccepted);
            } else if with_message || was_declined || r.was_ever_mutual {
                // Adding a contact is silent; the peer learns with the
                // first message, or at once when there is a past to mend.
                signals.push(Signal::Accept);
                system_line = Some(SystemLine::RequestSent);
            }
        }
        Action::Accept => {
            next.my_contact = MyContact::Approved;
            if !r.blocked {
                signals.push(Signal::Accept);
            }
            if r.peer_signal == P::Approved {
                next.was_ever_mutual = true;
                system_line = Some(SystemLine::RequestAccepted);
            }
        }
        Action::Decline => {
            next.my_contact = MyContact::Declined;
            next.peer_signal = P::None;
            if !r.blocked {
                signals.push(Signal::Decline);
            }
            system_line = Some(SystemLine::RequestDeclined);
        }
        Action::Block => {
            if !r.blocked {
                next.blocked = true;
                signals.push(Signal::Block);
                system_line = Some(SystemLine::Blocked);
            }
        }
        Action::Unblock => {
            if r.blocked {
                next.blocked = false;
                signals.push(Signal::Unblock);
                // Leave the peer in a defined state.
                if r.my_contact == MyContact::Approved {
                    signals.push(Signal::Accept);
                } else {
                    next.my_contact = MyContact::None;
                    signals.push(Signal::ContactRemoved);
                }
                system_line = Some(SystemLine::Unblocked);
            }
        }
        Action::Remove => {
            let had_relation = r.my_contact == MyContact::Approved;
            next.my_contact = MyContact::None;
            // Their approval was for the relation I just ended; if they
            // write or accept again, that is a new request.
            if r.peer_signal == P::Approved {
                next.peer_signal = P::None;
            }
            if had_relation && !r.blocked {
                let only_pending = !r.was_ever_mutual && r.peer_signal == P::None;
                if !only_pending {
                    signals.push(Signal::ContactRemoved);
                } else if has_history {
                    signals.push(Signal::RequestCancelled);
                }
                // A pending request without history: stay silent, do not
                // reveal that they were ever added.
            }
            if had_relation && has_history {
                system_line = Some(SystemLine::ContactRemoved);
            }
        }
    }
    ActionOutcome { next, signals, system_line }
}

/// What a copy of my own signal made of the relationship here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnSignal {
    pub next: Relationship,
    /// The decision the copy carries stood over the one here (`merge_decision`):
    /// what the action did on that device is done here too. False when the
    /// copy only ordered itself among my signals.
    pub stood: bool,
}

/// My own signal seen through a self-copy (another device of mine acted).
/// Only my side changes; stale copies are ignored. The copy carries the
/// time of that decision (`at`, the rumor time of the signal): it stands
/// only over an older decision here (`merge_decision`), so an expiry or a
/// silent add taken here after it is not undone by it.
pub fn apply_own_signal(r: &Relationship, signal: Signal, at: i64) -> Option<OwnSignal> {
    if at <= r.last_my_signal_at {
        return None;
    }
    let mut next = *r;
    next.last_my_signal_at = at;
    next.decided_at = at;
    match signal {
        Signal::Accept => {
            next.my_contact = MyContact::Approved;
            if r.peer_signal == PeerSignal::Approved {
                next.was_ever_mutual = true;
            }
        }
        Signal::Decline => {
            next.my_contact = MyContact::Declined;
            next.peer_signal = PeerSignal::None;
        }
        Signal::Block => next.blocked = true,
        Signal::Unblock => next.blocked = false,
        Signal::ContactRemoved | Signal::RequestCancelled => {
            next.my_contact = MyContact::None;
            // As the removal did on the device that made it (`Action::Remove`):
            // their approval was for the relation I ended, so the old
            // request does not come back on this device.
            if r.peer_signal == PeerSignal::Approved {
                next.peer_signal = PeerSignal::None;
            }
        }
    }
    // No signal but the block goes while I block the peer
    // (`apply_my_action`): any other one says I did not block them then.
    // An unblock goes with an accept or a removal after it, and that copy
    // can come first and make the unblock's a stale one: it carries the
    // unblock itself, or this device keeps the block with the time of the
    // unblock, and its list wins that second over the device that decided
    // (`merge_decision`, the stricter).
    if signal != Signal::Block {
        next.blocked = false;
    }
    let mut merged = merge_decision(r, &next);
    // Of two decisions of the same second the merge keeps the one here when
    // it is as strict: then the copy did not stand, whatever its time says.
    let stood = merged == next;
    // The copy is the newest word of mine either way: it orders the copies.
    merged.last_my_signal_at = at;
    Some(OwnSignal { next: merged, stood })
}

#[cfg(test)]
mod tests {
    use super::*;
    use MyContact as M;
    use PeerSignal as P;
    use ScreenMode as S;

    fn rel(m: M, blocked: bool, p: P, mutual: bool) -> Relationship {
        Relationship { my_contact: m, blocked, peer_signal: p, was_ever_mutual: mutual, ..Default::default() }
    }

    /// A short plain text, as a request may be.
    const TEXT: InboundKind = InboundKind::PlainText { chars: 12, has_link: false };

    /// `inbound_decision` for a plain text from anybody: what the old rules
    /// judged.
    fn decide(r: &Relationship, enforced: bool, seen: i64, at: i64) -> InboundDecision {
        inbound_decision(r, enforced, seen, at, TEXT, DmFrom::Anyone)
    }

    #[test]
    fn screen_mode_table() {
        let cases: &[(M, bool, P, bool, S)] = &[
            // My block beats everything.
            (M::None, true, P::None, false, S::Blocked),
            (M::Approved, true, P::Approved, true, S::Blocked),
            (M::Approved, true, P::Blocked, true, S::Blocked),
            (M::Declined, true, P::Left, false, S::Blocked),
            // Then the peer's block.
            (M::None, false, P::Blocked, false, S::BlockedByPeer),
            (M::Approved, false, P::Blocked, true, S::BlockedByPeer),
            (M::Declined, false, P::Blocked, false, S::BlockedByPeer),
            // I approved.
            (M::Approved, false, P::Approved, true, S::FullChat),
            (M::Approved, false, P::Approved, false, S::FullChat),
            (M::Approved, false, P::Left, true, S::RemovedByPeer),
            (M::Approved, false, P::Declined, false, S::RequestDeclined),
            (M::Approved, false, P::Revoked, false, S::RequestDeclined),
            (M::Approved, false, P::None, false, S::RequestSent),
            (M::Approved, false, P::None, true, S::RequestSent),
            // I did not.
            (M::None, false, P::Approved, false, S::RequestReceived),
            (M::Declined, false, P::Approved, false, S::RequestReceived),
            (M::None, false, P::Approved, true, S::RequestReceived),
            (M::Declined, false, P::None, false, S::RequestDeclinedByMe),
            (M::Declined, false, P::Left, false, S::RequestDeclinedByMe),
            (M::None, false, P::Left, false, S::BothRemoved),
            (M::None, false, P::Left, true, S::BothRemoved),
            (M::None, false, P::Revoked, false, S::RequestRevokedByPeer),
            (M::None, false, P::None, true, S::MutualReconnect),
            (M::None, false, P::Declined, true, S::MutualReconnect),
            (M::None, false, P::None, false, S::FirstContact),
            (M::None, false, P::Declined, false, S::FirstContact),
            // Their request ran out: as declined by me, and their accept
            // never makes it a request again. The blocks still come first.
            (M::Expired, false, P::Approved, false, S::RequestDeclinedByMe),
            (M::Expired, false, P::Approved, true, S::RequestDeclinedByMe),
            (M::Expired, false, P::None, false, S::RequestDeclinedByMe),
            (M::Expired, false, P::Left, false, S::RequestDeclinedByMe),
            (M::Expired, false, P::Revoked, false, S::RequestDeclinedByMe),
            (M::Expired, false, P::Declined, false, S::RequestDeclinedByMe),
            (M::Expired, false, P::Blocked, false, S::BlockedByPeer),
            (M::Expired, true, P::Approved, false, S::Blocked),
        ];
        for (m, b, p, mutual, want) in cases {
            assert_eq!(screen_mode(&rel(*m, *b, *p, *mutual)), *want, "({m:?}, blocked={b}, {p:?}, mutual={mutual})");
        }
    }

    /// Every combination of the three facts, for the tests that check a
    /// rule over all of them.
    fn every_relation() -> Vec<Relationship> {
        let mut all = Vec::new();
        for m in [M::None, M::Approved, M::Declined, M::Expired] {
            for b in [false, true] {
                for p in [P::None, P::Approved, P::Blocked, P::Left, P::Declined, P::Revoked] {
                    for mutual in [false, true] {
                        all.push(rel(m, b, p, mutual));
                    }
                }
            }
        }
        all
    }

    #[test]
    fn an_expired_request_is_shut_whatever_the_peer_says() {
        for r in every_relation().into_iter().filter(|r| r.my_contact == M::Expired) {
            assert_ne!(screen_mode(&r), S::RequestReceived, "{r:?}");
            let got = decide(&r, true, 0, 150);
            if r.blocked {
                assert_eq!(got, InboundDecision::Drop(DropReason::BlockedByMe), "{r:?}");
            } else if r.peer_signal == P::Blocked {
                assert_eq!(got, InboundDecision::Drop(DropReason::BlockedByPeer), "{r:?}");
            } else {
                assert_eq!(got, InboundDecision::Drop(DropReason::RequestExpired), "{r:?}");
                // Restored history too: the expiry was decided here.
                assert_eq!(decide(&r, false, 0, 150), InboundDecision::Drop(DropReason::RequestExpired), "{r:?}");
                assert_eq!(outbound_permission(&r, 0, true), OutboundPermission::Deny(DenyReason::DeclinedByMe), "{r:?}");
            }
        }
    }

    #[test]
    fn only_a_short_plain_text_without_a_link_passes_before_approval() {
        use DropReason as R;
        use InboundDecision as D;
        let long = InboundKind::PlainText { chars: MAX_REQUEST_CHARS + 1, has_link: false };
        let longest = InboundKind::PlainText { chars: MAX_REQUEST_CHARS, has_link: false };
        let linked = InboundKind::PlainText { chars: 30, has_link: true };
        let kinds = [(TEXT, true), (longest, true), (long, false), (linked, false), (InboundKind::Other, false)];
        for r in every_relation().into_iter().filter(|r| !r.blocked && r.peer_signal != P::Blocked && r.my_contact != M::Expired) {
            for (kind, passes) in kinds {
                let got = inbound_decision(&r, true, 0, 150, kind, DmFrom::Anyone);
                let plain = decide(&r, true, 0, 150);
                if r.my_contact == M::Approved {
                    assert_eq!(got, D::Save, "my contact sends what they like: {r:?} {kind:?}");
                } else if passes {
                    assert_eq!(got, plain, "{r:?} {kind:?}");
                } else {
                    assert_eq!(got, D::Drop(R::NotPlainTextBeforeApproval), "{r:?} {kind:?}");
                }
                // Restored history of a fresh database is stored as it was.
                assert_eq!(inbound_decision(&r, false, 0, 150, kind, DmFrom::Anyone), D::Save, "{r:?} {kind:?}");
            }
        }
        // The kind is judged before the episode rules: a file as a second
        // message is dropped, not held, and so is one behind the floor.
        let stranger = Relationship { last_signal_at: 100, request_floor: 120, ..rel(M::None, false, P::Approved, false) };
        assert_eq!(inbound_decision(&stranger, true, 1, 150, InboundKind::Other, DmFrom::Anyone), D::Drop(R::NotPlainTextBeforeApproval));
        assert_eq!(inbound_decision(&stranger, true, 0, 110, linked, DmFrom::Anyone), D::Drop(R::NotPlainTextBeforeApproval));
        assert_eq!(decide(&stranger, true, 0, 110), D::Drop(R::ConnectionEnded));
    }

    #[test]
    fn contacts_only_drops_every_stranger_and_keeps_the_blocks_first() {
        use DropReason as R;
        use InboundDecision as D;
        for r in every_relation() {
            for enforced in [true, false] {
                let got = inbound_decision(&r, enforced, 0, 150, TEXT, DmFrom::Contacts);
                let want = if r.blocked {
                    D::Drop(R::BlockedByMe)
                } else if r.peer_signal == P::Blocked {
                    D::Drop(R::BlockedByPeer)
                } else if r.my_contact == M::Expired {
                    D::Drop(R::RequestExpired)
                } else if r.my_contact != M::Approved {
                    D::Drop(R::StrangersNotAllowed)
                } else {
                    decide(&r, enforced, 0, 150)
                };
                assert_eq!(got, want, "{r:?} enforced={enforced}");
            }
        }
        assert_eq!(DmFrom::parse("contacts"), Some(DmFrom::Contacts));
        assert_eq!(DmFrom::parse("whoever"), None);
        assert_eq!(DmFrom::default().as_str(), "anyone");
    }

    #[test]
    fn a_copy_of_my_decision_stands_only_over_an_older_one() {
        let at = |m: M, b: bool, decided_at: i64| Relationship { decided_at, ..rel(m, b, P::Approved, false) };
        // Newer wins, whatever it says.
        assert_eq!(merge_decision(&at(M::Expired, false, 10), &at(M::Approved, false, 11)), at(M::Approved, false, 11));
        assert_eq!(merge_decision(&at(M::Approved, false, 11), &at(M::Expired, false, 10)), at(M::Approved, false, 11));
        assert_eq!(merge_decision(&at(M::None, true, 5), &at(M::None, false, 6)), at(M::None, false, 6));
        // The same second on two devices: the stricter one, so that both
        // devices end the same whichever copy they see first.
        let cases: &[(Relationship, Relationship, Relationship)] = &[
            (at(M::Approved, false, 7), at(M::Declined, false, 7), at(M::Declined, false, 7)),
            (at(M::Declined, false, 7), at(M::Expired, false, 7), at(M::Expired, false, 7)),
            (at(M::Expired, false, 7), at(M::None, true, 7), at(M::None, true, 7)),
            (at(M::None, false, 7), at(M::Approved, false, 7), at(M::Approved, false, 7)),
            (at(M::Expired, false, 7), at(M::Approved, true, 7), at(M::Approved, true, 7)),
            (at(M::Expired, true, 7), at(M::Approved, false, 7), at(M::Expired, true, 7)),
        ];
        for (a, b, want) in cases {
            assert_eq!(merge_decision(a, b), *want, "{a:?} <- {b:?}");
            assert_eq!(merge_decision(b, a), *want, "{b:?} <- {a:?}");
        }
        // Equal in every way: the local one.
        assert_eq!(merge_decision(&at(M::Declined, false, 7), &at(M::Declined, false, 7)), at(M::Declined, false, 7));
        // Decided here after the clock stood still: still later.
        assert_eq!(decided_now(100, 100), 101);
        assert_eq!(decided_now(0, 100), 100);
        assert_eq!(decided_now(200, 100), 201);
    }

    #[test]
    fn inbound_table() {
        use DropReason as R;
        use InboundDecision as D;
        // The newest peer signal is at 100; `at` is the message's time.
        let cases: &[(M, bool, P, bool, i64, i64, D)] = &[
            // A block beats everything, restored history too: its date is
            // the sender's to choose.
            (M::None, true, P::Blocked, false, 9, 150, D::Drop(R::BlockedByMe)),
            (M::Approved, true, P::Approved, false, 0, 1, D::Drop(R::BlockedByMe)),
            (M::None, false, P::Blocked, false, 0, 1, D::Drop(R::BlockedByPeer)),
            (M::Approved, false, P::Blocked, false, 3, 90, D::Drop(R::BlockedByPeer)),
            // Past the blocks, restored history is stored as it was.
            (M::None, false, P::Left, false, 3, 90, D::Save),
            (M::None, false, P::None, false, 7, 1, D::Save),
            // Blocks, mine first.
            (M::Approved, true, P::Approved, true, 0, 150, D::Drop(R::BlockedByMe)),
            (M::None, true, P::Blocked, true, 0, 150, D::Drop(R::BlockedByMe)),
            (M::Approved, false, P::Blocked, true, 0, 150, D::Drop(R::BlockedByPeer)),
            (M::None, false, P::Blocked, true, 0, 150, D::Drop(R::BlockedByPeer)),
            // My contact: always delivered.
            (M::Approved, false, P::Approved, true, 5, 150, D::Save),
            (M::Approved, false, P::None, true, 0, 150, D::Save),
            (M::Approved, false, P::Left, true, 2, 90, D::Save),
            (M::Approved, false, P::Declined, true, 2, 150, D::Save),
            (M::Approved, false, P::Revoked, true, 2, 150, D::Save),
            // Not my contact. Written before the peer left: over.
            (M::None, false, P::Left, true, 0, 90, D::Drop(R::ConnectionEnded)),
            (M::None, false, P::Left, true, 0, 100, D::Drop(R::ConnectionEnded)),
            (M::Declined, false, P::Left, true, 0, 90, D::Drop(R::ConnectionEnded)),
            // Written after it: a new request, one message like any other.
            (M::None, false, P::Left, true, 0, 150, D::SaveAsRequest),
            (M::Declined, false, P::Left, true, 0, 150, D::SaveAsRequest),
            (M::None, false, P::Left, true, 1, 150, D::Drop(R::SecondMessageBeforeApproval)),
            (M::None, false, P::None, true, 0, 150, D::SaveAsRequest),
            (M::None, false, P::Approved, true, 0, 150, D::SaveAsRequest),
            (M::None, false, P::Approved, true, 1, 150, D::Drop(R::SecondMessageBeforeApproval)),
            (M::None, false, P::None, true, 4, 150, D::Drop(R::SecondMessageBeforeApproval)),
            // I declined (floor 0: my no never raises it): the declined
            // request still counts, a bare text after it is dropped.
            (M::Declined, false, P::None, true, 1, 150, D::Drop(R::SecondMessageBeforeApproval)),
            (M::Declined, false, P::Approved, true, 0, 150, D::SaveAsRequest),
            (M::None, false, P::Revoked, true, 0, 150, D::SaveAsRequest),
            (M::None, false, P::Declined, true, 1, 150, D::Drop(R::SecondMessageBeforeApproval)),
        ];
        for (m, b, p, enforced, seen, at, want) in cases {
            let r = Relationship { last_signal_at: 100, ..rel(*m, *b, *p, false) };
            assert_eq!(
                decide(&r, *enforced, *seen, *at),
                *want,
                "({m:?}, blocked={b}, {p:?}, enforced={enforced}, seen={seen}, at={at})"
            );
        }

        // A floor at 120: what is dated up to it belonged to an ended
        // episode, whatever the count above it says; my contact still gets
        // everything, and restored history is stored as it was.
        let cases: &[(M, P, bool, i64, i64, D)] = &[
            (M::None, P::Revoked, true, 0, 119, D::Drop(R::ConnectionEnded)),
            (M::None, P::None, true, 0, 120, D::Drop(R::ConnectionEnded)),
            (M::Declined, P::Approved, true, 0, 60, D::Drop(R::ConnectionEnded)),
            (M::None, P::Revoked, true, 0, 121, D::SaveAsRequest),
            (M::None, P::Approved, true, 1, 121, D::Drop(R::SecondMessageBeforeApproval)),
            (M::Approved, P::Left, true, 0, 60, D::Save),
            (M::None, P::None, false, 0, 60, D::Save),
        ];
        for (m, p, enforced, seen, at, want) in cases {
            let r = Relationship { last_signal_at: 100, request_floor: 120, ..rel(*m, false, *p, false) };
            assert_eq!(decide(&r, *enforced, *seen, *at), *want, "floor 120: ({m:?}, {p:?}, seen={seen}, at={at})");
        }
    }

    #[test]
    fn an_episode_end_that_waited_moves_the_floor_once_and_only_to_an_older_message() {
        // Nothing waits: the floor stays.
        assert_eq!(floor_after_pending_end(10, 0, 50, 1_000), 10);
        // The old request (before the end at 80) is accounted for by it.
        assert_eq!(floor_after_pending_end(10, 80, 50, 1_000), 50);
        // The new request (after the end) leaves the floor where it is.
        assert_eq!(floor_after_pending_end(10, 80, 90, 1_000), 10);
        assert_eq!(floor_after_pending_end(10, 80, 80, 1_000), 10);
        // Never down, never past my clock plus the skew.
        assert_eq!(floor_after_pending_end(60, 80, 50, 1_000), 60);
        assert_eq!(floor_after_pending_end(0, YEAR_2100, YEAR_2100 - 1, 1_000), 1_000 + FLOOR_SKEW_SECS);
    }

    const YEAR_2100: i64 = 4_102_444_800;

    /// My clock in the tests that do not look at it.
    const NOW: i64 = 1_000_000;

    #[test]
    fn an_ended_episode_sets_the_floor_for_the_next_request() {
        // Removal, withdrawal and a no from the peer each end an episode;
        // from me, only a removal or a withdrawal: after my no, the peer
        // gets nothing more through.
        for sig in [Signal::ContactRemoved, Signal::RequestCancelled, Signal::Decline] {
            assert!(sig.ends_episode(), "{sig:?}");
        }
        for (sig, mine) in [
            (Signal::ContactRemoved, true),
            (Signal::RequestCancelled, true),
            (Signal::Decline, false),
            (Signal::Accept, false),
            (Signal::Block, false),
            (Signal::Unblock, false),
        ] {
            assert_eq!(sig.ends_episode_for_me(), mine, "{sig:?}");
        }
        // The signal itself never moves the floor: its time is whatever the
        // peer chose. The caller raises it from what is stored.
        let r = Relationship { request_floor: 30, ..rel(M::None, false, P::None, false) };
        for sig in [Signal::ContactRemoved, Signal::RequestCancelled, Signal::Decline] {
            assert_eq!(apply_peer_signal(&r, sig, 4_102_444_800, true, NOW).next.request_floor, 30, "{sig:?}");
        }

        // Raised toward a stored time, capped at my clock plus the skew,
        // never down.
        assert_eq!(raise_floor(0, 90, 1_000), 90);
        assert_eq!(raise_floor(200, 90, 1_000), 200, "never down");
        assert_eq!(raise_floor(0, 4_102_444_800, 1_000), 1_000 + FLOOR_SKEW_SECS, "a far-future row stays above it");
        assert_eq!(raise_floor(5_000, 4_102_444_800, 1_000), 5_000);
        assert_eq!(raise_floor(0, 10, i64::MAX), 10);

        // Both removed: the old text is behind the floor, the new request
        // (newer than their removal) goes through once.
        let left = apply_peer_signal(&rel(M::None, false, P::Approved, true), Signal::ContactRemoved, 100, true, NOW).next;
        assert_eq!(decide(&left, true, 0, 101), InboundDecision::SaveAsRequest);
        assert_eq!(decide(&left, true, 0, 99), InboundDecision::Drop(DropReason::ConnectionEnded));
        // After my no with nothing from the peer since, the request I
        // declined still counts (the floor is not raised on my no).
        let declined = apply_my_action(&rel(M::None, false, P::Approved, false), Action::Decline, true, false).next;
        assert_eq!((declined.my_contact, declined.peer_signal, declined.request_floor), (M::Declined, P::None, 0));
        assert_eq!(decide(&declined, true, 1, 150), InboundDecision::Drop(DropReason::SecondMessageBeforeApproval));
    }

    #[test]
    fn a_message_implies_approval_only_without_an_explicit_no() {
        assert_eq!(signal_implied_by_message(&rel(M::Approved, false, P::None, false)), Some(P::Approved));
        assert_eq!(signal_implied_by_message(&rel(M::None, false, P::Revoked, false)), Some(P::Approved));
        for p in [P::Approved, P::Blocked, P::Left, P::Declined] {
            assert_eq!(signal_implied_by_message(&rel(M::Approved, false, p, false)), None, "{p:?}");
        }
    }

    #[test]
    fn outbound_table() {
        use DenyReason as R;
        use OutboundPermission as O;
        let cases: &[(M, bool, P, i64, bool, O)] = &[
            (M::Approved, true, P::Approved, 3, true, O::Deny(R::Blocked)),
            (M::None, true, P::None, 0, true, O::Deny(R::Blocked)),
            (M::Approved, false, P::Blocked, 3, true, O::Deny(R::BlockedByPeer)),
            (M::None, false, P::Blocked, 0, true, O::Deny(R::BlockedByPeer)),
            // Mutual.
            (M::Approved, false, P::Approved, 0, true, O::Allow),
            (M::Approved, false, P::Approved, 9, false, O::Allow),
            // The peer asked first.
            (M::None, false, P::Approved, 0, true, O::Deny(R::AnswerRequestFirst)),
            (M::Declined, false, P::Approved, 0, true, O::Deny(R::AnswerRequestFirst)),
            // The peer said no and I keep them.
            (M::Approved, false, P::Declined, 1, true, O::Deny(R::RequestDeclined)),
            (M::Approved, false, P::Declined, 0, true, O::Deny(R::RequestDeclined)),
            (M::Approved, false, P::Left, 5, true, O::Deny(R::RemovedByPeer)),
            // Request: exactly one text.
            (M::Approved, false, P::None, 0, true, O::AllowAsRequest),
            (M::Approved, false, P::None, 0, false, O::Deny(R::FirstMessageMustBeText)),
            (M::Approved, false, P::None, 1, true, O::Deny(R::WaitingApproval)),
            (M::Approved, false, P::Revoked, 1, true, O::Deny(R::WaitingApproval)),
            (M::Approved, false, P::Revoked, 0, true, O::AllowAsRequest),
            // I declined their request, or it ran out: only "Add" opens the
            // chat again, and their accept makes no request to answer first.
            (M::Expired, false, P::None, 0, true, O::Deny(R::DeclinedByMe)),
            (M::Expired, false, P::Approved, 0, true, O::Deny(R::DeclinedByMe)),
            (M::Expired, false, P::Left, 2, false, O::Deny(R::DeclinedByMe)),
            (M::Expired, false, P::Blocked, 0, true, O::Deny(R::BlockedByPeer)),
            (M::Expired, true, P::Approved, 0, true, O::Deny(R::Blocked)),
            (M::Declined, false, P::None, 0, true, O::Deny(R::DeclinedByMe)),
            (M::Declined, false, P::None, 0, false, O::Deny(R::DeclinedByMe)),
            (M::Declined, false, P::None, 2, true, O::Deny(R::DeclinedByMe)),
            (M::Declined, false, P::Revoked, 0, true, O::Deny(R::DeclinedByMe)),
            (M::Declined, false, P::Left, 0, true, O::Deny(R::DeclinedByMe)),
            // Stranger (not a contact, not declined by me): the first message
            // is the request, whatever was before.
            (M::None, false, P::None, 0, true, O::AllowAsRequest),
            (M::None, false, P::None, 0, false, O::Deny(R::FirstMessageMustBeText)),
            (M::None, false, P::None, 4, true, O::AllowAsRequest),
            (M::None, false, P::Left, 2, true, O::AllowAsRequest),
            (M::None, false, P::Declined, 1, true, O::AllowAsRequest),
            (M::None, false, P::Revoked, 0, true, O::AllowAsRequest),
        ];
        for (m, b, p, sent, text, want) in cases {
            assert_eq!(
                outbound_permission(&rel(*m, *b, *p, false), *sent, *text),
                *want,
                "({m:?}, blocked={b}, {p:?}, sent={sent}, text={text})"
            );
        }
    }

    #[test]
    fn peer_signal_transitions() {
        // (current, signal) → expected peer_signal, applied
        let cases: &[(P, Signal, P, bool)] = &[
            (P::None, Signal::Accept, P::Approved, true),
            (P::Declined, Signal::Accept, P::Approved, true),
            (P::Blocked, Signal::Accept, P::Approved, true),
            (P::None, Signal::Decline, P::Declined, true),
            (P::Approved, Signal::Decline, P::Approved, false),
            (P::Approved, Signal::Block, P::Blocked, true),
            (P::None, Signal::Block, P::Blocked, true),
            (P::Blocked, Signal::Unblock, P::None, true),
            (P::Approved, Signal::Unblock, P::Approved, false),
            (P::Approved, Signal::ContactRemoved, P::Left, true),
            (P::None, Signal::ContactRemoved, P::Left, true),
            (P::Declined, Signal::ContactRemoved, P::Declined, false),
            (P::Blocked, Signal::ContactRemoved, P::Blocked, false),
            (P::None, Signal::RequestCancelled, P::Revoked, true),
            (P::Approved, Signal::RequestCancelled, P::Approved, false),
        ];
        for (cur, sig, want, applied) in cases {
            let out = apply_peer_signal(&rel(M::Approved, false, *cur, false), *sig, 10, true, NOW);
            assert_eq!((out.next.peer_signal, out.applied), (*want, *applied), "({cur:?}, {sig:?})");
            assert_eq!(out.next.last_signal_at, 10);
        }
    }

    #[test]
    fn stale_signals_cannot_undo_newer_ones() {
        let mut r = rel(M::Approved, false, P::None, false);
        // History replayed newest first: block at 200, then the accept from 100.
        r = apply_peer_signal(&r, Signal::Block, 200, false, NOW).next;
        let out = apply_peer_signal(&r, Signal::Accept, 100, false, NOW);
        assert!(!out.applied);
        assert_eq!(out.next.peer_signal, P::Blocked);
        assert_eq!(out.next.last_signal_at, 200);
        // Same time is accepted (two signals in one second keep arrival order).
        assert!(apply_peer_signal(&r, Signal::Unblock, 200, false, NOW).applied);
    }

    #[test]
    fn a_signal_from_the_future_does_not_lock_the_peers_will() {
        let now = 1_000;
        let mutual = rel(M::Approved, false, P::Approved, true);
        // A block dated 2100 counts as written at my clock plus the skew.
        let blocked = apply_peer_signal(&mutual, Signal::Block, YEAR_2100, true, now);
        assert!(blocked.applied);
        assert_eq!((blocked.next.peer_signal, blocked.next.last_signal_at), (P::Blocked, now + FLOOR_SKEW_SECS));
        // An unblock written with an honest clock right after it is older.
        let early = apply_peer_signal(&blocked.next, Signal::Unblock, now, true, now);
        assert!(!early.applied);
        assert_eq!(early.next.peer_signal, P::Blocked);
        // Once time has passed, the peer's word is heard again, even one
        // dated a little ahead (it is cut to the skew too).
        let later = now + 100;
        let unblocked = apply_peer_signal(&blocked.next, Signal::Unblock, later + 400, true, later);
        assert!(unblocked.applied);
        assert_eq!((unblocked.next.peer_signal, unblocked.next.last_signal_at), (P::None, later + FLOOR_SKEW_SECS));
        let accepted = apply_peer_signal(&unblocked.next, Signal::Accept, later + FLOOR_SKEW_SECS, true, later);
        assert_eq!((accepted.applied, accepted.next.peer_signal), (true, P::Approved));
        // A signal that does not apply moves the mark no further either.
        let noop = apply_peer_signal(&mutual, Signal::Unblock, YEAR_2100, true, now);
        assert!(!noop.applied);
        assert_eq!(noop.next.last_signal_at, now + FLOOR_SKEW_SECS);
    }

    #[test]
    fn confirm_back_only_live_only_once_only_for_contacts() {
        let mine = rel(M::Approved, false, P::None, false);
        let live = apply_peer_signal(&mine, Signal::Accept, 10, true, NOW);
        assert!(live.confirm_back);
        assert!(live.next.was_ever_mutual);
        assert_eq!(live.system_line, Some(SystemLine::RequestAccepted));

        // The peer's confirm-back arrives at the side that accepted first:
        // already approved, so no answer and no second system line.
        let echo = apply_peer_signal(&live.next, Signal::Accept, 11, true, NOW);
        assert!(echo.applied && !echo.confirm_back);
        assert_eq!(echo.system_line, None);

        // Historical accept: applied, not answered at once, but owed (it
        // is answered once the history caught up).
        let hist = apply_peer_signal(&mine, Signal::Accept, 10, false, NOW);
        assert!(hist.applied && !hist.confirm_back && hist.owes_confirm);
        assert!(!echo.owes_confirm, "an echo owes nothing");

        // A stranger's accept is a request, not something to confirm.
        let stranger = apply_peer_signal(&rel(M::None, false, P::None, false), Signal::Accept, 10, true, NOW);
        assert!(!stranger.confirm_back && !stranger.owes_confirm);
        assert!(!stranger.next.was_ever_mutual);
        assert_eq!(stranger.system_line, Some(SystemLine::RequestReceived));

        // While I block them nothing is answered or shown.
        let blocked = apply_peer_signal(&rel(M::Approved, true, P::None, false), Signal::Accept, 10, true, NOW);
        assert!(blocked.applied && !blocked.confirm_back && !blocked.owes_confirm);
        assert_eq!(blocked.system_line, None);
    }

    #[test]
    fn my_actions() {
        // First message to a stranger: request with accept.
        let o = apply_my_action(&Relationship::default(), Action::Request, false, true);
        assert_eq!(o.next.my_contact, M::Approved);
        assert_eq!(o.signals, vec![Signal::Accept]);
        assert_eq!(o.system_line, Some(SystemLine::RequestSent));
        assert_eq!(screen_mode(&o.next), S::RequestSent);

        // Adding a contact without a message is silent.
        let o = apply_my_action(&Relationship::default(), Action::Request, false, false);
        assert!(o.signals.is_empty() && o.system_line.is_none());

        // Re-adding after my decline, after an expiry, or after a mutual
        // past, tells the peer.
        let o = apply_my_action(&rel(M::Declined, false, P::None, false), Action::Request, true, false);
        assert_eq!(o.signals, vec![Signal::Accept]);
        let o = apply_my_action(&rel(M::Expired, false, P::None, false), Action::Request, false, false);
        assert_eq!((o.next.my_contact, o.signals.clone(), o.system_line), (M::Approved, vec![Signal::Accept], Some(SystemLine::RequestSent)));
        let o = apply_my_action(&rel(M::Expired, false, P::Approved, false), Action::Accept, true, false);
        assert_eq!((o.next.my_contact, o.signals.clone(), screen_mode(&o.next)), (M::Approved, vec![Signal::Accept], S::FullChat));
        let o = apply_my_action(&rel(M::None, false, P::Left, true), Action::Request, true, false);
        assert_eq!(o.signals, vec![Signal::Accept]);
        assert_eq!(o.next.peer_signal, P::None, "my new request supersedes their old no");

        // Accept.
        let o = apply_my_action(&rel(M::None, false, P::Approved, false), Action::Accept, true, false);
        assert_eq!(screen_mode(&o.next), S::FullChat);
        assert!(o.next.was_ever_mutual);
        assert_eq!(o.signals, vec![Signal::Accept]);
        assert_eq!(o.system_line, Some(SystemLine::RequestAccepted));

        // Decline clears their signal so a new accept reads as a new request.
        let o = apply_my_action(&rel(M::None, false, P::Approved, false), Action::Decline, true, false);
        assert_eq!((o.next.my_contact, o.next.peer_signal), (M::Declined, P::None));
        assert_eq!(o.signals, vec![Signal::Decline]);
        assert_eq!(screen_mode(&o.next), S::RequestDeclinedByMe);
        let again = apply_peer_signal(&o.next, Signal::Accept, 50, true, NOW);
        assert_eq!(screen_mode(&again.next), S::RequestReceived);

        // Block keeps contact and signal; unblock leaves the peer defined.
        let full = rel(M::Approved, false, P::Approved, true);
        let b = apply_my_action(&full, Action::Block, true, false);
        assert!(b.next.blocked);
        assert_eq!((b.next.my_contact, b.next.peer_signal), (M::Approved, P::Approved));
        assert_eq!(b.signals, vec![Signal::Block]);
        assert!(apply_my_action(&b.next, Action::Block, true, false).signals.is_empty(), "idempotent");
        let u = apply_my_action(&b.next, Action::Unblock, true, false);
        assert_eq!(u.signals, vec![Signal::Unblock, Signal::Accept]);
        assert_eq!(screen_mode(&u.next), S::FullChat);
        let stranger_blocked = rel(M::None, true, P::None, false);
        let u = apply_my_action(&stranger_blocked, Action::Unblock, false, false);
        assert_eq!(u.signals, vec![Signal::Unblock, Signal::ContactRemoved]);

        // Remove.
        let r = apply_my_action(&full, Action::Remove, true, false);
        assert_eq!(r.signals, vec![Signal::ContactRemoved]);
        assert_eq!((r.next.my_contact, r.next.peer_signal), (M::None, P::None));
        assert_eq!(screen_mode(&r.next), S::MutualReconnect);
        let pending = rel(M::Approved, false, P::None, false);
        assert_eq!(apply_my_action(&pending, Action::Remove, true, false).signals, vec![Signal::RequestCancelled]);
        assert!(apply_my_action(&pending, Action::Remove, false, false).signals.is_empty(), "never reveal a silent add");
        assert!(apply_my_action(&rel(M::Approved, true, P::Approved, true), Action::Remove, true, false).signals.is_empty(), "blocked: no signal");
    }

    #[test]
    fn block_is_symmetric() {
        // A blocks B. A drops B's messages; B (after the signal) cannot send
        // and drops A's messages too.
        let a = apply_my_action(&rel(M::Approved, false, P::Approved, true), Action::Block, true, false).next;
        let b = apply_peer_signal(&rel(M::Approved, false, P::Approved, true), Signal::Block, 10, true, NOW).next;
        assert!(matches!(decide(&a, true, 3, 20), InboundDecision::Drop(DropReason::BlockedByMe)));
        assert!(matches!(outbound_permission(&a, 3, true), OutboundPermission::Deny(DenyReason::Blocked)));
        assert!(matches!(decide(&b, true, 3, 20), InboundDecision::Drop(DropReason::BlockedByPeer)));
        assert!(matches!(outbound_permission(&b, 3, true), OutboundPermission::Deny(DenyReason::BlockedByPeer)));
        assert_eq!(screen_mode(&a), S::Blocked);
        assert_eq!(screen_mode(&b), S::BlockedByPeer);
    }

    #[test]
    fn own_signals_from_another_device() {
        let own = |r: &Relationship, s: Signal, at: i64| apply_own_signal(r, s, at).map(|o| o.next);
        let r = rel(M::None, false, P::Approved, false);
        let n = own(&r, Signal::Accept, 10).unwrap();
        assert_eq!(n.my_contact, M::Approved);
        assert!(n.was_ever_mutual);
        assert!(own(&n, Signal::Block, 10).is_none(), "not newer");
        let o = apply_own_signal(&n, Signal::Block, 11).unwrap();
        assert!(o.next.blocked && o.stood);
        let n = o.next;
        assert_eq!((n.decided_at, n.last_my_signal_at), (11, 11), "the copy carries the time of the decision");
        assert!(!own(&n, Signal::Unblock, 12).unwrap().blocked);
        // An unblock goes as the unblock and the accept after it; the
        // accept's copy came first, and the unblock's is stale after it.
        let o = apply_own_signal(&n, Signal::Accept, 13).unwrap();
        assert!(!o.next.blocked && o.stood, "an accept is never sent while I block");
        assert!(own(&o.next, Signal::Unblock, 12).is_none());
        assert!(!own(&n, Signal::ContactRemoved, 13).unwrap().blocked, "nor is a removal");
        // My removal elsewhere ends what their approval was for, as it did
        // there: no request comes back on this device.
        let n = own(&rel(M::Approved, false, P::Approved, true), Signal::ContactRemoved, 13).unwrap();
        assert_eq!((n.my_contact, n.peer_signal, screen_mode(&n)), (M::None, P::None, S::MutualReconnect));
        let n = own(&rel(M::Approved, false, P::Left, true), Signal::ContactRemoved, 13).unwrap();
        assert_eq!(n.peer_signal, P::Left, "their own ending stays");

        // Decided here after the copy was made (an expiry at 50): the copy
        // of an accept from 20 is older and changes nothing but the order
        // of copies.
        let expired = Relationship { decided_at: 50, last_my_signal_at: 10, ..rel(M::Expired, false, P::Approved, false) };
        let o = apply_own_signal(&expired, Signal::Accept, 20).unwrap();
        assert_eq!((o.next.my_contact, o.next.decided_at, o.next.last_my_signal_at, o.stood), (M::Expired, 50, 20, false));
        let o = apply_own_signal(&expired, Signal::Accept, 60).unwrap();
        assert_eq!((o.next.my_contact, o.next.decided_at, o.stood), (M::Approved, 60, true), "a newer copy stands");
        // The same second: the stricter decision, whichever came first;
        // the copy that lost did not stand, though it is dated the same.
        let o = apply_own_signal(&expired, Signal::Block, 50).unwrap();
        assert_eq!((o.next.blocked, o.next.my_contact, o.stood), (true, M::Expired, true));
        let o = apply_own_signal(&expired, Signal::Accept, 50).unwrap();
        assert_eq!((o.next.blocked, o.next.my_contact, o.stood), (false, M::Expired, false));
        let o = apply_own_signal(&expired, Signal::ContactRemoved, 50).unwrap();
        assert_eq!((o.next.my_contact, o.stood), (M::Expired, false), "a removal of the same second loses to the expiry");
    }

    #[test]
    fn names_round_trip() {
        for s in [Signal::Accept, Signal::Decline, Signal::Block, Signal::Unblock, Signal::ContactRemoved, Signal::RequestCancelled] {
            assert_eq!(Signal::parse(s.as_str()), Some(s));
        }
        assert_eq!(Signal::parse("nope"), None);
        assert_eq!(ScreenMode::RequestDeclinedByMe.as_str(), "request_declined_by_me");
        assert_eq!(MyContact::parse("expired"), Some(MyContact::Expired));
        assert_eq!(MyContact::Expired.as_str(), "expired");
        assert_eq!(DenyReason::WaitingApproval.as_str(), "dm_waiting_approval");
        assert_eq!(DenyReason::DeclinedByMe.as_str(), "dm_declined_by_me");
    }
}
