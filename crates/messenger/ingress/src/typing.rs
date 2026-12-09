// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The ephemeral wrap of a «typing» to a person (`KIND_TYPING_WRAP`,
//! internal/messenger-wire.md §3 «Печатает…»): the shape of a gift wrap
//! under a kind the relays never keep. nostr's NIP-59 opens kind 1059
//! alone, so the same three steps are taken here by hand.

use messenger_core::envelope::KIND_TYPING_WRAP;
use nostr::key::Keys;
use nostr::prelude::*;

/// Opens a `KIND_TYPING_WRAP` to me: the sender (the signer of the seal)
/// and the rumor, with the checks of NIP-59 — the outer signature, the
/// seal a signed kind 13, the rumor's author the seal's signer
/// (`messenger_giftwrap::open_kind`, the one way a wrap is opened).
///
/// A «typing» is sealed with NIP-44 alone (decision D9 of
/// internal/pq-plan.md): no post-quantum key is offered here, so a content
/// framed as hybrid under this kind opens for nobody and is dropped — an
/// ephemeral event is never kept for later.
pub fn unwrap_typing(keys: &Keys, event: &Event) -> Result<(PublicKey, UnsignedEvent), String> {
    messenger_giftwrap::open_kind(keys, None, event, KIND_TYPING_WRAP).map(|opened| (opened.sender, opened.rumor)).map_err(|e| e.to_string())
}
