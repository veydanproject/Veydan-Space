// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The word of the relays before a wrap that carries words leaves under
//! NIP-44 (internal/messenger-wire.md §0, «Тишина — не „записи нет“»;
//! row 138 of §11 of internal/pq-plan.md): what is not a message of a
//! person, but carries as much — a file, a reaction, the data of a
//! button, an accept with the secret of an invitation.

use super::*;
use crate::pq::{Ask, Kept, PqDirectory, OWN_KEY_UNKNOWN, PEER_KEY_UNKNOWN};
use messenger_giftwrap::KemPublicKey;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

/// The directory of a device with relays: the keys kept, and what the
/// relays said of those it holds none of — of my own account (`own`) and
/// of anybody else (`peer`). It notes whose word a refusal left wanted.
struct Word {
    kept: Kept,
    own: AtomicBool,
    peer: AtomicBool,
    wanted: Mutex<Vec<String>>,
}

impl Word {
    /// Installed in `p`, the relays silent about everybody.
    fn silent(p: &Party) -> Arc<Self> {
        let word = Arc::new(Self { kept: Kept(p.dm.store().clone()), own: false.into(), peer: false.into(), wanted: Mutex::default() });
        p.dm.set_pq(word.clone());
        word
    }

    fn wanted(&self) -> Vec<String> {
        std::mem::take(&mut *self.wanted.lock().unwrap())
    }
}

#[async_trait::async_trait]
impl PqDirectory for Word {
    async fn key_of(&self, me: &PubKey, whom: &PubKey, server: Option<&str>, ask: Ask) -> Result<Option<KemPublicKey>> {
        self.kept.key_of(me, whom, server, ask).await
    }

    async fn no_record(&self, me: &PubKey, whom: &PubKey, _server: Option<&str>) -> Result<bool> {
        Ok(if whom == me { &self.own } else { &self.peer }.load(Ordering::SeqCst))
    }

    fn word_wanted(&self, _me: &PubKey, peer: &PubKey, _server: Option<&str>) {
        self.wanted.lock().unwrap().push(peer.as_hex().to_string());
    }
}

/// `p` holds a key of its own account: a device with the protection.
async fn protect(p: &Party) {
    let kem = veydan_pq::AccountSecret::from_bytes([7; 32]).kem();
    messenger_store::pq_keys::apply(p.dm.store(), p.pk().as_hex(), 1, kem.public_key().as_bytes(), &"7".repeat(64), 1_000, 1_000).await.unwrap();
}

/// A file is refused before its row is made and before anything is
/// uploaded: the runtime uploads the blob after `media_placeholder` and
/// seals the message last, so without the check here the blob was on
/// the server when the refusal came.
#[tokio::test]
async fn a_file_is_refused_before_its_upload_without_the_word_of_the_relays() {
    let (alice, bob) = mutual().await;
    protect(&alice).await;
    let word = Word::silent(&alice);
    let before = visible(&alice, &bob).await;
    let to = bob.pk();
    let file = || alice.dm.media_placeholder(&alice.keys, &to, media_fields("cat.png"), None, messenger_core::TextFormat::Plain);

    assert_eq!(reason(file().await.unwrap_err()), PEER_KEY_UNKNOWN);
    assert_eq!(visible(&alice, &bob).await, before, "no row of a file that cannot go");
    assert_eq!(word.wanted(), vec![bob.pk().as_hex().to_string()], "the directory keeps asking");
    // The relays said that bob has no record: the file goes as before.
    word.peer.store(true, Ordering::SeqCst);
    assert_eq!(file().await.unwrap().status, "uploading");
    assert!(word.wanted().is_empty());
}

/// A device that knows no key of its own account is not «an account
/// without the protection»: the same file waits for the word of the
/// relays about my own record, whatever they said of the peer.
#[tokio::test]
async fn a_file_waits_for_the_word_about_my_own_account_too() {
    let (alice, bob) = mutual().await;
    let word = Word::silent(&alice);
    word.peer.store(true, Ordering::SeqCst);
    let before = visible(&alice, &bob).await;
    let to = bob.pk();
    let file = || alice.dm.media_placeholder(&alice.keys, &to, media_fields("cat.png"), None, messenger_core::TextFormat::Plain);

    assert_eq!(reason(file().await.unwrap_err()), OWN_KEY_UNKNOWN);
    assert_eq!(visible(&alice, &bob).await, before);
    assert_eq!(word.wanted(), vec![bob.pk().as_hex().to_string()]);
    // The relays said that my account has no record: the peer goes by
    // their word all the same, as on any other device.
    word.own.store(true, Ordering::SeqCst);
    word.peer.store(false, Ordering::SeqCst);
    assert_eq!(reason(file().await.unwrap_err()), PEER_KEY_UNKNOWN);
    assert_eq!(visible(&alice, &bob).await, before);
    assert_eq!(word.wanted(), vec![bob.pk().as_hex().to_string()]);
    // Both said: as a client without the layer writes.
    word.peer.store(true, Ordering::SeqCst);
    assert_eq!(file().await.unwrap().status, "uploading");
}

/// A reaction is refused before it is put on the message here.
#[tokio::test]
async fn a_reaction_is_not_put_without_the_word_of_the_relays() {
    let alice = signed(Keys::generate()).await;
    let bob = signed(Keys::generate()).await;
    let m = bob.dm.prepare_text(&bob.keys, &alice.pk(), "lunch?", None).await.unwrap();
    alice.receive(&peer_event(&m)).await;
    protect(&alice).await;
    let word = Word::silent(&alice);

    let refused = alice.dm.prepare_reaction(&alice.keys, &m.message.id, "👍").await.unwrap_err();
    assert_eq!(reason(refused), PEER_KEY_UNKNOWN);
    assert!(shown(&alice, &m.message.id).await.is_empty(), "nothing is shown as sent");
    assert_eq!(word.wanted(), vec![bob.pk().as_hex().to_string()]);
    word.peer.store(true, Ordering::SeqCst);
    let r = alice.dm.prepare_reaction(&alice.keys, &m.message.id, "👍").await.unwrap();
    assert_eq!(r.message.reactions, vec![view("👍", 1, true)]);
    assert_eq!(names(&bob.receive(&reaction_to_peer(&r)).await), vec!["dm.updated"]);
}

/// The data of a button is refused before the press is kept: the button
/// can be pressed again when the word came.
#[tokio::test]
async fn a_button_is_not_pressed_without_the_word_of_the_relays() {
    let (_bot, person, p) = keyboards::bot_and_person().await;
    protect(&person).await;
    let word = Word::silent(&person);

    let refused = person.dm.prepare_press(&person.keys, &p.message.id, "a:1").await.unwrap_err();
    assert_eq!(reason(refused), PEER_KEY_UNKNOWN);
    assert_eq!(person.dm.message(&p.message.id).await.unwrap().unwrap().pressed, None, "no press is kept");
    assert_eq!(word.wanted().len(), 1);
    word.peer.store(true, Ordering::SeqCst);
    let pressed = person.dm.prepare_press(&person.keys, &p.message.id, "a:1").await.unwrap();
    assert!(pressed.message.pressed.is_some());
}

/// An accept that carries the secret of an invitation is refused before
/// the relation changes; the same request without a secret (a signal
/// with nothing in it) goes as it did.
#[tokio::test]
async fn an_accept_with_an_invitation_waits_for_the_word_of_the_relays() {
    let alice = gated().await;
    let bob = gated().await;
    invite_of(&alice, "AAECAwQFBgcICQoLDA0O_w", Some(1), None).await;
    protect(&bob).await;
    let word = Word::silent(&bob);

    let refused = bob.dm.request_by_invite(&bob.keys, &alice.pk(), "AAECAwQFBgcICQoLDA0O_w").await.unwrap_err();
    assert_eq!(reason(refused), PEER_KEY_UNKNOWN);
    assert_eq!(mode(&bob, &alice).await, "first_contact", "nothing was decided");
    assert_eq!(word.wanted(), vec![alice.pk().as_hex().to_string()]);

    word.peer.store(true, Ordering::SeqCst);
    let req = bob.dm.request_by_invite(&bob.keys, &alice.pk(), "AAECAwQFBgcICQoLDA0O_w").await.unwrap();
    assert_eq!(req.relation.mode, "request_sent");
    alice.receive(&for_peer(&req.outbounds)[0]).await;
    assert_eq!(mode(&alice, &bob).await, "full_chat");

    // A signal without a secret is what the app sends by itself: not under the rule.
    let carol = gated().await;
    protect(&carol).await;
    let silent = Word::silent(&carol);
    let block = carol.dm.act(&carol.keys, &alice.pk(), Action::Block).await.unwrap();
    assert_eq!(block.relation.mode, "blocked");
    assert!(silent.wanted().is_empty());
}
