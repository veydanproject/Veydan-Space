// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Whose post-quantum keys this device knows, as the builders of wraps
//! ask it (internal/pq-plan.md §3, decisions D4 and D5;
//! internal/messenger-wire.md §0, «Внешний слой обёртки»).
//!
//! A wrap is sealed when its event is built, in the command that sends it
//! (its id is kept with the message, the outbox holds signed events), so
//! the choice between the hybrid seal and NIP-44 is made there, from what
//! the device holds at that moment: [`PqDirectory::key_of`]. The answer
//! `Some` is final for the wrap: it is hybrid, or the send fails. `None`
//! is «no key of this person is known», and the wrap is a NIP-44 one. An
//! `Err` is a failure of this device (its database), never «unknown»:
//! were it taken for one, a broken read would send NIP-44 to a key held.
//!
//! [`Ask`] says how far a miss may go. A message a person sends waits for
//! one question to the relays ([`Ask::Wait`]); everything the app sends by
//! itself (receipts, reactions, notes between devices, signals) takes what
//! is held and lets the question run behind it ([`Ask::Held`]).
//!
//! **Silence is not «no record»** (decision D4 as rewritten 2026-12-07,
//! row 138 of §11 of internal/pq-plan.md). A wrap that carries words or
//! a secret — a message a person sends, edits or takes back, a file, a
//! reaction, a pressed button, an accept with an invitation, an
//! invitation to a group — goes under NIP-44 only on the word of the
//! relays ([`PqDirectory::no_record`]: every relay that counts answered
//! the question to its end), and that twice over:
//!
//! - about my own account. The protection is on for everybody, so «this
//!   device knows no key of its account» is not «the account has none»:
//!   a new or restored device starts with nothing. It writes as a client
//!   without the layer does only once the relays said that its account
//!   has no key record, and said it in this session (the word of a
//!   session before is no word: the account may have got its key on
//!   another device since); until then the wrap is refused with
//!   [`OWN_KEY_UNKNOWN`];
//! - about the peer, whatever my own account has: no key of the peer
//!   held and no word that there is none refuses the wrap with
//!   [`PEER_KEY_UNKNOWN`]. An account without a record asks about its
//!   peer as any other: the wrap to a peer that has a key goes hybrid.
//!
//! Relays that did not answer, or none to ask, are no answer. The refusal
//! comes before anything is stored or uploaded: nothing leaves classical
//! because a relay was slow, and nothing is lost — the directory is told
//! ([`PqDirectory::word_wanted`]), keeps asking behind, and says when the
//! word came, so the person sends again. Under the gate of the ingress
//! nothing waits and nothing is refused, as before; the signals of a
//! call, the receipts and the notes between my own devices take what is
//! held ([`Ask::Held`]).
//!
//! Without a runtime (tests, tools) the directory is the table
//! `msg_pq_keys` alone ([`Kept`]); the runtime installs its own, which
//! knows the secret of this device and asks the relays
//! (`DmService::set_pq`).

use messenger_core::{MessengerError, PubKey, Result};
use messenger_giftwrap::KemPublicKey;
use messenger_store::{pq_keys, Store};

/// How far to go for a key this device does not hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// What is held, at once. A directory that can ask the relays does it
    /// behind the answer, for the next wrap.
    Held,
    /// What is held; when nothing is and the relays were not asked lately,
    /// they are asked first and the answer waits for them, a few seconds
    /// at most. A question that fails leaves «unknown». Never while an
    /// event is handled under the gate of the ingress
    /// (`messenger_core::inbound::gated`): there the directory of the
    /// runtime answers a peer's key as [`Ask::Held`], and refuses to
    /// answer for the key of my own account while no relay told it of the
    /// record (`DmService::seal_to_me`).
    Wait,
    /// As [`Ask::Wait`], for what the app builds on a person's action
    /// that is not a message (a reaction, a pressed button, an accept
    /// with an invitation, an invitation to a group, the notes of the
    /// channels): the relays are asked and waited for, but not again
    /// while a question to the same relays went without a whole answer a
    /// moment ago — many such notes in a row wait for a silent relay
    /// once, not each.
    Note,
}

/// The refusal of a message of a person to a peer of whom this device
/// holds no key and has no word of the relays that there is none, on a
/// device of an account that has the protection: the code is the whole
/// message of the error (`MessengerError::Invalid`), for the screen to
/// word («the protection of this person could not be checked, try again
/// when the connection is back»). Nothing was stored and nothing left.
pub const PEER_KEY_UNKNOWN: &str = "pq_peer_key_unknown";

/// The refusal of the same on a device that knows no key of its own
/// account and has no word of the relays that the account has none (a
/// new or restored device before its home relays answered): «the
/// protection of this account could not be checked yet». The sibling of
/// [`PEER_KEY_UNKNOWN`], and the whole message of the error as well.
pub const OWN_KEY_UNKNOWN: &str = "pq_own_key_unknown";

/// The post-quantum keys this device knows.
#[async_trait::async_trait]
pub trait PqDirectory: Send + Sync {
    /// The key to seal to `whom` with, for the account `me`; `server`: the
    /// private server of the chat, whose relays alone are asked about its
    /// peer (`None`: the home set). `whom == me` is the key of my own
    /// account: my copies and the notes to my devices.
    async fn key_of(&self, me: &PubKey, whom: &PubKey, server: Option<&str>, ask: Ask) -> Result<Option<KemPublicKey>>;

    /// Whether «no key of `whom` is held» is the word of the relays and
    /// not their silence: the relays of `server` (`None`: the home set)
    /// answered the question about the key record of `whom` to its end and
    /// brought none, lately enough to go by. Asked after [`Self::key_of`]
    /// answered `None`, before a wrap that carries words is sealed under
    /// NIP-44: with `whom == me`, of my own account (`false` refuses with
    /// [`OWN_KEY_UNKNOWN`]; a directory that asks relays goes by what
    /// they said in this session alone); of a peer (`false` refuses with
    /// [`PEER_KEY_UNKNOWN`]; the runtime goes by a «none» said within the
    /// hour and by no older one, whatever the relays do now). `true`
    /// where nothing asks any relay: the table kept is then all there is
    /// to know.
    async fn no_record(&self, _me: &PubKey, _whom: &PubKey, _server: Option<&str>) -> Result<bool> {
        Ok(true)
    }

    /// A wrap to `peer` was refused for want of the word of the relays
    /// ([`Self::no_record`]): a directory that asks relays keeps asking
    /// behind, and says when the word came (the runtime: the event
    /// `pq.peer_word`). Nothing by default.
    fn word_wanted(&self, _me: &PubKey, _peer: &PubKey, _server: Option<&str>) {}

    /// Whether a wrap this device seals to `key`, a key of its own
    /// account, is one it will not open itself when a relay brings it back
    /// (it holds no secret, or the secret of another key): such a wrap is
    /// named in `msg_pq_pending` when it is made, so that it is not
    /// counted among what others sent (`messenger_store::pq_pending`).
    /// `false` where nothing opens wraps at all.
    fn waits_for_own(&self, _key: &KemPublicKey) -> bool {
        false
    }
}

/// The key a row of `msg_pq_keys` keeps. Bytes that are no key are an
/// error, not «unknown»: the ratchet stores only keys it parsed, so such a
/// row is a damaged database, and a NIP-44 wrap to its owner would be the
/// downgrade the ratchet exists to refuse.
pub fn key_of_row(row: &pq_keys::PqKeyRow) -> Result<KemPublicKey> {
    KemPublicKey::from_bytes(&row.kem_key).map_err(|_| MessengerError::Storage("the post-quantum key kept does not read".into()))
}

/// The directory of a device without a runtime: the keys kept, nothing asked.
pub struct Kept(pub Store);

#[async_trait::async_trait]
impl PqDirectory for Kept {
    async fn key_of(&self, _me: &PubKey, whom: &PubKey, _server: Option<&str>, _ask: Ask) -> Result<Option<KemPublicKey>> {
        pq_keys::get(&self.0, whom.as_hex()).await?.as_ref().map(key_of_row).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::MAX_TEXT_BYTES;
    use crate::wrap::Wake;
    use crate::{DmPeer, DmService};
    use messenger_contacts::{ContactService, ProfileService};
    use messenger_core::outbound::WireEvent;
    use messenger_core::traits::SystemClock;
    use messenger_core::envelope::T_MEDIA;
    use messenger_core::{Envelope, MessengerError, Outbound};
    use messenger_giftwrap::{is_hybrid, open, KemSecret, Unopened};
    use messenger_store::messages as repo;
    use messenger_store::pq_pending;
    use nostr::nips::nip59::UnwrappedGift;
    use nostr::prelude::{Event, Keys};
    use std::sync::Arc;

    fn kem_of(byte: u8) -> KemSecret {
        veydan_pq::AccountSecret::from_bytes([byte; 32]).kem()
    }

    fn pk(keys: &Keys) -> PubKey {
        PubKey::parse(&keys.public_key().to_hex()).unwrap()
    }

    fn event_of(w: &WireEvent) -> Event {
        serde_json::from_value(w.json.clone()).unwrap()
    }

    fn event_in(out: &Outbound) -> Event {
        match out {
            Outbound::PublishToInbox { event, .. } | Outbound::PublishOwn { event } | Outbound::PublishScoped { event, .. } => event_of(event),
            other => panic!("not an event: {other:?}"),
        }
    }

    async fn service() -> DmService {
        let store = Store::open_in_memory().await.unwrap();
        let profiles = ProfileService::new(store.clone());
        let contacts = ContactService::new(store.clone(), profiles.clone());
        let dm = DmService::new(store, contacts, profiles, Arc::new(SystemClock));
        dm.set_gate(false);
        dm
    }

    /// The record of `who` as a relay brought it: through the ratchet.
    async fn keep(dm: &DmService, who: &Keys, kem: &KemSecret, generation: u32) -> pq_keys::Ratchet {
        let id = format!("{:064x}", generation as u64 + u64::from(kem.public_key().as_bytes()[0]) * 1_000);
        pq_keys::apply(dm.store(), pk(who).as_hex(), generation, kem.public_key().as_bytes(), &id, 1_700_000_000 + generation as i64, 1_700_000_100)
            .await
            .unwrap()
    }

    fn hybrid_for(event: &Event, keys: &Keys, kem: &KemSecret) -> bool {
        is_hybrid(&event.content) && open(keys, Some(kem), event).is_ok() && matches!(open(keys, None, event), Err(Unopened::Sealed))
    }

    fn classic_for(event: &Event, keys: &Keys) -> bool {
        !is_hybrid(&event.content) && UnwrappedGift::from_gift_wrap(keys, event).is_ok()
    }

    /// A message to a peer whose key is kept goes under the hybrid seal,
    /// one to a peer without a key under NIP-44 as a client without the
    /// layer writes it, and my own copy follows the key of my account.
    #[tokio::test]
    async fn the_service_seals_each_copy_to_the_key_kept_of_its_receiver() {
        let dm = service().await;
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let (alice_kem, bob_kem) = (kem_of(1), kem_of(2));
        keep(&dm, &bob, &bob_kem, 1).await;

        // Bob has a key, carol has none, and I have none yet.
        let to_bob = dm.prepare_text(&alice, pk(&bob), "to bob", None).await.unwrap();
        assert!(hybrid_for(&event_in(&to_bob.to_peer), &bob, &bob_kem));
        assert!(classic_for(&event_in(to_bob.to_self.as_ref().unwrap()), &alice));
        let to_carol = dm.prepare_text(&alice, pk(&carol), "to carol", None).await.unwrap();
        assert!(classic_for(&event_in(&to_carol.to_peer), &carol));
        assert!(classic_for(&event_in(to_carol.to_self.as_ref().unwrap()), &alice));

        // The record of my own account came: my copies follow it, also
        // the copy of a message to somebody without a key.
        keep(&dm, &alice, &alice_kem, 1).await;
        let again = dm.prepare_text(&alice, pk(&carol), "to carol again", None).await.unwrap();
        assert!(classic_for(&event_in(&again.to_peer), &carol));
        assert!(hybrid_for(&event_in(again.to_self.as_ref().unwrap()), &alice, &alice_kem));

        // An edit, a removal, a note and a note to my devices are sealed
        // by the same rule.
        let id = to_bob.message.id.clone();
        for prepared in [dm.prepare_edit(&alice, &id, "to bob, edited").await.unwrap(), dm.prepare_delete(&alice, &id).await.unwrap()] {
            assert!(hybrid_for(&event_in(&prepared.to_peer), &bob, &bob_kem));
            assert!(hybrid_for(&event_in(prepared.to_self.as_ref().unwrap()), &alice, &alice_kem));
        }
        let note = dm.wrap_note(&alice, pk(&bob), "{}", 1_700_000_000, true, None).await.unwrap();
        assert!(hybrid_for(&event_of(&note.to_peer), &bob, &bob_kem));
        assert!(hybrid_for(&event_of(note.to_self.as_ref().unwrap()), &alice, &alice_kem));
        let ring = dm.wrap_expiring(&alice, pk(&bob), "{}", 1_700_000_000, 1_700_000_060).await.unwrap();
        assert!(hybrid_for(&event_of(&ring.to_peer), &bob, &bob_kem));
        let signal = dm.wrap_as(&alice, pk(&carol), "{}", 1_700_000_000, None, Wake::Nobody).await.unwrap();
        assert!(classic_for(&event_of(&signal.to_peer), &carol));
        for own in [
            dm.wrap_own(&alice, "{}", 1_700_000_000).await.unwrap(),
            dm.wrap_own_on(&alice, "{}", 1_700_000_000, Some("0123456789abcdef")).await.unwrap(),
            dm.wrap_own_now(&alice, "{}", 1_700_000_000).await.unwrap(),
        ] {
            assert!(hybrid_for(&event_of(&own), &alice, &alice_kem));
        }
    }

    /// Decision D4: a key once kept is the key sealed to. A record of a
    /// lower generation does not bring the old key back, a greater one
    /// replaces it, and nothing in the table makes the wrap a NIP-44 one.
    #[tokio::test]
    async fn a_key_kept_is_never_sealed_past() {
        let dm = service().await;
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let (first, second, third) = (kem_of(1), kem_of(2), kem_of(3));
        keep(&dm, &bob, &second, 2).await;
        assert_eq!(keep(&dm, &bob, &first, 1).await, pq_keys::Ratchet::Older, "a lower generation");
        let w = dm.wrap_as(&alice, pk(&bob), "{}", 1, None, Wake::Peer).await.unwrap();
        assert!(hybrid_for(&event_of(&w.to_peer), &bob, &second));
        assert!(open(&bob, Some(&first), &event_of(&w.to_peer)).is_err());
        // Another key under the same generation: the one of the two that
        // stands by the rule of the ratchet is sealed to, whichever came
        // first (two devices of bob that made a secret each at one moment).
        let third_stands = pq_keys::outranks(third.public_key().as_bytes(), second.public_key().as_bytes());
        let outcome = keep(&dm, &bob, &third, 2).await;
        assert_eq!(outcome, if third_stands { pq_keys::Ratchet::Outranked { quiet: true } } else { pq_keys::Ratchet::Conflict });
        let w = dm.wrap_as(&alice, pk(&bob), "{}", 1, None, Wake::Peer).await.unwrap();
        assert!(hybrid_for(&event_of(&w.to_peer), &bob, if third_stands { &third } else { &second }));
        assert_eq!(keep(&dm, &bob, &second, 2).await, if third_stands { pq_keys::Ratchet::Conflict } else { pq_keys::Ratchet::Confirmed });
        // A greater generation is the key from then on.
        assert!(matches!(keep(&dm, &bob, &third, 3).await, pq_keys::Ratchet::Changed { .. }));
        let w = dm.wrap_as(&alice, pk(&bob), "{}", 1, None, Wake::Peer).await.unwrap();
        assert!(hybrid_for(&event_of(&w.to_peer), &bob, &third));
    }

    /// A row whose key does not read is a failure of the send, not a
    /// reason for NIP-44.
    #[tokio::test]
    async fn a_damaged_key_fails_the_send_and_seals_nothing() {
        let dm = service().await;
        let (alice, bob) = (Keys::generate(), Keys::generate());
        // The ratchet keeps the bytes it is given; the runtime gives it
        // parsed keys only, so such a row is a damaged database.
        pq_keys::apply(dm.store(), pk(&bob).as_hex(), 1, &[1, 2], &"0".repeat(64), 1_700_000_000, 1_700_000_100).await.unwrap();
        assert!(matches!(dm.wrap_as(&alice, pk(&bob), "{}", 1, None, Wake::Peer).await, Err(MessengerError::Storage(_))));
        assert!(matches!(dm.prepare_text(&alice, pk(&bob), "hi", None).await, Err(MessengerError::Storage(_))));
        let chat = DmPeer::home(pk(&bob)).chat_id();
        assert!(dm.messages(&chat, None, 10).await.unwrap().is_empty(), "nothing was stored");
    }

    /// The JSON of the rumor inside the peer's copy, in bytes: the size
    /// of a message as a wrap counts it.
    fn rumor_bytes(sent: &crate::service::Prepared, keys: &Keys, kem: Option<&KemSecret>) -> usize {
        open(keys, kem, &event_in(&sent.to_peer)).unwrap().rumor.as_json().len()
    }

    /// A text of `MAX_TEXT_BYTES` bytes of which `breaks` are line breaks
    /// (three bytes each in the JSON of a rumor), none at its ends.
    fn text_with_breaks(breaks: usize) -> String {
        "a\n".repeat(breaks) + &"a".repeat(MAX_TEXT_BYTES - 2 * breaks)
    }

    /// A message whose wrap would be more than one event of a relay is
    /// refused as too long before anything is stored, whichever form the
    /// wrap would have had: with a key of the peer it is not sent under
    /// NIP-44 in place of the hybrid seal, and without one it is not built
    /// as a NIP-44 wrap of 150 KB, which a relay answers `invalid: event
    /// too large` three times before the message is shown as failed.
    #[tokio::test]
    async fn a_message_too_long_for_one_event_is_refused_in_either_form_before_it_is_stored() {
        let dm = service().await;
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let bob_kem = kem_of(2);
        keep(&dm, &bob, &bob_kem, 1).await;
        let largest = "a".repeat(MAX_TEXT_BYTES);
        let sent = dm.prepare_text(&alice, pk(&bob), &largest, None).await.unwrap();
        assert!(hybrid_for(&event_in(&sent.to_peer), &bob, &bob_kem));
        let plain = dm.prepare_text(&alice, pk(&carol), &largest, None).await.unwrap();
        assert!(classic_for(&event_in(&plain.to_peer), &carol));

        // Half of the largest text line breaks: a rumor of 65 KB, whose
        // NIP-44 wrap would be an event of 153 KB.
        let escaped = "a\n".repeat(MAX_TEXT_BYTES / 2 - 1) + "a";
        // And the first text past the largest rumor.
        let room = messenger_giftwrap::MAX_RUMOR_BYTES - rumor_bytes(&plain, &carol, None);
        let over = text_with_breaks(room / 2 + 1);
        assert_eq!(over.len(), MAX_TEXT_BYTES);
        for text in [&escaped, &over] {
            for peer in [&bob, &carol] {
                match dm.prepare_text(&alice, pk(peer), text, None).await {
                    Err(MessengerError::Invalid(why)) => assert_eq!(why, "message is too long"),
                    other => panic!("{:?}", other.map(|p| p.tracking_id)),
                }
                // An edit of what went into such a text, the same.
                let id = if peer.public_key() == bob.public_key() { &sent.message.id } else { &plain.message.id };
                match dm.prepare_edit(&alice, id, text).await {
                    Err(MessengerError::Invalid(why)) => assert_eq!(why, "message is too long"),
                    other => panic!("{:?}", other.map(|p| p.tracking_id)),
                }
            }
        }
        for peer in [&bob, &carol] {
            let chat = DmPeer::home(pk(peer)).chat_id();
            let kept = dm.messages(&chat, None, 10).await.unwrap();
            assert_eq!(kept.len(), 1, "only the one that went");
            assert_eq!(kept[0].text.as_deref(), Some(largest.as_str()), "and no edit touched it");
        }
    }

    /// Whatever a NIP-44 wrap carries, the hybrid wrap carries: the two
    /// forms hold a rumor of the same size, the largest one event of a
    /// relay takes (`MAX_RUMOR_BYTES`, 57344 bytes). The largest text
    /// with as many escaped characters as that allows, and a file with the
    /// largest preview, the longest list of parts a file sent from here
    /// has and a caption up to the same bound, go to a peer with a key
    /// under the hybrid seal as they go to one without under NIP-44; one
    /// byte more goes to neither. (Before the extended length of
    /// `veydan-pq` the hybrid form ended at a rumor of 40960 bytes.)
    #[tokio::test]
    async fn what_a_nip44_wrap_carries_the_hybrid_wrap_carries() {
        use messenger_giftwrap::{MAX_EVENT_BYTES, MAX_RUMOR_BYTES};
        let dm = service().await;
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let (alice_kem, bob_kem) = (kem_of(1), kem_of(2));
        keep(&dm, &bob, &bob_kem, 1).await;
        let fits_an_event = |sent: &crate::service::Prepared| {
            for out in [&sent.to_peer, sent.to_self.as_ref().unwrap()] {
                let bytes = event_in(out).as_json().len();
                assert!((100_000..=MAX_EVENT_BYTES).contains(&bytes), "{bytes}");
            }
        };

        // The text. With no line break its rumor is some 33 KB; each line
        // break adds two bytes, up to the largest rumor exactly.
        let plain = dm.prepare_text(&alice, pk(&carol), &text_with_breaks(0), None).await.unwrap();
        let room = MAX_RUMOR_BYTES - rumor_bytes(&plain, &carol, None);
        assert_eq!(room % 2, 0, "the test counts on two bytes a line break");
        let most = text_with_breaks(room / 2);
        let classic = dm.prepare_text(&alice, pk(&carol), &most, None).await.unwrap();
        assert!(classic_for(&event_in(&classic.to_peer), &carol));
        assert_eq!(rumor_bytes(&classic, &carol, None), MAX_RUMOR_BYTES);
        fits_an_event(&classic);
        let hybrid = dm.prepare_text(&alice, pk(&bob), &most, None).await.unwrap();
        assert!(hybrid_for(&event_in(&hybrid.to_peer), &bob, &bob_kem));
        assert_eq!(rumor_bytes(&hybrid, &bob, Some(&bob_kem)), MAX_RUMOR_BYTES);
        fits_an_event(&hybrid);
        assert_eq!(hybrid.message.text.as_deref(), Some(most.as_str()));
        // 16384 bytes past what a seal of 65535 bytes held.
        const { assert!(MAX_RUMOR_BYTES == 40_960 + 16_384) };

        // The file: a preview of 16 KiB (`messenger_media::descriptor::
        // MAX_THUMB_BYTES`, 21848 characters of base64), 128 parts (a file
        // just under 1 GiB in parts of 8 MiB, the longest list
        // `chunk_size_for` gives a file sent from here) and a caption.
        let media = |caption: &str| {
            let chunks: Vec<serde_json::Value> = (0..128).map(|i| serde_json::json!({ "sha256": format!("{i:064x}"), "size": 8_388_624u64 })).collect();
            Envelope::new(T_MEDIA)
                .with("kind", "video")
                .with("name", "я".repeat(116) + ".mp4")
                .with("mime", "video/mp4")
                .with("size", 1_073_741_823u64)
                .with("sha256", "ab".repeat(32))
                .with("chunk_size", 8_388_608u64)
                .with("chunks", chunks)
                .with("algo", "aes-256-gcm")
                .with("key", "A".repeat(43) + "=")
                .with("iv", "A".repeat(16))
                .with("servers", serde_json::json!(["https://media.example/bucket", "https://media-2.example/bucket"]))
                .with("caption", caption)
                .with("batch", "b".repeat(64))
                .with("pos", 9)
                .with("dim", serde_json::json!([3840, 2160]))
                .with("duration_ms", 86_400_000u64)
                .with("thumb", "/9j/".to_string() + &"A".repeat(21_844))
        };
        let send = |peer: &Keys, caption: String| {
            let (dm, alice, to) = (&dm, &alice, pk(peer));
            async move { dm.prepare_visible(alice, to, media(&caption), repo::CT_MEDIA, Some(caption.clone()), None, Some("{}".into())).await }
        };
        let bare = send(&carol, "c".into()).await.unwrap();
        let fixed = rumor_bytes(&bare, &carol, None) - 1;
        assert!((34_000..40_000).contains(&fixed), "{fixed}: the preview and the parts alone");
        let room = MAX_RUMOR_BYTES - fixed;
        let classic = send(&carol, "c".repeat(room)).await.unwrap();
        assert!(classic_for(&event_in(&classic.to_peer), &carol));
        assert_eq!(rumor_bytes(&classic, &carol, None), MAX_RUMOR_BYTES);
        fits_an_event(&classic);
        let hybrid = send(&bob, "c".repeat(room)).await.unwrap();
        assert!(hybrid_for(&event_in(&hybrid.to_peer), &bob, &bob_kem));
        fits_an_event(&hybrid);
        let opened = open(&bob, Some(&bob_kem), &event_in(&hybrid.to_peer)).unwrap();
        assert_eq!(opened.rumor.content, media(&"c".repeat(room)).encode());

        // My own copy under the hybrid seal as well, once my key is known.
        keep(&dm, &alice, &alice_kem, 1).await;
        let both = send(&bob, "c".repeat(room)).await.unwrap();
        assert!(hybrid_for(&event_in(&both.to_peer), &bob, &bob_kem));
        assert!(hybrid_for(&event_in(both.to_self.as_ref().unwrap()), &alice, &alice_kem));
        fits_an_event(&both);

        // One byte more of caption: to neither, and nothing is stored.
        for peer in [&bob, &carol] {
            let chat = DmPeer::home(pk(peer)).chat_id();
            let before = dm.messages(&chat, None, 50).await.unwrap().len();
            match send(peer, "c".repeat(room + 1)).await {
                Err(MessengerError::Invalid(why)) => assert_eq!(why, "message is too long"),
                other => panic!("{:?}", other.map(|p| p.tracking_id)),
            }
            assert_eq!(dm.messages(&chat, None, 50).await.unwrap().len(), before);
        }
    }

    /// A wrap opened as the ingress opens it (`messenger_giftwrap::open`,
    /// whose `hybrid` the classifier hands on as it is:
    /// `messenger_ingress::classify`), for the handler of the chats.
    fn inbound_of(keys: &Keys, kem: Option<&KemSecret>, event: &Event) -> messenger_core::DmInbound {
        use messenger_core::{EventId, EventSource, RelayUrl, Timestamp};
        let opened = open(keys, kem, event).expect("opens");
        let mut rumor = opened.rumor.clone();
        rumor.ensure_id();
        let tagged = |kind: &str| rumor.tags.iter().filter(|t| t.kind() == kind).filter_map(|t| t.as_slice().get(1).cloned()).collect::<Vec<_>>();
        messenger_core::DmInbound {
            envelope: messenger_core::inbound::Envelope {
                wire_id: EventId::parse(&event.id.to_hex()).unwrap(),
                source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
                wire_created_at: Timestamp(event.created_at.as_secs() as i64),
            },
            rumor_id: EventId::parse(&rumor.id.unwrap().to_hex()).unwrap(),
            sender: PubKey::parse(&opened.sender.to_hex()).unwrap(),
            recipients: tagged("p").iter().filter_map(|p| PubKey::parse(p)).collect(),
            created_at: Timestamp(rumor.created_at.as_secs() as i64),
            content: rumor.content.clone(),
            reply_to: tagged("e").first().and_then(|e| EventId::parse(e)),
            rumor_kind: rumor.kind.as_u16(),
            srv: None,
            hybrid: opened.hybrid,
        }
    }

    fn ctx_of(me: &Keys) -> messenger_core::Context {
        messenger_core::Context { my_pubkey: pk(me), session_started_at: messenger_core::Timestamp(0), clock: Arc::new(SystemClock) }
    }

    /// What the page was told of the mark of the chat ([`crate::UI_EVENT_PQ_PEER_SEAL`]).
    fn peer_seal_told(effects: &[messenger_core::Effect]) -> Vec<serde_json::Value> {
        effects
            .iter()
            .filter_map(|e| match e {
                messenger_core::Effect::Emit(u) if u.name == crate::UI_EVENT_PQ_PEER_SEAL => Some(u.payload.clone()),
                _ => None,
            })
            .collect()
    }

    /// Row 137 of internal/pq-plan.md §11. Every message of a chat keeps
    /// how its wrap came, the page is shown it (`MessageView.seal`), and
    /// the mark of the chat follows the newest message of the peer: one
    /// under NIP-44 takes it away and says so, the next hybrid one gives
    /// it back. Wraps built by the service and opened by the opener of the
    /// ingress, as between two devices.
    #[tokio::test]
    async fn an_incoming_message_keeps_how_its_wrap_came_and_a_classical_one_takes_the_mark_of_the_chat() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let (alice_kem, bob_kem) = (kem_of(1), kem_of(2));
        // Two devices of alice: one knows the key of bob, the other (new,
        // or restored) does not and writes as a client without the layer.
        let knows = service().await;
        keep(&knows, &bob, &bob_kem, 1).await;
        keep(&knows, &alice, &alice_kem, 1).await;
        let knows_not = service().await;
        // Bob's device holds his secret, his own record and the key of alice.
        let at_bob = service().await;
        keep(&at_bob, &alice, &alice_kem, 1).await;
        keep(&at_bob, &bob, &bob_kem, 1).await;
        let ctx = ctx_of(&bob);
        let weak_for_bob = {
            let (at_bob, bob, alice) = (at_bob.clone(), pk(&bob), pk(&alice));
            move || {
                let (at_bob, bob, alice) = (at_bob.clone(), bob.clone(), alice.clone());
                async move { at_bob.peer_classical(&bob, &alice).await.unwrap() }
            }
        };
        let take = |sent: &crate::Prepared| {
            let msg = inbound_of(&bob, Some(&bob_kem), &event_in(&sent.to_peer));
            let (at_bob, ctx) = (at_bob.clone(), ctx.clone());
            async move { at_bob.apply_inbound(msg, &ctx).await.unwrap() }
        };
        let seal_at_bob = |id: String| {
            let at_bob = at_bob.clone();
            async move { at_bob.message(&id).await.unwrap().unwrap().seal }
        };
        assert!(!weak_for_bob().await, "nothing came yet");

        let first = knows.prepare_text(&alice, pk(&bob), "under both seals", None).await.unwrap();
        assert!(hybrid_for(&event_in(&first.to_peer), &bob, &bob_kem));
        let fx = take(&first).await;
        assert_eq!(seal_at_bob(first.message.id.clone()).await.as_deref(), Some("hybrid"));
        assert_eq!(peer_seal_told(&fx), Vec::<serde_json::Value>::new(), "nothing changed for the mark");
        assert!(!weak_for_bob().await);

        // The device that does not know the key of bob: NIP-44, and it is said.
        let weak = knows_not.prepare_text(&alice, pk(&bob), "under the classic seal alone", None).await.unwrap();
        assert!(classic_for(&event_in(&weak.to_peer), &bob));
        let fx = take(&weak).await;
        assert_eq!(seal_at_bob(weak.message.id.clone()).await.as_deref(), Some("classical"));
        let shown = fx
            .iter()
            .find_map(|e| match e {
                messenger_core::Effect::Emit(u) if u.name == crate::UI_EVENT_DM_MESSAGE => Some(u.payload["message"]["seal"].clone()),
                _ => None,
            })
            .expect("the message is told to the page");
        assert_eq!(shown, "classical", "the page hears it with the message");
        assert_eq!(peer_seal_told(&fx), vec![serde_json::json!({ "peer": pk(&alice).as_hex(), "classical": true })]);
        assert!(weak_for_bob().await, "the mark of the chat is not claimed over it");
        // The message before it stays what it was.
        assert_eq!(seal_at_bob(first.message.id.clone()).await.as_deref(), Some("hybrid"));

        // One more of the same says nothing new; the next hybrid one gives the mark back.
        let weak_again = knows_not.prepare_text(&alice, pk(&bob), "again", None).await.unwrap();
        assert_eq!(peer_seal_told(&take(&weak_again).await), Vec::<serde_json::Value>::new());
        let back = knows.prepare_text(&alice, pk(&bob), "under both again", None).await.unwrap();
        // Not dated before what bob holds (one clock, and each chat dates
        // its next message after its last); of two of one second the one
        // that came later is the newer.
        let fx = take(&back).await;
        assert_eq!(peer_seal_told(&fx), vec![serde_json::json!({ "peer": pk(&alice).as_hex(), "classical": false })]);
        assert!(!weak_for_bob().await);
        assert_eq!(seal_at_bob(back.message.id.clone()).await.as_deref(), Some("hybrid"));
    }

    /// A second wrap of a message, or an edit of it, that came under
    /// NIP-44 makes the message classical: its words travelled that way.
    /// A rumor read again from the archive says nothing of its wrap.
    #[tokio::test]
    async fn a_classical_copy_or_edit_makes_a_message_classical_and_the_archive_says_nothing() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let (alice_kem, bob_kem) = (kem_of(1), kem_of(2));
        let knows = service().await;
        keep(&knows, &bob, &bob_kem, 1).await;
        let at_bob = service().await;
        keep(&at_bob, &alice, &alice_kem, 1).await;
        keep(&at_bob, &bob, &bob_kem, 1).await;
        let ctx = ctx_of(&bob);
        let seal_of = |id: &str| {
            let (at_bob, id) = (at_bob.clone(), id.to_string());
            async move { at_bob.message(&id).await.unwrap().unwrap().seal }
        };

        let (one, two) = (
            knows.prepare_text(&alice, pk(&bob), "one", None).await.unwrap(),
            knows.prepare_text(&alice, pk(&bob), "two", None).await.unwrap(),
        );
        for sent in [&one, &two] {
            at_bob.apply_inbound(inbound_of(&bob, Some(&bob_kem), &event_in(&sent.to_peer)), &ctx).await.unwrap();
            assert_eq!(seal_of(&sent.message.id).await.as_deref(), Some("hybrid"));
        }

        // The same rumor of «one» in a NIP-44 wrap (another device of alice sends it again).
        let row = repo::get(knows.store(), &one.message.id).await.unwrap().unwrap();
        let again = crate::wrap::wrap_as_to(&alice, pk(&bob), &row.envelope_json, row.created_at, None, Wake::Peer, &crate::wrap::SealTo::classic()).unwrap();
        assert_eq!(again.rumor_id.as_hex(), one.message.id, "the very message");
        let fx = at_bob.apply_inbound(inbound_of(&bob, Some(&bob_kem), &event_of(&again.to_peer)), &ctx).await.unwrap();
        assert_eq!(seal_of(&one.message.id).await.as_deref(), Some("classical"));
        assert!(
            fx.iter().any(|e| matches!(e, messenger_core::Effect::Emit(u) if u.name == crate::UI_EVENT_DM_UPDATED && u.payload["message_id"] == one.message.id.as_str())),
            "the page reads the message again"
        );
        assert_eq!(peer_seal_told(&fx), Vec::<serde_json::Value>::new(), "«two» is the newest, and it came under both seals");

        // An edit of «two» under NIP-44: the words it shows now came that way.
        let edit = Envelope::edit(&two.message.id, "two, edited").encode();
        let edited = crate::wrap::wrap_as_to(&alice, pk(&bob), &edit, two.message.created_at + 5, None, Wake::Nobody, &crate::wrap::SealTo::classic()).unwrap();
        let fx = at_bob.apply_inbound(inbound_of(&bob, Some(&bob_kem), &event_of(&edited.to_peer)), &ctx).await.unwrap();
        let view = at_bob.message(&two.message.id).await.unwrap().unwrap();
        assert_eq!((view.text.as_deref(), view.seal.as_deref()), (Some("two, edited"), Some("classical")));
        assert_eq!(peer_seal_told(&fx), vec![serde_json::json!({ "peer": pk(&alice).as_hex(), "classical": true })]);

        // From the archive: the rumor alone, whatever its wrap was.
        let archived = knows.prepare_text(&alice, pk(&bob), "from the archive", None).await.unwrap();
        let weak = crate::wrap::wrap_as_to(&alice, pk(&bob), &Envelope::text("x").encode(), archived.message.created_at + 50, None, Wake::Peer, &crate::wrap::SealTo::classic()).unwrap();
        for (event, hybrid) in [(event_in(&archived.to_peer), true), (event_of(&weak.to_peer), false)] {
            let mut msg = inbound_of(&bob, Some(&bob_kem), &event);
            assert_eq!(msg.hybrid, hybrid);
            // As `ArchivedEvent::dm` hands it on: the word of the wrap is not kept.
            msg.envelope.source = messenger_core::EventSource::Archive;
            msg.hybrid = false;
            let id = msg.rumor_id.as_hex().to_string();
            let fx = at_bob.apply_inbound(msg, &ctx).await.unwrap();
            assert_eq!(seal_of(&id).await, None, "not known");
            assert_eq!(peer_seal_told(&fx), Vec::<serde_json::Value>::new());
        }
    }

    /// My own message keeps how this device sealed its two copies; one
    /// made on another device of mine says only what its copy to me shows.
    #[tokio::test]
    async fn my_own_message_keeps_how_its_copies_were_sealed() {
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let (alice_kem, bob_kem) = (kem_of(1), kem_of(2));
        let dm = service().await;
        keep(&dm, &bob, &bob_kem, 1).await;
        // My own copy is still a NIP-44 one: the message is not under both seals.
        let half = dm.prepare_text(&alice, pk(&bob), "half", None).await.unwrap();
        assert_eq!(half.message.seal.as_deref(), Some("classical"));
        keep(&dm, &alice, &alice_kem, 1).await;
        let both = dm.prepare_text(&alice, pk(&bob), "both", None).await.unwrap();
        assert_eq!(both.message.seal.as_deref(), Some("hybrid"));
        let to_carol = dm.prepare_text(&alice, pk(&carol), "carol has no key", None).await.unwrap();
        assert_eq!(to_carol.message.seal.as_deref(), Some("classical"));
        // An edit that went under both seals leaves a classical message classical.
        let edited = dm.prepare_edit(&alice, &half.message.id, "half, edited").await.unwrap();
        assert_eq!(edited.message.seal.as_deref(), Some("classical"));

        // Another device of alice takes her copies: a hybrid one tells
        // nothing of the copy bob got, a NIP-44 one tells enough.
        let other = service().await;
        let ctx = ctx_of(&alice);
        for (sent, seal) in [(&both, None), (&to_carol, None)] {
            let own = event_in(sent.to_self.as_ref().unwrap());
            assert!(hybrid_for(&own, &alice, &alice_kem));
            other.apply_inbound(inbound_of(&alice, Some(&alice_kem), &own), &ctx).await.unwrap();
            assert_eq!(other.message(&sent.message.id).await.unwrap().unwrap().seal.as_deref(), seal);
        }
        let own = event_in(half.to_self.as_ref().unwrap());
        assert!(classic_for(&own, &alice));
        other.apply_inbound(inbound_of(&alice, Some(&alice_kem), &own), &ctx).await.unwrap();
        assert_eq!(other.message(&half.message.id).await.unwrap().unwrap().seal.as_deref(), Some("classical"));
        keep(&other, &alice, &alice_kem, 1).await;
        keep(&other, &bob, &bob_kem, 1).await;
        assert!(!other.peer_classical(&pk(&alice), &pk(&bob)).await.unwrap(), "my own messages say nothing of how bob writes");
    }

    /// What the peer wrote under NIP-44 before both keys were here is
    /// history: each message is marked, and the mark of the chat, which
    /// speaks of the time since, is not taken away by it.
    #[tokio::test]
    async fn a_classical_message_from_before_both_keys_takes_no_mark_away() {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let (alice_kem, bob_kem) = (kem_of(1), kem_of(2));
        let knows_not = service().await;
        let at_bob = service().await;
        let ctx = ctx_of(&bob);
        let weak = || {
            let (at_bob, bob, alice) = (at_bob.clone(), pk(&bob), pk(&alice));
            async move { at_bob.peer_classical(&bob, &alice).await.unwrap() }
        };
        // Alice wrote while bob had no key: NIP-44, by decision D5.
        let before = knows_not.prepare_text(&alice, pk(&bob), "before", None).await.unwrap();
        let fx = at_bob.apply_inbound(inbound_of(&bob, None, &event_in(&before.to_peer)), &ctx).await.unwrap();
        assert_eq!(at_bob.message(&before.message.id).await.unwrap().unwrap().seal.as_deref(), Some("classical"), "marked by itself");
        assert_eq!(peer_seal_told(&fx), Vec::<serde_json::Value>::new());
        assert!(!weak().await, "no key of anybody: no mark to take away");
        // Both keys come to this device later than the message is dated.
        let later = before.message.created_at + 10;
        for (who, kem) in [(&alice, &alice_kem), (&bob, &bob_kem)] {
            pq_keys::apply(at_bob.store(), pk(who).as_hex(), 1, kem.public_key().as_bytes(), &"1".repeat(64), later, later).await.unwrap();
        }
        assert!(!weak().await, "what came before both keys is history");
        assert_eq!(at_bob.message(&before.message.id).await.unwrap().unwrap().seal.as_deref(), Some("classical"));
        // The same device of alice writes again, dated after both keys: now it counts.
        let content = Envelope::text("after").encode();
        let after = crate::wrap::wrap_as_to(&alice, pk(&bob), &content, later + 1, None, Wake::Peer, &crate::wrap::SealTo::classic()).unwrap();
        let fx = at_bob.apply_inbound(inbound_of(&bob, Some(&bob_kem), &event_of(&after.to_peer)), &ctx).await.unwrap();
        assert_eq!(peer_seal_told(&fx), vec![serde_json::json!({ "peer": pk(&alice).as_hex(), "classical": true })]);
        assert!(weak().await);
    }

    /// The directory of a device with relays: the keys kept, as the
    /// runtime's reads them, and what the relays said of those it holds
    /// no key of — whether they have no record (`told`), and the same of
    /// my own account (`own`). It counts the words asked for (`asked`) and
    /// notes whose word a refusal left wanted (`wanted`).
    struct Meeting {
        kept: Kept,
        told: std::sync::atomic::AtomicBool,
        own: std::sync::atomic::AtomicBool,
        asked: std::sync::atomic::AtomicUsize,
        wanted: std::sync::Mutex<Vec<String>>,
    }

    impl Meeting {
        fn of(dm: &DmService, told: bool) -> Arc<Self> {
            Arc::new(Self { kept: Kept(dm.store().clone()), told: told.into(), own: false.into(), asked: 0.into(), wanted: Default::default() })
        }

        fn wanted(&self) -> Vec<String> {
            std::mem::take(&mut *self.wanted.lock().unwrap())
        }
    }

    #[async_trait::async_trait]
    impl PqDirectory for Meeting {
        async fn key_of(&self, me: &PubKey, whom: &PubKey, server: Option<&str>, ask: Ask) -> Result<Option<KemPublicKey>> {
            self.kept.key_of(me, whom, server, ask).await
        }

        async fn no_record(&self, me: &PubKey, whom: &PubKey, _server: Option<&str>) -> Result<bool> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(if whom == me { &self.own } else { &self.told }.load(std::sync::atomic::Ordering::SeqCst))
        }

        fn word_wanted(&self, _me: &PubKey, peer: &PubKey, _server: Option<&str>) {
            self.wanted.lock().unwrap().push(peer.as_hex().to_string());
        }
    }

    fn refused_as_unknown<T: std::fmt::Debug>(r: &Result<T>) -> bool {
        matches!(r, Err(MessengerError::Invalid(code)) if code == PEER_KEY_UNKNOWN)
    }

    /// Row 138 of internal/pq-plan.md §11: silence is not «no record». A
    /// device that knows a key of its own account and holds none of the
    /// peer's sends a person's message under NIP-44 only on the word of
    /// the relays that the peer has no record; without that word the
    /// message, its edit and its taking back are refused, and nothing is
    /// stored or named. Before the rule each of them left under NIP-44.
    #[tokio::test]
    async fn a_protected_device_sends_no_message_under_nip44_without_the_word_of_the_relays() {
        let dm = service().await;
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let (alice_kem, bob_kem) = (kem_of(1), kem_of(2));
        keep(&dm, &alice, &alice_kem, 1).await;
        keep(&dm, &bob, &bob_kem, 1).await;
        let directory = Meeting::of(&dm, false);
        dm.set_pq(directory.clone());
        let told = |word: bool| directory.told.store(word, std::sync::atomic::Ordering::SeqCst);
        let asked = || directory.asked.load(std::sync::atomic::Ordering::SeqCst);

        // The relays said nothing of carol: the message does not leave.
        let refused = dm.prepare_text(&alice, pk(&carol), "not under NIP-44", None).await;
        assert!(refused_as_unknown(&refused), "{refused:?}");
        assert_eq!(repo::count_all(dm.store()).await.unwrap(), 0, "nothing of it is stored");
        assert_eq!(pq_pending::count(dm.store(), None).await.unwrap(), 0);
        assert_eq!(directory.wanted(), vec![pk(&carol).as_hex().to_string()], "the directory is told whose word is wanted");
        // A key held is the answer, and nobody's word is asked for.
        let before = asked();
        let to_bob = dm.prepare_text(&alice, pk(&bob), "to bob", None).await.unwrap();
        assert!(hybrid_for(&event_in(&to_bob.to_peer), &bob, &bob_kem));
        assert_eq!(asked(), before);
        assert!(directory.wanted().is_empty());

        // The relays said that carol has no record: NIP-44, and the message says so (decision D5).
        told(true);
        let to_carol = dm.prepare_text(&alice, pk(&carol), "to carol", None).await.unwrap();
        assert!(classic_for(&event_in(&to_carol.to_peer), &carol));
        assert_eq!(to_carol.message.seal.as_deref(), Some("classical"));

        // Later there is no such word (a new session without a relay): an
        // edit and a taking back wait like a message, and change nothing.
        told(false);
        let edit = dm.prepare_edit(&alice, &to_carol.message.id, "edited").await;
        assert!(refused_as_unknown(&edit), "{edit:?}");
        let delete = dm.prepare_delete(&alice, &to_carol.message.id).await;
        assert!(refused_as_unknown(&delete), "{delete:?}");
        let row = repo::get(dm.store(), &to_carol.message.id).await.unwrap().unwrap();
        assert_eq!((row.text.as_deref(), row.edited_at, row.deleted_at), (Some("to carol"), None, None));
        assert_eq!(repo::count_all(dm.store()).await.unwrap(), 2, "to bob and to carol, no row of an edit or a delete");

        // What the app sends by itself takes what is held and waits for
        // nobody, as before (decision D23): a receipt, a signal of a call.
        let before = asked();
        let note = dm.wrap_note(&alice, pk(&carol), "{}", 1_700_000_000, true, None).await.unwrap();
        assert!(classic_for(&event_of(&note.to_peer), &carol));
        assert_eq!(asked(), before, "nothing is asked for it");
        // Under the gate of the ingress nothing waits for a relay and nothing is refused.
        let gated = messenger_core::inbound::as_gated(dm.prepare_text(&alice, pk(&carol), "under the gate", None)).await.unwrap();
        assert!(classic_for(&event_in(&gated.to_peer), &carol));
    }

    fn refused_as_own_unknown<T: std::fmt::Debug>(r: &Result<T>) -> bool {
        matches!(r, Err(MessengerError::Invalid(code)) if code == OWN_KEY_UNKNOWN)
    }

    /// Row 138, the device it names: one that has not learned the key
    /// record of its own account yet (new, restored). The protection is
    /// on for everybody, so «I know no key of my account» is not «my
    /// account has none»: such a device writes under NIP-44, as a client
    /// without the layer does (decision D5), only once the relays said
    /// that its account has no record. Until then a message is refused
    /// with its own code and nothing is stored. Before the rule it left
    /// under NIP-44 whatever the relays said.
    #[tokio::test]
    async fn a_device_that_knows_no_key_of_its_account_waits_for_the_word_about_it() {
        let dm = service().await;
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let bob_kem = kem_of(2);
        keep(&dm, &bob, &bob_kem, 1).await;
        let directory = Meeting::of(&dm, true);
        dm.set_pq(directory.clone());

        // The relays said that carol has no record, and nothing of my own
        // account: no message leaves, to her or to bob whose key is held.
        for peer in [&carol, &bob] {
            let refused = dm.prepare_text(&alice, pk(peer), "not yet", None).await;
            assert!(refused_as_own_unknown(&refused), "{refused:?}");
            assert_eq!(directory.wanted(), vec![pk(peer).as_hex().to_string()], "the directory keeps asking");
        }
        assert_eq!(repo::count_all(dm.store()).await.unwrap(), 0, "nothing of them is stored");
        // To myself as well: the copy is all there is of such a message.
        let refused = dm.prepare_text(&alice, pk(&alice), "a note to myself", None).await;
        assert!(refused_as_own_unknown(&refused), "{refused:?}");
        assert_eq!(directory.wanted(), vec![pk(&alice).as_hex().to_string()]);
        // What the app sends by itself is not held back, as before.
        let note = dm.wrap_note(&alice, pk(&carol), "{}", 1_700_000_000, true, None).await.unwrap();
        assert!(classic_for(&event_of(&note.to_peer), &carol));

        // The relays said that my account has no record. The peer goes
        // by their word all the same: she may have a key, and silence
        // about her is not «she has none» on this device either.
        directory.own.store(true, std::sync::atomic::Ordering::SeqCst);
        directory.told.store(false, std::sync::atomic::Ordering::SeqCst);
        let refused = dm.prepare_text(&alice, pk(&carol), "not into the silence", None).await;
        assert!(refused_as_unknown(&refused), "{refused:?}");
        assert_eq!(directory.wanted(), vec![pk(&carol).as_hex().to_string()]);
        assert_eq!(repo::count_all(dm.store()).await.unwrap(), 0, "nothing of it is stored");
        // The relays said that she has none: as a client without the layer writes.
        directory.told.store(true, std::sync::atomic::Ordering::SeqCst);
        let sent = dm.prepare_text(&alice, pk(&carol), "as before", None).await.unwrap();
        assert!(classic_for(&event_in(&sent.to_peer), &carol));
        assert_eq!(sent.message.seal.as_deref(), Some("classical"));
        directory.told.store(false, std::sync::atomic::Ordering::SeqCst);
        let to_bob = dm.prepare_text(&alice, pk(&bob), "half", None).await.unwrap();
        assert!(hybrid_for(&event_in(&to_bob.to_peer), &bob, &bob_kem), "a key held is used, and nobody's word is asked for it");
        assert!(directory.wanted().is_empty());

        // And the directory of a device without a runtime (tests, tools)
        // has no relays to hear: the table kept is all it knows.
        let plain = service().await;
        let sent = plain.prepare_text(&alice, pk(&carol), "the table alone", None).await.unwrap();
        assert!(classic_for(&event_in(&sent.to_peer), &carol));
        keep(&plain, &alice, &kem_of(1), 1).await;
        let sent = plain.prepare_text(&alice, pk(&carol), "the table alone", None).await.unwrap();
        assert!(classic_for(&event_in(&sent.to_peer), &carol));
    }

    /// What asks whether an own copy will wait on this very device.
    struct Unconfirmed(Kept);

    #[async_trait::async_trait]
    impl PqDirectory for Unconfirmed {
        async fn key_of(&self, me: &PubKey, whom: &PubKey, server: Option<&str>, ask: Ask) -> Result<Option<KemPublicKey>> {
            self.0.key_of(me, whom, server, ask).await
        }

        fn waits_for_own(&self, _key: &KemPublicKey) -> bool {
            true
        }
    }

    /// A device that cannot open what is sealed to the key of its account
    /// names its own copies when it makes them, and they are not counted
    /// among what others sent.
    #[tokio::test]
    async fn a_device_without_the_secret_names_its_own_copies_as_its_own() {
        let dm = service().await;
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let alice_kem = kem_of(1);
        keep(&dm, &alice, &alice_kem, 1).await;
        // With the directory of a device that opens its own: nothing is named.
        let w = dm.wrap_as(&alice, pk(&bob), "{}", 1, None, Wake::Peer).await.unwrap();
        assert!(pq_pending::waits(dm.store(), &w.to_self.as_ref().unwrap().id).await.unwrap().is_none());

        dm.set_pq(Arc::new(Unconfirmed(Kept(dm.store().clone()))));
        let sent = dm.prepare_text(&alice, pk(&bob), "hi", None).await.unwrap();
        let mine = match sent.to_self.as_ref().unwrap() {
            Outbound::PublishOwn { event } | Outbound::PublishScoped { event, .. } => event.clone(),
            other => panic!("{other:?}"),
        };
        let own = dm.wrap_own(&alice, "{}", 1_700_000_000).await.unwrap();
        let now = dm.wrap_own_now(&alice, "{}", 1_700_000_000).await.unwrap();
        let to_myself = dm.wrap_as(&alice, pk(&alice), "{}", 1, None, Wake::Peer).await.unwrap();
        for id in [&mine.id, &own.id, &now.id, &to_myself.to_peer.id] {
            let waits = pq_pending::waits(dm.store(), id).await.unwrap().expect("named");
            assert!(waits.mine && !waits.kept);
        }
        // The peer's copy is nobody's to wait for here.
        let theirs = messenger_core::EventId::parse(&event_in(&sent.to_peer).id.to_hex()).unwrap();
        assert!(pq_pending::waits(dm.store(), &theirs).await.unwrap().is_none());
        assert_eq!(pq_pending::count(dm.store(), None).await.unwrap(), 0);
    }

    /// The builders of `crate::wrap` that take no key make NIP-44 wraps.
    /// Nothing the app sends may come from them: every wrap goes through
    /// the service, which asks the directory. The sources of the messenger
    /// are read for calls of those builders outside tests; the list below
    /// is all there may be, each with its reason.
    #[test]
    fn no_classic_wrap_leaves_the_app() {
        const CLASSIC: [&str; 7] = ["wrap", "wrap_as", "wrap_expiring", "wrap_note", "wrap_note_as", "wrap_own", "wrap_own_on"];
        // (file, the builders it may call)
        const ALLOWED: [(&str, &[&str]); 2] = [
            // The builders themselves: the ones without a key call those with one.
            ("dm/src/wrap.rs", &["wrap_as", "wrap_note_as", "wrap_own_on"]),
            // The command line of the tests plays a client without the layer.
            ("testkit/src/bin/messenger-cli.rs", &["wrap"]),
        ];
        fn is_test_file(path: &std::path::Path) -> bool {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name == "tests.rs" || name.ends_with("_tests.rs") || name.starts_with("scenarios") || path.components().any(|c| c.as_os_str() == "tests")
        }
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "target") {
                        walk(&path, out);
                    }
                } else if path.extension().is_some_and(|e| e == "rs") && !is_test_file(&path) {
                    out.push(path);
                }
            }
        }
        /// The builders `line` calls as free functions: `name(` after
        /// anything but a dot (a method of the service), a letter of
        /// another name or `fn ` (its definition).
        fn calls(line: &str) -> Vec<&'static str> {
            let code = line.split("//").next().unwrap_or("");
            let mut found = Vec::new();
            for name in CLASSIC {
                let pattern = format!("{name}(");
                let mut from = 0;
                while let Some(at) = code[from..].find(&pattern) {
                    let at = from + at;
                    let before = &code[..at];
                    let method = before.ends_with('.');
                    let longer = before.chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_');
                    let definition = before.trim_end().ends_with("fn");
                    if !method && !longer && !definition {
                        found.push(name);
                    }
                    from = at + pattern.len();
                }
            }
            found
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the workspace of the messenger").to_path_buf();
        let mut files = Vec::new();
        walk(&root, &mut files);
        assert!(files.len() > 100, "the sources of the messenger are here: {}", files.len());
        let mut seen: std::collections::BTreeMap<String, std::collections::BTreeSet<&'static str>> = Default::default();
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            // What follows the test module of a file is tests.
            let code = text.split("#[cfg(test)]\nmod ").next().unwrap_or("");
            let rel = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            for line in code.lines() {
                for name in calls(line) {
                    seen.entry(rel.clone()).or_default().insert(name);
                }
            }
        }
        let allowed: std::collections::BTreeMap<String, std::collections::BTreeSet<&'static str>> =
            ALLOWED.iter().map(|(file, names)| (file.to_string(), names.iter().copied().collect())).collect();
        assert_eq!(seen, allowed, "a wrap is built past the service (left), or the list names one that is gone (right)");
    }
}
