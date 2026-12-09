// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The service notes of the module `cloud` to a contact
//! (internal/messenger-wire.md §3, "Восстановление доступа"): a rumor of
//! `KIND_PEER_NOTE_RUMOR`, quiet, no copy to myself, to a contact we both
//! chose to talk with. The wrap is the one receipts travel in; the outbox
//! carries it, without a term when the note names no `expiration` (a share
//! and a revoke wait for a device that may lie off for weeks), for as long
//! as the expiration says otherwise.

use messenger_core::envelope::Envelope;
use messenger_core::{MessengerError, Outbound, PubKey, Result};

use crate::MessengerRuntime;

/// The event the DM service hands such a note over with (`cloud.note`).
pub use messenger_dm::notes::UI_EVENT_CLOUD_NOTE;
/// The event the DM service tells of a card of the pinned bot with
/// (`cloud.card`); the card itself is a message of the bot's chat.
pub use messenger_dm::UI_EVENT_BOT_CARD;

impl MessengerRuntime {
    /// `envelope` to `peer` as a service note, sealed by the identity;
    /// `expiration` is the NIP-40 `expiration` of the outer wrap and the
    /// term of the outbox, unix seconds. Refused when `peer` is not a
    /// contact we both chose to talk with (`Invalid("not_approved")`).
    pub async fn send_peer_note(&self, peer: &PubKey, envelope: &Envelope, expiration: Option<i64>) -> Result<()> {
        self.send_peer_note_sealed(peer, envelope, expiration, false).await.map(|_| ())
    }

    /// [`Self::send_peer_note`] that says which wrap the note left in:
    /// `true` the hybrid one (the key of `peer` is held). With
    /// `hybrid_only` a note whose wrap would be a NIP-44 one is not queued
    /// at all (`Invalid("not_hybrid")`): the share of a Recovery Key
    /// decided hybrid never goes down to NIP-44 on its way
    /// (internal/cloud-recovery.md 8.7). A wrap that cannot be sealed is
    /// the error of the seal, and nothing is queued either.
    pub async fn send_peer_note_sealed(
        &self,
        peer: &PubKey,
        envelope: &Envelope,
        expiration: Option<i64>,
        hybrid_only: bool,
    ) -> Result<bool> {
        let keys = self.session_keys().await?;
        if !self.dm().recovery_notes_allowed(peer).await? {
            return Err(MessengerError::Invalid("not_approved".into()));
        }
        let now = self.clock_now();
        let wrapped = self.dm().wrap_note(&keys, peer, &envelope.encode(), now, false, expiration).await?;
        let hybrid = wrapped
            .to_peer
            .json
            .get("content")
            .and_then(serde_json::Value::as_str)
            .is_some_and(messenger_giftwrap::is_hybrid);
        if hybrid_only && !hybrid {
            return Err(MessengerError::Invalid("not_hybrid".into()));
        }
        let out = Outbound::PublishToInbox {
            recipient: peer.clone(),
            event: wrapped.to_peer,
            hint_relays: self.dm().hints(peer).await?,
        };
        match expiration {
            Some(at) if at > now => self.outbox().enqueue_for(out, at - now).await?,
            Some(_) => return Err(MessengerError::Invalid("the note has expired already".into())),
            None => self.outbox().enqueue(out).await?,
        };
        self.outbox().kick();
        Ok(hybrid)
    }

    /// The wrap a service note to `peer` would leave in, as
    /// [`Self::send_peer_note_sealed`] builds it: `true` hybrid. `wait`:
    /// after a real answer of the home relays about the key record of
    /// `peer` — a key held is the answer at once, every enabled home relay
    /// answered to its end without a record is `false` (decision D5; the
    /// rule of the home relays, `PqKeys::record_of`), any of them silent is
    /// a transport error and never `false`. Without it, what is held.
    pub async fn peer_note_hybrid(&self, peer: &PubKey, wait: bool) -> Result<bool> {
        if wait {
            let me = self.pq_me().await?;
            return self.pq.record_of(peer, &me).await;
        }
        Ok(self.pq_seal_key(peer, false).await?.is_some())
    }

    fn clock_now(&self) -> i64 {
        messenger_core::traits::Clock::now(&messenger_core::traits::SystemClock).secs()
    }
}
