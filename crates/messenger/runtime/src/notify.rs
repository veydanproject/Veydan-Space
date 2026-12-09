// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What the phone's notification handler gets from the app: the keys it
//! opens events with, as a bundle the host keeps in the phone's own key
//! store, and the settings of what a notification may say.

use crate::MessengerRuntime;
use messenger_core::{MessengerError, PubKey, Result};
use messenger_identity::StoredPq;
use messenger_notify::{Content, DesktopSettings, Face, GroupKeyEntry, KeyBundle, Outcome, Settings};
use std::sync::atomic::{AtomicBool, Ordering};

/// How many times [`MessengerRuntime::notify_bundle_now`] asks a store
/// that fails, and how long it waits after each: within the seconds a VoIP
/// push has to be opened.
pub const NOW_ATTEMPTS: u32 = 3;
pub const NOW_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// Whether the log said once that the secret stored here does not read.
static UNREADABLE_SAID: AtomicBool = AtomicBool::new(false);

impl MessengerRuntime {
    /// The keys a push handler needs today, or None without a session.
    /// With the notifications set to show no content, a bundle for calls
    /// alone (`KeyBundle::for_calls_only`): nothing of a message is
    /// opened, but a phone without keys would never ring. Whether the
    /// handler gets any bundle at all is the lock's word, not this one's
    /// (`messenger-app::commands::push`).
    pub async fn notify_bundle(&self) -> Result<Option<KeyBundle>> {
        self.bundle_for_handler(true, true).await
    }

    /// [`Self::notify_bundle`] for one push to be answered now, with no
    /// bundle kept for it (a VoIP push of an iPhone, which must ring or
    /// end its placeholder within seconds): a store that fails is asked
    /// again [`NOW_ATTEMPTS`] times, [`NOW_WAIT`] between them; past them
    /// the bundle carries what reads, without whatever the store failed
    /// on: the secret and the secrets it replaced, the push key, the keys
    /// of the groups; settings that do not read make it a bundle for calls
    /// alone. The key of the session is in memory, so a NIP-44 invitation
    /// still opens; a hybrid one is then told as something that came.
    pub async fn notify_bundle_now(&self) -> Result<Option<KeyBundle>> {
        for attempt in 1..=NOW_ATTEMPTS {
            match self.bundle_for_handler(true, false).await {
                Ok(bundle) => return Ok(bundle),
                Err(e) => {
                    eprintln!("messenger notify: the keys of a push to answer now (attempt {attempt}): {e}");
                    if attempt < NOW_ATTEMPTS {
                        tokio::time::sleep(NOW_WAIT).await;
                    }
                }
            }
        }
        self.bundle_for_handler(false, false).await
    }

    /// `strict`: a store that fails is the error; otherwise what it failed
    /// on is left out. `kept`: the bundle the handler keeps
    /// ([`Self::notify_bundle`]), which says whether it waits for a secret
    /// that does not read (`notify_waits`).
    async fn bundle_for_handler(&self, strict: bool, kept: bool) -> Result<Option<KeyBundle>> {
        let Ok(keys) = self.session_keys().await else {
            return Ok(None);
        };
        // The push key opens the sealed pushes of my private servers
        // (`push::gateway`), whatever the content shown: what is inside
        // is a push like any other, and the rules apply to it. A store
        // that fails is no bundle (the host asks again); a key stored
        // that does not read is none, and the rest of the bundle stands.
        let push_key = match self.push_key(&keys.public_key().to_hex(), false).await {
            Ok(key) => key,
            Err(MessengerError::Crypto(_)) => None,
            Err(e) if strict => return Err(e),
            Err(_) => None,
        };
        // The post-quantum secret of the account goes with the key, in a
        // bundle for calls alone too: an invitation is a wrap, and a hybrid
        // wrap needs both to open. Told by what was read
        // (`IdentityService::pq_stored`):
        // - nothing stored: no secret, and the word of what this device
        //   knows of the protection of the account (`notify_pq_word`: the
        //   handler tells a hybrid wrap nothing opens as «something came»
        //   only where it may be a message that waits for the secret);
        // - the secret: it, and the secrets it replaced here, to open with
        //   after it (a wrap sealed to the key of an earlier generation may
        //   still be on its way, decision D21);
        // - a value that does not read: no secret, none replaced, and
        //   «wait» — a hybrid wrap is something that came, and nothing
        //   else of the bundle is held back. It heals when the secret is
        //   written again: `pq_changes` moves the fingerprint.
        // A store that fails is no bundle (as `PqKeys::own_key` has it):
        // the handler keeps the one it has, and the host asks again
        // (`keep_handler_keys` records the fingerprint only after a bundle
        // was stored). Were it «none», the handler would tell every hybrid
        // wrap as something that came, a call without a ring.
        let stored = match self.identity().pq_stored().await {
            Ok(stored) => stored,
            Err(e) if strict => return Err(e),
            // Not strict: no secret and no word, as a bundle without one.
            Err(_) => StoredPq::Nothing,
        };
        if kept {
            self.notify_waits.store(matches!(stored, StoredPq::Unreadable), Ordering::SeqCst);
        }
        let (pq, earlier, word) = match stored {
            StoredPq::Nothing => (None, Vec::new(), self.notify_pq_word().await),
            StoredPq::Secret(pq) => {
                let earlier = match self.identity().pq_earlier().await {
                    Ok(earlier) => earlier,
                    Err(e) if strict => return Err(e),
                    Err(_) => Vec::new(),
                };
                (Some(pq), earlier, self.notify_pq_word().await)
            }
            StoredPq::Unreadable => {
                if !UNREADABLE_SAID.swap(true, Ordering::Relaxed) {
                    eprintln!("messenger notify: the post-quantum secret stored here does not read; the handler waits for it");
                }
                (None, Vec::new(), Some(messenger_notify::PQ_STATE_WAIT))
            }
        };
        let calls_only = match self.notify_calls_only().await {
            Ok(calls_only) => calls_only,
            Err(e) if strict => return Err(e),
            // Not strict: settings that do not read show no content.
            Err(_) => true,
        };
        if calls_only {
            return Ok(Some(
                KeyBundle::for_calls_only(&keys).with_push_key(push_key.as_ref()).with_pq(pq.as_ref()).with_pq_earlier(&earlier).with_pq_state(word),
            ));
        }
        let groups = match self.groups().export_keys().await {
            Ok(groups) => groups,
            Err(e) if strict => return Err(e),
            Err(_) => Vec::new(),
        };
        let groups = groups.iter().map(|(g, k)| GroupKeyEntry::of(g, k)).collect();
        Ok(Some(KeyBundle::new(&keys, groups).with_push_key(push_key.as_ref()).with_pq(pq.as_ref()).with_pq_earlier(&earlier).with_pq_state(word)))
    }

    /// `KeyBundle::pq_state` of this device now: «wait» while it is to be
    /// confirmed, nothing otherwise — also when the state cannot be read
    /// (a closed secret store): the handler then reads the bundle by
    /// whether it carries a secret.
    async fn notify_pq_word(&self) -> Option<&'static str> {
        match self.pq_state().await {
            Ok(crate::pqkeys::PqState::NeedsConfirm { .. }) => Some(messenger_notify::PQ_STATE_WAIT),
            _ => None,
        }
    }

    /// Changes when `notify_bundle` would; costs no secret.
    pub async fn notify_fingerprint(&self) -> Result<Option<String>> {
        let Ok(keys) = self.session_keys().await else {
            return Ok(None);
        };
        let me = keys.public_key().to_hex();
        let push = self.push_key_public(&me).await?.unwrap_or_default();
        // Every write or removal of the post-quantum secret, without
        // reading it, and the word of the bundle about the account
        // (`notify_pq_word`: a device that became one to be confirmed, or
        // stopped being one, writes its bundle anew; the state is read
        // from what the session keeps, the secret only after it changed).
        let mut pq = format!("{}{}", self.identity().pq_changes(), self.notify_pq_word().await.unwrap_or(""));
        // A bundle made while the secret did not read waits for it: the
        // secret may read again with no write here (the vault moved it to
        // its open key), and then nothing above moves. While it waits the
        // secret is read, and whether it reads now is part of the print.
        if self.notify_waits.load(Ordering::SeqCst) {
            pq.push_str(match self.identity().pq_stored().await {
                Ok(StoredPq::Unreadable) => "|unreadable",
                Ok(_) => "|reads",
                Err(_) => "|unknown",
            });
        }
        if self.notify_calls_only().await? {
            return Ok(Some(format!("{me}|pq{pq}|calls|{push}")));
        }
        Ok(Some(format!("{me}|pq{pq}|{}|{push}", self.groups().keys_fingerprint().await?)))
    }

    async fn notify_calls_only(&self) -> Result<bool> {
        Ok(self.notify_settings().await?.content == Content::None)
    }

    pub async fn notify_settings(&self) -> Result<Settings> {
        Settings::load_or(self.store(), messenger_notify::LOCKSCREEN_HIDDEN_BY_DEFAULT).await
    }

    pub async fn notify_set_settings(&self, settings: Settings) -> Result<Settings> {
        settings.save(self.store()).await?;
        Ok(settings)
    }

}

/// The running app's own notifications (a computer: no push, the app is up).
impl MessengerRuntime {
    /// A notice the session raised, worded as a push would be: the sender's
    /// face looked up, the settings applied. `locked`: a PIN guards the app.
    pub async fn live_notice(&self, notice: &messenger_core::Notice, locked: bool) -> Result<Outcome> {
        let settings = self.notify_settings().await?;
        let face = self.face_of_notice(notice).await?;
        Ok(messenger_notify::live(notice, face, &settings, locked))
    }

    async fn face_of_notice(&self, notice: &messenger_core::Notice) -> Result<Face> {
        if let Some(chat) = notice.chat_id.as_deref().filter(|c| c.starts_with("dm:")) {
            if let Some(view) = self.dm().chat(chat).await? {
                return Ok(Face { name: view.title, picture: view.picture });
            }
        }
        match notice.sender.as_deref().and_then(PubKey::parse) {
            Some(pk) => {
                let (name, picture) = self.contacts().face_of(&pk).await?;
                Ok(Face { name, picture })
            }
            None => Ok(Face { name: notice.title.clone(), picture: None }),
        }
    }

    pub async fn desktop_notify_settings(&self) -> Result<DesktopSettings> {
        DesktopSettings::load(self.store()).await
    }

    pub async fn desktop_notify_set_settings(&self, settings: DesktopSettings) -> Result<DesktopSettings> {
        settings.save(self.store()).await?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::servers;
    use messenger_core::MessengerConfig;
    use messenger_testkit::MemorySecretStore;
    use std::sync::Arc;

    /// "No content" takes the keys of the groups from the handler and
    /// leaves it the identity's, for calls alone: a phone without keys
    /// would never ring. The fingerprint says so, so the handler is told.
    #[tokio::test]
    async fn no_content_gives_the_handler_a_bundle_for_calls_alone() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        servers::use_veydan_offline(&rt).await;
        assert!(rt.notify_bundle().await.unwrap().is_none(), "no session, no keys");
        assert!(rt.notify_fingerprint().await.unwrap().is_none());

        crate::testing::log_in(&rt).await;
        assert!(rt.refresh_signer().await.unwrap());
        let full = rt.notify_bundle().await.unwrap().unwrap();
        assert!(!full.calls_only, "the default shows the content");
        let full_print = rt.notify_fingerprint().await.unwrap().unwrap();

        rt.notify_set_settings(Settings { content: Content::None, lockscreen_hidden: false }).await.unwrap();
        let calls = rt.notify_bundle().await.unwrap().unwrap();
        assert!(calls.calls_only);
        assert!(calls.groups.is_empty());
        assert_eq!(calls.keys().unwrap().public_key(), full.keys().unwrap().public_key(), "the same identity");
        let calls_print = rt.notify_fingerprint().await.unwrap().unwrap();
        assert_ne!(calls_print, full_print, "the handler is told of the change");

        rt.notify_set_settings(Settings { content: Content::Sender, lockscreen_hidden: true }).await.unwrap();
        assert!(!rt.notify_bundle().await.unwrap().unwrap().calls_only);
        assert_eq!(rt.notify_fingerprint().await.unwrap().unwrap(), full_print);
        rt.shutdown().await;
    }

    /// The post-quantum secret of the account goes to the handler with the
    /// key, in both kinds of bundle, and the fingerprint follows each change
    /// of it.
    #[tokio::test]
    async fn the_handler_gets_the_post_quantum_secret_when_the_account_has_one() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        servers::use_veydan_offline(&rt).await;
        crate::testing::log_in(&rt).await;
        assert!(rt.refresh_signer().await.unwrap());
        assert!(rt.notify_bundle().await.unwrap().unwrap().pq.is_none(), "none on this device yet");
        let before = rt.notify_fingerprint().await.unwrap().unwrap();

        let made = rt.identity().pq_create().await.unwrap();
        let print = rt.notify_fingerprint().await.unwrap().unwrap();
        assert_ne!(print, before, "the handler is told");
        let carried = rt.notify_bundle().await.unwrap().unwrap().pq().unwrap().unwrap();
        assert_eq!(carried.generation, 1);
        assert!(carried.same_secret(&made.secret));

        rt.notify_set_settings(Settings { content: Content::None, lockscreen_hidden: false }).await.unwrap();
        let calls = rt.notify_bundle().await.unwrap().unwrap();
        assert!(calls.calls_only);
        assert!(calls.pq().unwrap().unwrap().same_secret(&made.secret), "an invitation is a wrap too");

        let calls_print = rt.notify_fingerprint().await.unwrap().unwrap();
        rt.identity().pq_reset().await.unwrap();
        assert_ne!(rt.notify_fingerprint().await.unwrap().unwrap(), calls_print, "a reset is told as well");
        assert_eq!(rt.notify_bundle().await.unwrap().unwrap().pq().unwrap().unwrap().generation, 2);
        rt.shutdown().await;
    }

    /// A read of the post-quantum secret that fails is no «no secret»:
    /// the bundle is not made, so the host keeps what the handler has and
    /// asks again (`keep_handler_keys` records the fingerprint only after
    /// a bundle was stored), and the next bundle carries the secret. The
    /// same for the secrets it replaced. Were it «none», the handler
    /// would tell every hybrid wrap as something that came, a call
    /// without a ring, until the secret changed again.
    #[tokio::test]
    async fn a_secret_that_fails_to_read_is_no_bundle_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let rt = MessengerRuntime::start(cfg, secrets.clone()).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        servers::use_veydan_offline(&rt).await;
        crate::testing::log_in(&rt).await;
        assert!(rt.refresh_signer().await.unwrap());
        let made = rt.identity().pq_create().await.unwrap();

        secrets.fail_next_get(messenger_identity::PQ_SECRET_REF);
        assert!(rt.notify_bundle().await.is_err(), "no bundle without the secret the device holds");
        let carried = rt.notify_bundle().await.unwrap().unwrap().pq().unwrap().unwrap();
        assert!(carried.same_secret(&made.secret), "the next one carries it");

        rt.identity().pq_reset().await.unwrap();
        secrets.fail_next_get(messenger_identity::PQ_EARLIER_REF);
        assert!(rt.notify_bundle().await.is_err(), "nor without the secrets it replaced");
        assert_eq!(rt.notify_bundle().await.unwrap().unwrap().pq_earlier().len(), 1);
        rt.shutdown().await;
    }

    /// A runtime logged in, with a group (its key goes to the handler), a
    /// push key and the secret of the account; its store, its key.
    async fn with_everything() -> (tempfile::TempDir, MessengerRuntime, Arc<MemorySecretStore>, String) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let rt = MessengerRuntime::start(cfg, secrets.clone()).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        servers::use_veydan_offline(&rt).await;
        crate::testing::log_in(&rt).await;
        assert!(rt.refresh_signer().await.unwrap());
        let me = rt.session_keys().await.unwrap().public_key().to_hex();
        rt.group_create(messenger_groups::GroupKind::Private, "Team", "", true, None).await.unwrap();
        rt.push_key(&me, true).await.unwrap().unwrap();
        rt.identity().pq_create().await.unwrap();
        rt.identity().pq_reset().await.unwrap();
        (dir, rt, secrets, me)
    }

    /// A secret stored that does not read — its stored form is broken, or
    /// the vault no longer decrypts it — is no reason to leave the handler
    /// without a bundle: the bundle carries no secret and no earlier one,
    /// says «wait» (a hybrid wrap is told as something that came), and
    /// carries all the rest: the group keys, the push key, the settings.
    /// It heals when the secret is written again: the fingerprint moves.
    #[tokio::test]
    async fn a_secret_stored_that_does_not_read_gives_a_bundle_that_waits() {
        for spoil in [true, false] {
            let (_dir, rt, secrets, _me) = with_everything().await;
            let whole = rt.notify_bundle().await.unwrap().unwrap();
            assert!(whole.pq.is_some() && whole.pq_prev.len() == 1 && !whole.groups.is_empty() && whole.push_key.is_some());
            if spoil {
                secrets.spoil(messenger_identity::PQ_SECRET_REF);
            } else {
                use messenger_core::SecretStore;
                secrets.put(messenger_identity::PQ_SECRET_REF, b"not a secret").await.unwrap();
            }
            let waits = rt.notify_bundle().await.unwrap().unwrap();
            assert_eq!((waits.pq.as_ref(), waits.pq_prev.len()), (None, 0), "spoilt: {spoil}");
            assert_eq!(waits.pq_state.as_deref(), Some(messenger_notify::PQ_STATE_WAIT));
            assert_eq!((waits.groups.len(), waits.push_key.as_ref(), waits.calls_only), (whole.groups.len(), whole.push_key.as_ref(), false));
            rt.notify_set_settings(Settings { content: Content::None, lockscreen_hidden: false }).await.unwrap();
            let calls = rt.notify_bundle().await.unwrap().unwrap();
            assert!(calls.calls_only && calls.pq.is_none() && calls.push_key.is_some());
            assert_eq!(calls.pq_state.as_deref(), Some(messenger_notify::PQ_STATE_WAIT));

            let print = rt.notify_fingerprint().await.unwrap().unwrap();
            let brought = veydan_pq::AccountSecret::from_bytes([5; 32]);
            assert_eq!(
                messenger_identity::PqRefusal::of(&rt.identity().pq_install(*brought.to_bytes(), 3).await.unwrap_err()),
                Some(messenger_identity::PqRefusal::Unreadable),
                "a secret brought never writes over it"
            );
            rt.identity().pq_install_over_unreadable(*brought.to_bytes(), 3).await.unwrap();
            assert_ne!(rt.notify_fingerprint().await.unwrap().unwrap(), print, "the handler is given the bundle anew");
            let healed = rt.notify_bundle().await.unwrap().unwrap();
            assert!(healed.pq().unwrap().unwrap().same_secret(&brought));
            assert_eq!(healed.pq_state, None);
            rt.shutdown().await;
        }
    }

    /// The push key: a store that fails is no bundle (asked again), a key
    /// stored that does not read is a bundle without it.
    #[tokio::test]
    async fn a_push_key_that_fails_to_read_is_no_bundle_and_one_that_does_not_read_is_none() {
        let (_dir, rt, secrets, me) = with_everything().await;
        let name = format!("{}{me}", crate::push::gateway::SECRET_PUSH_KEY_PREFIX);
        secrets.fail_next_get(&name);
        assert!(rt.notify_bundle().await.is_err());
        assert!(rt.notify_bundle().await.unwrap().unwrap().push_key.is_some());
        secrets.spoil(&name);
        let bundle = rt.notify_bundle().await.unwrap().unwrap();
        assert!(bundle.push_key.is_none() && bundle.pq.is_some(), "the rest of the bundle stands");
        rt.shutdown().await;
    }

    /// A push answered now, with no bundle kept for it (a VoIP push of an
    /// iPhone): a store that fails once is asked again and the bundle
    /// carries the secret; one that keeps failing gives a bundle of what
    /// reads — no secret, the rest as ever — so that a NIP-44 invitation
    /// still rings.
    #[tokio::test]
    async fn a_push_answered_now_asks_again_and_then_goes_without_the_secret() {
        let (_dir, rt, secrets, _me) = with_everything().await;
        secrets.fail_next_get(messenger_identity::PQ_SECRET_REF);
        assert!(rt.notify_bundle_now().await.unwrap().unwrap().pq.is_some(), "asked again");
        for _ in 0..=NOW_ATTEMPTS {
            secrets.fail_next_get(messenger_identity::PQ_SECRET_REF);
        }
        let without = rt.notify_bundle_now().await.unwrap().unwrap();
        assert_eq!((without.pq.as_ref(), without.pq_prev.len(), without.pq_state.as_ref()), (None, 0, None));
        assert!(!without.groups.is_empty() && without.push_key.is_some(), "the rest of the bundle stands");
        rt.shutdown().await;
    }

    /// A bundle made while the secret did not read is made anew when it
    /// reads again with no write of the messenger (the host's vault moved
    /// it to its open key): the fingerprint looks at it while the bundle
    /// waits, and stops looking once a bundle carries the secret. The
    /// store's `Crypto` that heals is race B of the review: a read of the
    /// lock's box judged while the vault moved the value
    /// (`veydan_lock::SecretBox::read` now reads again then; this stays as
    /// the net under any other way a `Crypto` might pass).
    #[tokio::test]
    async fn a_bundle_that_waits_is_made_anew_when_the_secret_reads_again_by_itself() {
        let (_dir, rt, secrets, _me) = with_everything().await;
        let whole = rt.notify_fingerprint().await.unwrap().unwrap();
        secrets.spoil(messenger_identity::PQ_SECRET_REF);
        assert_eq!(rt.notify_bundle().await.unwrap().unwrap().pq_state.as_deref(), Some(messenger_notify::PQ_STATE_WAIT));
        let waits = rt.notify_fingerprint().await.unwrap().unwrap();
        assert_eq!(rt.notify_fingerprint().await.unwrap().unwrap(), waits, "steady while it does not read");

        secrets.heal(messenger_identity::PQ_SECRET_REF);
        let reads = rt.notify_fingerprint().await.unwrap().unwrap();
        assert_ne!(reads, waits, "the handler is given the bundle anew");
        let healed = rt.notify_bundle().await.unwrap().unwrap();
        assert!(healed.pq.is_some() && healed.pq_state.is_none());
        assert_eq!(rt.notify_fingerprint().await.unwrap().unwrap(), whole, "and the print is the one of a bundle with the secret");

        // A push answered now makes no bundle the handler keeps: it says nothing of it.
        secrets.spoil(messenger_identity::PQ_SECRET_REF);
        rt.notify_bundle_now().await.unwrap().unwrap();
        assert_eq!(rt.notify_fingerprint().await.unwrap().unwrap(), whole);
        rt.shutdown().await;
    }

    /// A push answered now when every read of the store fails: the bundle
    /// carries the key of the session, which is in memory, and nothing of
    /// the store — no secret, no push key, no key of a group. A NIP-44
    /// invitation opens with it.
    #[tokio::test]
    async fn a_push_answered_now_goes_with_the_key_alone_when_every_read_fails() {
        let (_dir, rt, secrets, me) = with_everything().await;
        secrets.fail_every_get(true);
        assert!(rt.notify_bundle().await.is_err(), "the bundle the handler keeps is no such bundle");
        let bare = rt.notify_bundle_now().await.unwrap().unwrap();
        assert_eq!(bare.keys().unwrap().public_key().to_hex(), me);
        assert_eq!((bare.pq.as_ref(), bare.pq_prev.len(), bare.push_key.as_ref(), bare.groups.len()), (None, 0, None, 0));
        secrets.fail_every_get(false);
        assert!(!rt.notify_bundle_now().await.unwrap().unwrap().groups.is_empty());
        rt.shutdown().await;
    }

    /// A computer that tells its session is locked (Linux) hides the text
    /// over it until the user says otherwise; elsewhere, as before, not; a
    /// choice stands.
    #[tokio::test]
    async fn the_lock_screen_hides_the_text_on_a_computer_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        let first = rt.notify_settings().await.unwrap();
        assert_eq!(first.lockscreen_hidden, messenger_notify::LOCKSCREEN_HIDDEN_BY_DEFAULT);
        assert_eq!(messenger_notify::LOCKSCREEN_HIDDEN_BY_DEFAULT, cfg!(target_os = "linux"), "only where the setting works");
        assert!(!Settings::load(rt.store()).await.unwrap().lockscreen_hidden, "the push handler of a phone reads it as before");
        rt.notify_set_settings(Settings { content: first.content, lockscreen_hidden: false }).await.unwrap();
        assert!(!rt.notify_settings().await.unwrap().lockscreen_hidden, "the choice stands");
        rt.shutdown().await;
    }
}
