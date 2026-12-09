// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Receipts this device owes: which messages of the peers came, and up to
//! where a chat was read here. What is owed is taken from the store once
//! (`DmService::take_due_*`) and goes out as notes, one per peer and kind;
//! the session flushes them every few seconds, so a burst of messages costs
//! one note. A late receipt is worth nothing: it is given up after a day.

use crate::MessengerRuntime;
use messenger_core::traits::SystemClock;
use messenger_core::{Clock, Envelope, MessengerError, Outbound, Result};
use messenger_dm::{DmPeer, DmService};
use messenger_groups::GroupService;
use messenger_ingress::Outbox;
use nostr::key::Keys;
use std::time::Duration;

/// How often the session sends what is owed.
pub const RECEIPT_FLUSH_SECS: u64 = 2;
/// How long the outbox tries a receipt.
pub const RECEIPT_TTL_SECS: i64 = 86_400;
/// How long a relay keeps one (NIP-40 on the outer wrap).
pub const RECEIPT_EXPIRATION_SECS: i64 = 7 * 86_400;

pub(crate) const RECEIPT_FLUSH: Duration = Duration::from_secs(RECEIPT_FLUSH_SECS);

/// Queue every receipt that is owed now. Group read receipts are kept by
/// the group, not by a deadline: they are queued like any group event.
/// What was taken and could not be queued is owed again, so the next tick
/// tries it; one that fails does not hold up the others. The map of the
/// emoji I use rides the same tick to my other devices when it is due
/// (`crate::reactions`), so does my phone once a week (`crate::cards`)
/// and the widths of the panes when they changed (`crate::ui_prefs`),
/// and once a day the reactions to messages that never came are swept.
pub(crate) async fn flush(dm: &DmService, groups: &GroupService, outbox: &Outbox, keys: &Keys) -> Result<()> {
    let now = SystemClock.now().secs();
    let me = keys.public_key().to_hex();
    if let Err(e) = dm.prune_reactions_if_due(now).await {
        eprintln!("messenger reactions: {e}");
    }
    let mut queued = match crate::reactions::send_emoji_snapshot(dm, outbox, keys, now, false).await {
        Ok(sent) => sent,
        Err(e) => {
            eprintln!("messenger emoji: {e}");
            false
        }
    };
    match crate::cards::send_own_profile_if_due(dm, outbox, keys, now).await {
        Ok(sent) => queued |= sent,
        Err(e) => eprintln!("messenger own profile: {e}"),
    }
    match crate::ui_prefs::send_ui_prefs_if_due(dm, outbox, keys, now).await {
        Ok(sent) => queued |= sent,
        Err(e) => eprintln!("messenger ui prefs: {e}"),
    }
    for (chat_id, _, ids) in dm.take_due_delivered(now).await? {
        // A receipt is of the chat the messages came in: a private chat's
        // goes to its server, as they came.
        let Some(peer) = DmPeer::of_chat(&chat_id).filter(|p| p.key.as_hex() != me) else { continue };
        let note = Envelope::receipt_delivered(&ids);
        match note_to(dm, outbox, keys, &peer, &note, now).await {
            Ok(()) => queued = true,
            Err(e) => {
                eprintln!("messenger receipts: delivered to {}: {e}", peer.key.as_hex());
                if let Err(e) = dm.owe_delivered_again(&ids).await {
                    eprintln!("messenger receipts: delivered to {}, lost: {e}", peer.key.as_hex());
                }
            }
        }
    }
    for (chat_id, at) in dm.take_due_read().await? {
        let sent = if let Some(peer) = DmPeer::of_chat(&chat_id) {
            if peer.key.as_hex() == me {
                continue;
            }
            note_to(dm, outbox, keys, &peer, &Envelope::receipt_read(at), now).await
        } else if let Some(group) = chat_id.strip_prefix("group:") {
            match groups.prepare_read_receipt(keys, group, at).await {
                Ok(out) => outbox.enqueue(out).await.map(|_| ()),
                // A key someone who left still knows: not a word under it.
                // The read is owed again and said at a tick after the new
                // key came (the other devices of mine wait for it too).
                Err(MessengerError::Invalid(code)) if code == "group_key_stale" => {
                    if let Err(e) = dm.owe_read_again(&chat_id).await {
                        eprintln!("messenger receipts: read of {chat_id}, lost: {e}");
                    }
                    continue;
                }
                // Left, or no key yet: there is nobody to tell.
                Err(e) => {
                    eprintln!("messenger receipts: group {group}: {e}");
                    continue;
                }
            }
        } else {
            continue;
        };
        match sent {
            Ok(()) => queued = true,
            Err(e) => {
                eprintln!("messenger receipts: read of {chat_id}: {e}");
                if let Err(e) = dm.owe_read_again(&chat_id).await {
                    eprintln!("messenger receipts: read of {chat_id}, lost: {e}");
                }
            }
        }
    }
    if queued {
        outbox.kick();
    }
    Ok(())
}

async fn note_to(dm: &DmService, outbox: &Outbox, keys: &Keys, peer: &DmPeer, note: &Envelope, now: i64) -> Result<()> {
    outbox.enqueue_for(to_peer(dm, keys, peer, note, now).await?, RECEIPT_TTL_SECS).await?;
    Ok(())
}

/// The note to the peer of the chat, by the way of the chat: the inbox of
/// the home chat, the server of a private one.
async fn to_peer(dm: &DmService, keys: &Keys, peer: &DmPeer, note: &Envelope, now: i64) -> Result<Outbound> {
    let w = dm.wrap_note(keys, peer, &note.encode(), now, false, Some(now + RECEIPT_EXPIRATION_SECS)).await?;
    dm.route_to_peer(peer, w.to_peer).await
}

/// Runs for the life of a session.
pub(crate) async fn receipt_loop(dm: DmService, groups: GroupService, outbox: Outbox, keys: Keys) {
    loop {
        tokio::time::sleep(RECEIPT_FLUSH).await;
        if let Err(e) = flush(&dm, &groups, &outbox, &keys).await {
            eprintln!("messenger receipts: {e}");
        }
    }
}

impl MessengerRuntime {
    /// Send what is owed now instead of at the next tick. Nothing without a
    /// session: what is owed waits for one.
    pub async fn flush_receipts(&self) -> Result<()> {
        let Ok(keys) = self.session_keys().await else { return Ok(()) };
        flush(self.dm(), self.groups(), self.outbox(), &keys).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use messenger_core::inbound::Envelope as WireEnvelope;
    use messenger_core::{Context, DmInbound, EventId, EventSource, MessengerConfig, PubKey, RelayUrl, Timestamp};
    use messenger_testkit::MemorySecretStore;
    use nostr::nips::nip59::UnwrappedGift;
    use nostr::prelude::Event;
    use std::sync::Arc;

    /// A runtime with a session and one message of `peer`, as ingress hands
    /// it over; and the time it came.
    pub(crate) async fn with_a_message_of(peer: &Keys) -> (tempfile::TempDir, MessengerRuntime, i64) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        crate::servers::use_veydan_offline(&rt).await;
        let me = crate::testing::log_in(&rt).await.pubkey;
        assert!(rt.refresh_signer().await.unwrap());
        rt.dm().set_gate(false);

        let peer_pk = PubKey::parse(&peer.public_key().to_hex()).unwrap();
        let now = SystemClock.now().secs();
        let msg = DmInbound {
            envelope: WireEnvelope {
                wire_id: EventId::parse(&"11".repeat(32)).unwrap(),
                source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
                wire_created_at: Timestamp(now),
            },
            rumor_id: EventId::parse(&"22".repeat(32)).unwrap(),
            sender: peer_pk,
            recipients: vec![me.clone()],
            created_at: Timestamp(now),
            content: Envelope::text("hi").encode(),
            reply_to: None,
            rumor_kind: 14,
            srv: None,
            hybrid: false,
        };
        let ctx = Context { my_pubkey: me, session_started_at: Timestamp(now - 10), clock: Arc::new(SystemClock) };
        rt.dm().apply_inbound(msg, &ctx).await.unwrap();
        (dir, rt, now)
    }

    /// The notes queued for `peer`, in the order of their kind.
    async fn notes_for(rt: &MessengerRuntime, peer: &Keys, now: i64) -> Vec<Envelope> {
        let peer_pk = PubKey::parse(&peer.public_key().to_hex()).unwrap();
        let rows = messenger_store::outbox::due(rt.store(), i64::MAX / 4, 0).await.unwrap();
        let mut said = Vec::new();
        for r in &rows {
            let Ok(Outbound::PublishToInbox { recipient, event, .. }) = r.outbound() else { continue };
            assert_eq!(recipient, peer_pk);
            assert_eq!(r.expires_at, Some(r.created_at + RECEIPT_TTL_SECS), "a late receipt is given up");
            let ev: Event = serde_json::from_value(event.json.clone()).unwrap();
            let tag = |k: &str| ev.tags.iter().find(|t| t.kind() == k).and_then(|t| t.as_slice().get(1).cloned());
            assert_eq!(tag("silent").as_deref(), Some("1"), "a receipt wakes nobody");
            assert!(tag("expiration").and_then(|s| s.parse::<i64>().ok()).is_some_and(|at| at > now));
            let rumor = UnwrappedGift::from_gift_wrap(peer, &ev).unwrap().rumor;
            assert_eq!(rumor.kind.as_u16(), messenger_core::envelope::KIND_PEER_NOTE_RUMOR);
            said.push(Envelope::parse(&rumor.content).unwrap());
        }
        said.sort_by(|a, b| a.t.cmp(&b.t));
        said
    }

    #[tokio::test]
    async fn a_chat_read_here_leaves_as_notes_with_a_deadline() {
        let peer = Keys::generate();
        let (_dir, rt, now) = with_a_message_of(&peer).await;
        rt.chat_mark_read(&messenger_store::chats::dm_chat_id(&peer.public_key().to_hex(), None)).await.unwrap();

        let said = notes_for(&rt, &peer, now).await;
        assert_eq!(said, vec![Envelope::receipt_delivered(&["22".repeat(32)]), Envelope::receipt_read(now)]);

        rt.flush_receipts().await.unwrap();
        assert_eq!(notes_for(&rt, &peer, now).await, said, "nothing is owed twice");
        rt.shutdown().await;
    }

    /// Row 188 of §11 of internal/pq-plan.md: the same on two devices of
    /// the app ([`crate::testing::log_in_protected`]) over a local relay.
    /// The device holds the key of the peer (a receipt takes the key from
    /// what is held and asks nobody: one built before the key is held
    /// goes under NIP-44, internal/messenger-wire.md §0, «Что не под
    /// правилом»). The message of the peer comes in the hybrid form; the
    /// chat read here leaves its notes in hybrid wraps that open with the
    /// secret of the peer's account, and the peer's message shows read.
    #[tokio::test]
    async fn a_chat_read_on_the_device_of_the_app_leaves_as_hybrid_notes() {
        use crate::pqkeys::tests::{families::protected_on, friends, until, wraps_on};
        let relay = messenger_testkit::local_relay().await;
        let url = relay.url().await.as_str_without_trailing_slash().to_string();
        let (_a, rt, me) = protected_on(&[&url]).await;
        let (_p, peer, peer_pk) = protected_on(&[&url]).await;
        friends(&rt, &peer_pk).await;
        friends(&peer, &me).await;
        assert!(rt.pq_seal_key(&peer_pk, true).await.unwrap().is_some(), "the key of the peer is held");
        let sent = peer.dm_send_text(me.as_hex(), "hi", None).await.unwrap();
        assert_eq!(sent.seal.as_deref(), Some("hybrid"));
        until("the message is here", || async { rt.dm().message(&sent.id).await.unwrap().is_some() }).await;

        rt.chat_mark_read(&messenger_store::chats::dm_chat_id(peer_pk.as_hex(), None)).await.unwrap();
        until("the peer sees its message read", || async { peer.dm().message(&sent.id).await.unwrap().is_some_and(|m| m.read_at.is_some()) }).await;
        let keys = peer.session_keys().await.unwrap();
        let kem = peer.identity().pq().await.unwrap().unwrap().secret.kem();
        let mut said = Vec::new();
        for wrap in wraps_on(&url, &peer_pk).await {
            assert!(messenger_giftwrap::is_hybrid(&wrap.content), "nothing to the peer under NIP-44");
            let opened = messenger_giftwrap::open(&keys, Some(&kem), &wrap).expect("opens with the secret of the peer");
            if opened.rumor.kind.as_u16() == messenger_core::envelope::KIND_PEER_NOTE_RUMOR {
                said.push(Envelope::parse(&opened.rumor.content).unwrap());
            }
        }
        assert!(said.contains(&Envelope::receipt_delivered(std::slice::from_ref(&sent.id))), "{said:?}");
        assert!(said.iter().any(|e| e.t == messenger_core::envelope::T_RECEIPT_READ), "{said:?}");
        rt.shutdown().await;
        peer.shutdown().await;
    }

    #[tokio::test]
    async fn what_could_not_be_queued_goes_at_the_next_tick() {
        let peer = Keys::generate();
        let (_dir, rt, now) = with_a_message_of(&peer).await;
        // Where to reach the peer cannot be read for now: no note can be built.
        let pool = rt.store().pool();
        sqlx::query("ALTER TABLE msg_dm_routes RENAME TO msg_dm_routes_away").execute(pool).await.unwrap();
        rt.chat_mark_read(&messenger_store::chats::dm_chat_id(&peer.public_key().to_hex(), None)).await.unwrap();
        assert!(notes_for(&rt, &peer, now).await.is_empty());

        sqlx::query("ALTER TABLE msg_dm_routes_away RENAME TO msg_dm_routes").execute(pool).await.unwrap();
        rt.flush_receipts().await.unwrap();
        assert_eq!(
            notes_for(&rt, &peer, now).await,
            vec![Envelope::receipt_delivered(&["22".repeat(32)]), Envelope::receipt_read(now)],
            "both are owed still, and go now"
        );
        rt.shutdown().await;
    }
}
