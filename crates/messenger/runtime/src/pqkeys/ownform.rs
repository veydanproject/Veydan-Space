// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The form of this device's own keys of presence and focus, by its
//! post-quantum state (internal/messenger-wire.md §8 «Ключи при защите»).
//! The list of my relations is classical whatever the form (§3, the
//! owner's decision of 2026-12-05):
//!
//! | state | form |
//! |---|---|
//! | `Off`, no relay answered of the record yet (D23) | asks: quiet as «waits» (M14) |
//! | `Off`, a relay answered | classical: the keys of before, byte for byte |
//! | `Ready`, `Unpublished` | hybrid, of the generation of the secret |
//! | `NeedsConfirm` | waits: no part in my own presence and focus |
//!
//! A secret that does not read (the store locked, or broken) is «waits»
//! when the account has a record, «asks» otherwise; another error is an
//! error (the caller keeps what it had, «asks» at the start).

use super::{PqKeys, PqState};
use messenger_core::{PubKey, Result};
use messenger_presence::key::{Form, PqHalf};
use messenger_store::pq_keys;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use veydan_pq::Label;

/// How often a session looks at the form of this device.
pub(crate) const FORM_TICK: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(5) };

/// The form of my own keys on this device.
#[derive(Clone, Debug)]
pub enum OwnForm {
    /// No secret and no record of the account, and a relay said so in
    /// this session: as before.
    Classical,
    /// No secret here and no relay answered yet whether the account has a
    /// record (decision M14): no part in my own presence and focus, as
    /// [`OwnForm::Waits`], until one does.
    Asks,
    /// The secret of the account is here: the half of its label
    /// `presence/1`.
    Hybrid { presence: PqHalf },
    /// The device is to be confirmed.
    Waits,
}

impl OwnForm {
    /// The generation of the secret, for the hybrid form.
    pub fn generation(&self) -> Option<u32> {
        match self {
            OwnForm::Hybrid { presence, .. } => Some(presence.generation()),
            _ => None,
        }
    }

    /// The word of the status (`own_sync`): `classical`, `asks`,
    /// `hybrid`, `waits`.
    pub fn word(&self) -> &'static str {
        match self {
            OwnForm::Classical => "classical",
            OwnForm::Asks => "asks",
            OwnForm::Hybrid { .. } => "hybrid",
            OwnForm::Waits => "waits",
        }
    }

    /// What tells two forms apart: the word, the generation and the tag
    /// of the half (two secrets under one generation are two forms).
    pub(crate) fn tag(&self) -> String {
        match self {
            OwnForm::Hybrid { presence } => format!("hybrid:{}:{}", presence.generation(), presence.tag()),
            other => other.word().to_string(),
        }
    }

    /// The form of my keys of presence and focus; `None`: this device
    /// makes none.
    pub fn keys(&self) -> Option<Form> {
        match self {
            OwnForm::Classical => Some(Form::Classical),
            OwnForm::Hybrid { presence } => Some(Form::Hybrid(presence.clone())),
            OwnForm::Asks | OwnForm::Waits => None,
        }
    }
}

/// The form of this device as the session last read it, shared by the
/// presence driver and the session. `None` before a session read it: it
/// asks (no presence of mine, no focus key; the review of the branch,
/// F11).
#[derive(Clone, Default)]
pub struct FormSlot(Arc<RwLock<Option<OwnForm>>>, Arc<tokio::sync::Notify>);

impl FormSlot {
    pub fn get(&self) -> Option<OwnForm> {
        self.0.read().unwrap().clone()
    }

    /// Put in; the presence driver is woken when the form moved.
    pub(crate) fn set(&self, form: OwnForm) {
        let moved = {
            let mut slot = self.0.write().unwrap();
            let moved = slot.as_ref().is_none_or(|was| was.tag() != form.tag());
            *slot = Some(form);
            moved
        };
        if moved {
            self.1.notify_one();
        }
    }

    /// Emptied: a session starts or stops, and the form of the one before
    /// is not the next one's (the second re-review of the branch, 9).
    pub(crate) fn clear(&self) {
        *self.0.write().unwrap() = None;
    }

    /// Until the form moves (one waiter: the presence driver).
    pub(crate) async fn changed(&self) {
        self.1.notified().await
    }
}

/// What a session remembers of the last look: the moves of the secret
/// store, the state, and the form they gave. The secret is read again only
/// when one of the first two moved.
pub(crate) struct Seen {
    changes: u64,
    state: Option<PqState>,
    pub(crate) form: OwnForm,
}

impl PqKeys {
    /// The form of this device now ([`OwnForm`]), the secret read only
    /// when the store moved or the state changed since `last`.
    pub(crate) async fn own_form_after(&self, me: &PubKey, last: Option<&Seen>) -> Result<Seen> {
        let changes = self.identity.pq_changes();
        let state = match self.state(me).await {
            Ok(state) => state,
            Err(e) => {
                let form = match pq_keys::get(&self.store, me.as_hex()).await? {
                    Some(_) => OwnForm::Waits,
                    None => OwnForm::Asks,
                };
                eprintln!("messenger pq: the state of this device not read ({e}): {}", form.word());
                return Ok(Seen { changes, state: None, form });
            }
        };
        // `Off` reads no secret: what the relays said is looked at anew.
        if state == PqState::Off {
            let form = if self.own_classical(me).await { OwnForm::Classical } else { OwnForm::Asks };
            return Ok(Seen { changes, state: Some(state), form });
        }
        if let Some(last) = last.filter(|l| l.changes == changes && l.state == Some(state)) {
            return Ok(Seen { changes, state: Some(state), form: last.form.clone() });
        }
        let form = match state {
            PqState::Off => unreachable!("taken above"),
            PqState::NeedsConfirm { .. } => OwnForm::Waits,
            PqState::Ready | PqState::Unpublished => match self.identity.pq().await? {
                // Gone between the two reads: the next look sees it.
                None => OwnForm::Waits,
                Some(pq) => OwnForm::Hybrid { presence: PqHalf::new(pq.secret.derive(Label::Presence), pq.generation) },
            },
        };
        Ok(Seen { changes, state: Some(state), form })
    }
}

/// The form of this device at the start of a session, put where the
/// presence driver reads it, before it does.
pub(crate) async fn at_start(pq: &PqKeys, slot: &FormSlot, me: &PubKey) -> Option<Seen> {
    let seen = match pq.own_form_after(me, None).await {
        Ok(seen) => Some(seen),
        Err(e) => {
            eprintln!("messenger pq: the form of this device not read, it asks for now: {e}");
            None
        }
    };
    slot.set(seen.as_ref().map(|s| s.form.clone()).unwrap_or(OwnForm::Asks));
    seen
}

/// Runs for the life of a session: the form of this device looked at
/// whenever what this device knows of its record moves
/// (`PqKeys::own_changed`: a relay answered, the bound passed, a record of
/// mine came), and at every [`FORM_TICK`] for the rest (the protection
/// turned on here, the device confirmed, a reset). A change is put in the
/// slot, which wakes the presence driver (`FormSlot::changed`).
pub(crate) async fn form_loop(pq: Arc<PqKeys>, slot: FormSlot, me: PubKey, mut seen: Option<Seen>) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(FORM_TICK) => {}
            _ = pq.own_changed.notified() => {}
        }
        let now = match pq.own_form_after(&me, seen.as_ref()).await {
            Ok(now) => now,
            Err(e) => {
                eprintln!("messenger pq: the form of this device not read: {e}");
                continue;
            }
        };
        if seen.as_ref().is_none_or(|s| s.form.tag() != now.form.tag()) {
            eprintln!("messenger pq: this device's own keys are now {}", now.form.word());
            slot.set(now.form.clone());
        }
        seen = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MessengerRuntime;
    use messenger_core::MessengerConfig;
    use messenger_testkit::MemorySecretStore;

    /// The half the golden set of the hybrid keys starts from is the label
    /// `presence/1` of the account secret
    /// (crates/messenger/presence/golden/presence-v2.json).
    #[test]
    fn the_half_is_the_label_of_the_account_secret() {
        let g: serde_json::Value = serde_json::from_str(include_str!("../../../presence/golden/presence-v2.json")).unwrap();
        let mut pqs = [0u8; 32];
        pqs.copy_from_slice(&hex::decode(g["inputs"]["pqs_hex"].as_str().unwrap()).unwrap());
        let secret = veydan_pq::AccountSecret::from_bytes(pqs);
        assert_eq!(hex::encode(&secret.derive(Label::Presence)[..]), g["k_pq_hex"].as_str().unwrap());
    }

    /// The review of task 5б, F6: two secrets under one generation (two
    /// devices that turned the protection on at once) are two forms, or a
    /// device goes on with the keys of the replaced one until it restarts.
    #[test]
    fn two_secrets_under_one_generation_are_two_forms() {
        let form = |seed: u8| {
            let secret = veydan_pq::AccountSecret::from_bytes([seed; 32]);
            OwnForm::Hybrid { presence: PqHalf::new(secret.derive(Label::Presence), 3) }
        };
        assert_ne!(form(1).tag(), form(2).tag());
    }

    /// F7: before a relay said whether the account has a record (D23), a
    /// device without the secret is no classical one: it keeps its own
    /// presence and focus quiet (decision M14), and is classical
    /// once a relay answered.
    #[tokio::test]
    async fn before_a_relay_answered_of_the_record_the_device_keeps_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        // Not `testing::log_in`: its device was told by the relays already.
        let nsec = messenger_identity::keys::nsec(&nostr::key::Keys::generate());
        rt.identity().import_nsec(&nsec).await.unwrap();
        let me = rt.pq_me().await.unwrap();
        let slot = FormSlot::default();
        let first = at_start(&rt.pq, &slot, &me).await.unwrap();
        assert_ne!(first.form.word(), "classical", "no relay answered");
        assert!(first.form.keys().is_none());
        assert_eq!(rt.pq_status().await.unwrap().own_sync, "asks");
        rt.pq.mark_told(&me).await;
        let answered = rt.pq.own_form_after(&me, Some(&first)).await.unwrap();
        assert_eq!(answered.form.word(), "classical", "a relay answered: as before");
        assert_eq!(rt.pq_status().await.unwrap().own_sync, "classical");
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn the_form_follows_the_state() {
        let dir = tempfile::tempdir().unwrap();
        let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        crate::testing::log_in(&rt).await;
        let me = rt.pq_me().await.unwrap();
        // A relay answered that the account has no record (M14).
        rt.pq.mark_told(&me).await;
        let slot = FormSlot::default();
        let first = at_start(&rt.pq, &slot, &me).await.unwrap();
        assert_eq!(first.form.word(), "classical");

        let pq = rt.identity().pq_create().await.unwrap();
        let seen = rt.pq.own_form_after(&me, Some(&first)).await.unwrap();
        assert!(seen.form.tag().starts_with(&format!("hybrid:{}:", pq.generation)), "the store moved: read again");
        at_start(&rt.pq, &slot, &me).await;
        assert_eq!(slot.get().unwrap().generation(), Some(pq.generation));
        assert_eq!(slot.get().unwrap().word(), "hybrid");
        let again = rt.pq.own_form_after(&me, Some(&seen)).await.unwrap();
        assert_eq!(again.form.tag(), seen.form.tag());

        // A record of another key under a newer generation: to be confirmed.
        let other = veydan_pq::AccountSecret::from_bytes([7u8; 32]);
        let kem = other.kem().public_key().as_bytes().to_vec();
        messenger_store::pq_keys::apply(rt.store(), me.as_hex(), pq.generation + 1, &kem, &"ab".repeat(32), 1, 1).await.unwrap();
        let waits = rt.pq.own_form_after(&me, Some(&again)).await.unwrap();
        assert_eq!(waits.form.word(), "waits");
        assert!(waits.form.keys().is_none());
        assert_eq!(rt.pq_status().await.unwrap().own_sync, "waits");
        rt.shutdown().await;
    }
}
