// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The messenger's side of the linking of devices
//! (internal/cloud-recovery.md §6, internal/messenger-wire.md §3): the notes
//! to and from a temporary key T, the typed code on the relays, the nsec
//! handed over after the lock's secret and taken over on the new device,
//! and the deletions at the end. The relays are the runtime's
//! (`messenger_runtime::tempkey`); this file speaks the words of the seams.
//!
//! [`LinkWire`] serves `PeerNotes::send_to_key`, `send_to_key_sealed`,
//! `listen_as` and `send_own` (`device.link.done`, `recovery.cancel`;
//! through `ServiceNotes`), and is the seam [`DeviceLink`] itself. The one-time
//! post-quantum key of a link (decision D16 of internal/pq-plan.md) is
//! the runtime's to derive from the seed T carries; the post-quantum
//! secret of the account that comes with a link is taken by
//! `crate::pq_account::adopt`. The outer keys of the wraps it sent are kept
//! in memory until [`DeviceLink::withdraw`]: a restart of the app forgets
//! them, and the `expiration` of the wrap is then the only cleaning.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use messenger_core::envelope::{Envelope, KIND_LINK_CODE, T_DEVICE_LINK, T_DEVICE_LINK_DONE};
use messenger_core::{EventId, MessengerError, PubKey};
use messenger_runtime::tempkey::{self, OWN_SERVERS};
use messenger_runtime::tempkey::{LinkOffer as WireOffer, LinkPurpose as WirePurpose};
use messenger_runtime::MessengerRuntime;
use nostr::prelude::{Keys, SecretKey};
use tauri::{AppHandle, Manager};
use tokio::sync::mpsc;
use veydan_lock::Lock;
use veydan_shell::seams::{
    code, CloudError, DeviceLink, LinkCodeFound, LinkOffer, LinkPurpose, Note, PqCarried, PqRoad,
    SeamFuture, TakenOver, TempKey, LINK_TTL_SECS, TO_KEY_TYPES,
};
use zeroize::Zeroizing;

use crate::commands::MessengerState;

/// The text of `veydan_lock::Error::Other` for a secret that is not the
/// lock's (`ERR_WRONG` of crates/lock); any other `Other` is a failure.
const LOCK_WRONG_PASSWORD: &str = "Wrong password";

/// The kind of a gift wrap, for the deletion of one.
const KIND_GIFT_WRAP: u16 = 1059;

/// How many notes to T wait for a slow reader.
const NOTES_QUEUE: usize = 16;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn bad_request(message: impl Into<String>) -> CloudError {
    CloudError::new(code::BAD_REQUEST, message)
}

/// What the runtime said, in the words of the seams: a relay out of reach
/// is `no_relay`, the user's own servers `no_host`; the rest as
/// [`seam_error`] says.
pub fn from_runtime(e: MessengerError) -> CloudError {
    seam_error(e, code::NO_RELAY)
}

/// An error of the messenger in the words of the seams, `transport` the
/// code of its network failing (`no_relay` for the relays of a link,
/// `transport` elsewhere). Whatever else the messenger says is a failure
/// of this device — its data file, the box of its secrets, the keys it
/// keeps there (a box whose key was replaced, a stored secret that is not
/// the identity's) — and is `storage`; an argument it refused is
/// `bad_request`. Never `crypto`: the module `cloud` reads that as
/// something broken in what it was given (a signature, the log of another
/// device that does not open: `SyncError::Crypto`, the pause `log_broken`
/// of the course), and a key of this device that did not load is not that
/// (row 151 of internal/pq-plan.md).
pub fn seam_error(e: MessengerError, transport: &'static str) -> CloudError {
    match e {
        MessengerError::Transport(m) => CloudError::new(transport, m),
        MessengerError::Invalid(m) if m == OWN_SERVERS => {
            CloudError::new(code::NO_HOST, "the servers in use are the user's own")
        }
        MessengerError::Invalid(m) => CloudError::new(code::BAD_REQUEST, m),
        MessengerError::NotLoggedIn => {
            CloudError::new(code::NO_IDENTITY, "no identity on this device")
        }
        MessengerError::SecretsLocked => CloudError::new(code::LOCKED, "the lock is closed"),
        other @ (MessengerError::Storage(_)
        | MessengerError::Io(_)
        | MessengerError::SecretMissing(_)
        | MessengerError::Crypto(_)
        | MessengerError::Other(_)) => CloudError::new(code::STORAGE, other.to_string()),
    }
}

/// The note `recovery.cancel` to my own devices (messenger-wire.md §3).
pub const T_RECOVERY_CANCEL: &str = "recovery.cancel";

/// What a note to my own devices must carry: `device.link.done` the key
/// T of its link (`t_pub`), `recovery.cancel` the id of its request
/// (`request_id`, a word of at most 128 characters); any other type does
/// not go to my devices.
pub fn check_own_fields(note: &Note) -> Result<(), CloudError> {
    let field = |name: &str| {
        note.fields
            .get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
    };
    match note.t.as_str() {
        T_DEVICE_LINK_DONE => pubkey(field("t_pub")).map(drop),
        T_RECOVERY_CANCEL => {
            let id = field("request_id");
            let word = !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
            if word {
                Ok(())
            } else {
                Err(bad_request("a cancel names its request"))
            }
        }
        t => Err(bad_request(format!(
            "{t:?} is not a note to my own devices"
        ))),
    }
}

/// What the lock said to a secret, in the words of the seams: its
/// database or another failure of the device is `storage`, a value that
/// does not decrypt `crypto` (row 151 of internal/pq-plan.md: `crypto`
/// is never a failure of the device).
fn from_lock(e: veydan_lock::Error) -> CloudError {
    match e {
        veydan_lock::Error::Other(m) if m == LOCK_WRONG_PASSWORD => {
            CloudError::new(code::WRONG_PASSWORD, "the secret is not the lock's")
        }
        veydan_lock::Error::VaultLocked | veydan_lock::Error::VaultMismatch => {
            CloudError::new(code::LOCKED, "the lock is closed")
        }
        veydan_lock::Error::Db(m) | veydan_lock::Error::Other(m) => {
            CloudError::new(code::STORAGE, m)
        }
        other => CloudError::new(code::CRYPTO, other.to_string()),
    }
}

/// A key as the contract writes it: 64 hex, lower case.
fn pubkey(hex: &str) -> Result<PubKey, CloudError> {
    let lower = hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    PubKey::parse(hex)
        .filter(|_| lower)
        .ok_or_else(|| bad_request("a key is 64 hex characters in lower case"))
}

/// The keys of a secret of 32 bytes; the copy is wiped with the keys.
fn keys_of(secret: &[u8; 32]) -> Result<Keys, CloudError> {
    SecretKey::from_slice(secret)
        .map(Keys::new)
        .map_err(|_| CloudError::new(code::CRYPTO, "not a key of secp256k1"))
}

/// The `expiration` of a note to a key (messenger-wire.md §3): `device.link`
/// at most ten minutes ahead, ten when none is asked; `recovery.answer` the
/// `expires_at` of its request, which the caller gives.
pub fn expiration_of(note: &Note, now: u64) -> Result<u64, CloudError> {
    match (note.t.as_str(), note.expires_at) {
        (T_DEVICE_LINK, None) => Ok(now + LINK_TTL_SECS),
        (T_DEVICE_LINK, Some(at)) if at > now && at <= now + LINK_TTL_SECS => Ok(at),
        (T_DEVICE_LINK, Some(_)) => Err(bad_request("a device link expires within ten minutes")),
        (_, Some(at)) if at > now => Ok(at),
        (_, Some(_)) => Err(bad_request("the note has expired already")),
        (t, None) => Err(bad_request(format!(
            "a note of type {t:?} names its expiration"
        ))),
    }
}

/// The envelope of a note: `{"v":1,"t":…,…fields}`.
pub fn envelope_of(note: &Note) -> Envelope {
    let mut envelope = Envelope::new(&note.t);
    envelope.fields = note.fields.clone();
    envelope.fields.remove("v");
    envelope.fields.remove("t");
    envelope
}

/// A note that came to T, as the seams give it: only of [`TO_KEY_TYPES`].
pub fn note_of(envelope: Envelope, from: &PubKey) -> Option<Note> {
    if !TO_KEY_TYPES.contains(&envelope.t.as_str()) {
        return None;
    }
    let mut note = Note::new(envelope.t, envelope.fields);
    note.from = Some(from.as_hex().to_string());
    Some(note)
}

/// The purpose of a link in the words of the runtime.
fn wire_purpose(purpose: LinkPurpose) -> WirePurpose {
    match purpose {
        LinkPurpose::Account => WirePurpose::Account,
        LinkPurpose::Confirm => WirePurpose::Confirm,
    }
}

/// What a code event offers, in the words of the seams.
fn offer_of(offer: WireOffer) -> LinkOffer {
    match offer {
        WireOffer::Old => LinkOffer::Old,
        WireOffer::Key { kem, purpose, mac } => LinkOffer::Key {
            kem: kem.to_base64(),
            purpose: match purpose {
                WirePurpose::Account => LinkPurpose::Account,
                WirePurpose::Confirm => LinkPurpose::Confirm,
            },
            mac,
        },
        WireOffer::Unreadable => LinkOffer::Unreadable,
    }
}

/// A wrap sent to a key T and the key that signed its outside.
struct SentWrap {
    id: EventId,
    wrapper: Keys,
}

/// Where the runtime and the lock of a link come from.
enum Source {
    /// The app: its running messenger and its lock.
    App(AppHandle),
    /// A runtime and a lock held directly, without an app (the tests).
    #[cfg(test)]
    Parts(Arc<MessengerRuntime>, Arc<Lock>),
    /// Nothing behind it.
    Detached,
}

/// The messenger's side of a link. Without an app (tests) every call that
/// needs the runtime is `messenger_stopped`.
pub struct LinkWire {
    source: Source,
    sent: Mutex<HashMap<String, Vec<SentWrap>>>,
}

fn guard<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn stopped(message: &str) -> CloudError {
    CloudError::new(code::MESSENGER_STOPPED, message)
}

impl LinkWire {
    fn with_source(source: Source) -> Self {
        Self {
            source,
            sent: Mutex::new(HashMap::new()),
        }
    }

    /// The side of a link of the running messenger of `app`.
    pub fn new(app: AppHandle) -> Self {
        Self::with_source(Source::App(app))
    }

    /// A side with no messenger behind it.
    pub fn detached() -> Self {
        Self::with_source(Source::Detached)
    }

    /// A side over a runtime and a lock without an app.
    #[cfg(test)]
    fn with_parts(runtime: Arc<MessengerRuntime>, lock: Arc<Lock>) -> Self {
        Self::with_source(Source::Parts(runtime, lock))
    }

    fn runtime(&self) -> Result<Arc<MessengerRuntime>, CloudError> {
        match &self.source {
            Source::App(app) => {
                let state = app
                    .try_state::<MessengerState>()
                    .ok_or_else(|| stopped("the messenger is not in the product"))?;
                state.runtime().map_err(|e| stopped(&e.to_string()))
            }
            #[cfg(test)]
            Source::Parts(runtime, _) => Ok(runtime.clone()),
            Source::Detached => Err(stopped("the messenger does not run")),
        }
    }

    fn lock(&self) -> Result<&Lock, CloudError> {
        match &self.source {
            Source::App(app) => app
                .try_state::<Lock>()
                .map(|state| state.inner())
                .ok_or_else(|| CloudError::new(code::LOCKED, "the app has no lock in place")),
            #[cfg(test)]
            Source::Parts(_, lock) => Ok(lock),
            Source::Detached => Err(stopped("the messenger does not run")),
        }
    }

    /// The key event of an answer to a recovery request, signed by `t`,
    /// naming its one-time key (internal/cloud-recovery.md 8.7). A T
    /// without one is `bad_request`: nothing is published.
    pub async fn offer_answer_key(&self, t: &TempKey, created_at: u64, expires_at: u64) -> Result<(), CloudError> {
        let seed = t
            .kem_seed()
            .ok_or_else(|| bad_request("the key of the answers is offered only with a one-time key"))?;
        let keys = keys_of(t.secret_bytes())?;
        let created_at = i64::try_from(created_at).map_err(|_| bad_request("the time is out of range"))?;
        let expires_at = i64::try_from(expires_at).map_err(|_| bad_request("the expiration is out of range"))?;
        self.runtime()?
            .publish_answer_key(&keys, seed, created_at, expires_at)
            .await
            .map_err(from_runtime)?;
        Ok(())
    }

    /// What the relays of the project hold of the key event of an answer of
    /// `t_pub`, after a real answer of theirs.
    pub async fn answer_key(&self, t_pub: &str) -> Result<veydan_shell::seams::AnswerKey, CloudError> {
        use messenger_runtime::tempkey::AnswerOffer;
        use veydan_shell::seams::AnswerKey;
        let t = pubkey(t_pub)?;
        Ok(match self.runtime()?.find_answer_key(&t).await.map_err(from_runtime)? {
            AnswerOffer::Key(kem) => AnswerKey::Key(kem.to_base64()),
            AnswerOffer::Old => AnswerKey::Old,
            AnswerOffer::Expired => AnswerKey::Expired,
            AnswerOffer::Unreadable => AnswerKey::Unreadable,
        })
    }

    /// A note to the key `to`, checked by `ServiceNotes` already: wrapped by
    /// the runtime, its outer key kept for [`DeviceLink::withdraw`].
    pub async fn send_to_key(&self, note: &Note, to: &str) -> Result<(), CloudError> {
        let to_key = pubkey(to)?;
        let expiration = expiration_of(note, now())?;
        let rt = self.runtime()?;
        let kept = rt
            .send_note_to_key(&to_key, &envelope_of(note), expiration as i64)
            .await
            .map_err(from_runtime)?;
        guard(&self.sent)
            .entry(to.to_string())
            .or_default()
            .push(SentWrap {
                id: kept.wrap.id,
                wrapper: kept.wrapper,
            });
        Ok(())
    }

    /// [`Self::send_to_key`] in a hybrid wrap, sealed to `to` and to the
    /// one-time key `kem` its holder showed; kept for the withdrawal as
    /// the other is. A key that does not read sends nothing.
    pub async fn send_to_key_sealed(&self, note: &Note, to: &str, kem: &str) -> Result<(), CloudError> {
        let to_key = pubkey(to)?;
        let expiration = expiration_of(note, now())?;
        let rt = self.runtime()?;
        let kept = rt
            .send_note_to_key_sealed(&to_key, kem, &envelope_of(note), expiration as i64)
            .await
            .map_err(|e| match e {
                MessengerError::Invalid(m) if m != OWN_SERVERS => bad_request(m),
                other => from_runtime(other),
            })?;
        guard(&self.sent)
            .entry(to.to_string())
            .or_default()
            .push(SentWrap {
                id: kept.wrap.id,
                wrapper: kept.wrapper,
            });
        Ok(())
    }

    /// A note to my own devices (messenger-wire.md §3): `device.link.done`
    /// with the `t_pub` of the link, `recovery.cancel` with the
    /// `request_id` of the request cancelled (cloud-recovery.md 8.5, step
    /// 4). Sealed to the key of my account as every note to myself, on the
    /// relays of the project, with the real time (`send_own_note_now`):
    /// the other devices hear it on their subscription and the module
    /// `cloud` takes their alert down (`cancel::on_cancel_note`). Any
    /// other type is `bad_request`.
    pub async fn send_own(&self, note: &Note) -> Result<(), CloudError> {
        check_own_fields(note)?;
        let rt = self.runtime()?;
        rt.send_own_note_now(&envelope_of(note))
            .await
            .map_err(from_runtime)?;
        Ok(())
    }

    /// The notes of [`TO_KEY_TYPES`] that come to T, the signer of each
    /// seal in `from` and the form of its wrap in `hybrid`. T goes into
    /// the runtime's listener, with the one-time post-quantum key of its
    /// seed when it carries one, and is wiped with it when the receiver is
    /// dropped.
    pub async fn listen_as(&self, t: TempKey) -> Result<mpsc::Receiver<Note>, CloudError> {
        let rt = self.runtime()?;
        let keys = keys_of(t.secret_bytes())?;
        let heard = rt.listen_as_key(keys, t.kem_seed()).await.map_err(from_runtime);
        drop(t);
        let mut heard = heard?;
        let (tx, rx) = mpsc::channel(NOTES_QUEUE);
        tauri::async_runtime::spawn(async move {
            loop {
                let next = tokio::select! {
                    _ = tx.closed() => break,
                    next = heard.recv() => next,
                };
                let Some(heard) = next else { break };
                let Some(mut note) = note_of(heard.note.envelope, &heard.note.from) else {
                    continue;
                };
                note.hybrid = heard.hybrid;
                if tx.send(note).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

impl DeviceLink for LinkWire {
    fn hand_over<'a>(&'a self, password: Option<&'a str>) -> SeamFuture<'a, Zeroizing<[u8; 32]>> {
        Box::pin(async move {
            let lock = self.lock()?;
            if lock.enabled().await {
                let secret = password.filter(|p| !p.is_empty()).ok_or_else(|| {
                    CloudError::new(code::WRONG_PASSWORD, "the secret of the lock is needed")
                })?;
                // An unlock: the counter of failures and its pause apply.
                lock.unlock(secret).await.map_err(from_lock)?;
            }
            let keys = self
                .runtime()?
                .identity()
                .load_keys()
                .await
                .map_err(from_runtime)?;
            Ok(Zeroizing::new(keys.secret_key().to_secret_bytes()))
        })
    }

    fn take_over<'a>(
        &'a self,
        nsec: Zeroizing<[u8; 32]>,
        pq: Option<PqCarried>,
        password: Option<&'a str>,
    ) -> SeamFuture<'a, TakenOver> {
        Box::pin(async move {
            let keys = keys_of(&nsec)?;
            drop(nsec);
            let me = keys.public_key().to_hex();
            let rt = self.runtime()?;
            if let Some(identity) = rt.identity().get().await.map_err(from_runtime)? {
                return if identity.pubkey.as_hex() == me {
                    // The same account, taken over once already (a second
                    // try after a failure): the secret is taken all the same.
                    let pq = match pq {
                        Some(pq) => Some(crate::pq_account::adopt(&rt, pq, Some(PqRoad::Link)).await?),
                        None => None,
                    };
                    let (unconfirmed, unconfirmed_unknown) = crate::pq_account::unconfirmed(&rt, pq.is_some()).await;
                    Ok(TakenOver { pubkey: me, pq, unconfirmed, unconfirmed_unknown })
                } else {
                    Err(CloudError::new(
                        code::IDENTITY_EXISTS,
                        "another identity is on this device",
                    ))
                };
            }
            let lock = self.lock()?;
            if lock.is_locked().await {
                let secret = password
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| CloudError::new(code::LOCKED, "the lock is closed"))?;
                lock.unlock(secret).await.map_err(from_lock)?;
            }
            let secret = Zeroizing::new(keys.secret_key().to_secret_hex());
            // From the key to the secret that came with it nothing turns
            // the protection on by itself, whoever starts a session.
            let _enabling_held = rt.pq_auto_hold();
            rt.identity()
                .import_nsec(&secret)
                .await
                .map_err(from_runtime)?;
            // The secret of the account before the first session of this
            // device: checked against the record of the account on the
            // relays of the project, which the link itself just used. A
            // failure to take it (not a refusal: the store, the lock) does
            // not undo the account, which is in place; it is told as a
            // refusal so that the page says «confirm this device».
            let pq = match pq {
                Some(pq) => Some(match crate::pq_account::adopt(&rt, pq, Some(PqRoad::Link)).await {
                    Ok(adopted) => adopted,
                    Err(e) => {
                        eprintln!("cloud link: the post-quantum secret was not taken: {e}");
                        veydan_shell::seams::PqAdopted::Refused(e.code)
                    }
                }),
                None => None,
            };
            // And whether the device is left to be confirmed, said with
            // the take-over and not found out later.
            let (unconfirmed, unconfirmed_unknown) = crate::pq_account::unconfirmed(&rt, pq.is_some()).await;
            rt.refresh_signer().await.map_err(from_runtime)?;
            // The link came over the relays of the project (the new device
            // listened by the manifest in use), so a device that has not
            // chosen its servers yet is put on the project's: no second step
            // of the onboarding after «У меня уже есть устройство» (E1). The
            // manifest check needs the network; a failure there does not
            // undo the link.
            if rt.relays().servers_mode().await.map_err(from_runtime)?.is_none() {
                if let Err(e) = rt.servers_use_veydan().await {
                    eprintln!("cloud link: the servers of the project were not applied: {e}");
                }
            }
            Ok(TakenOver { pubkey: me, pq, unconfirmed, unconfirmed_unknown })
        })
    }

    fn one_time_key(&self, t: &TempKey) -> Option<String> {
        t.kem_seed().map(messenger_runtime::tempkey::one_time_kem_public)
    }

    fn publish_code<'a>(
        &'a self,
        t: &'a TempKey,
        d: &'a str,
        expires_at: u64,
        purpose: LinkPurpose,
        mac: Option<&'a [u8; 32]>,
    ) -> SeamFuture<'a, String> {
        Box::pin(async move {
            let keys = keys_of(t.secret_bytes())?;
            let rt = self.runtime()?;
            // A key never goes on the relays without the proof that binds
            // it to T under the code.
            let offer = match (t.kem_seed(), mac) {
                (Some(seed), Some(mac)) => Some((seed, wire_purpose(purpose), mac)),
                (Some(_), None) => {
                    return Err(CloudError::new(code::CRYPTO, "the one-time key of a link is published only with its proof"))
                }
                (None, _) => None,
            };
            let id = rt
                .publish_link_code(&keys, d, expires_at as i64, offer)
                .await
                .map_err(from_runtime)?;
            Ok(id.as_hex().to_string())
        })
    }

    fn find_code<'a>(
        &'a self,
        d: &'a str,
        t_pub: Option<&'a str>,
    ) -> SeamFuture<'a, Option<LinkCodeFound>> {
        Box::pin(async move {
            let t = t_pub.map(pubkey).transpose()?;
            let found = self
                .runtime()?
                .find_link_code(d, t.as_ref())
                .await
                .map_err(from_runtime)?;
            Ok(found.map(|f| LinkCodeFound {
                t_pub: f.pubkey.as_hex().to_string(),
                expires_at: f.expiration,
                offer: offer_of(f.offer),
            }))
        })
    }

    fn send_done<'a>(&'a self, t_pub: &'a str, sealed: bool) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            pubkey(t_pub)?;
            let rt = self.runtime()?;
            let envelope = Envelope::new(T_DEVICE_LINK_DONE).with("t_pub", t_pub);
            let sent = match sealed {
                true => rt.send_own_note_now(&envelope).await,
                false => rt.send_own_note_classic(&envelope).await,
            };
            sent.map(|_| ()).map_err(from_runtime)
        })
    }

    fn delete_code<'a>(&'a self, t: &'a TempKey, event_id: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let id =
                EventId::parse(event_id).ok_or_else(|| bad_request("an event id is 64 hex"))?;
            let keys = keys_of(t.secret_bytes())?;
            let rt = self.runtime()?;
            rt.delete_events(&keys, &[id], KIND_LINK_CODE)
                .await
                .map_err(from_runtime)
        })
    }

    fn await_done<'a>(&'a self, t_pub: &'a str, until: u64) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            pubkey(t_pub)?;
            let rt = self.runtime()?;
            rt.await_own_note(T_DEVICE_LINK_DONE, "t_pub", t_pub, until as i64)
                .await
                .map_err(from_runtime)
        })
    }

    fn withdraw<'a>(&'a self, t_pub: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let sent = guard(&self.sent).remove(t_pub).unwrap_or_default();
            if sent.is_empty() {
                return Ok(());
            }
            let rt = self.runtime()?;
            let mut failed = None;
            for wrap in sent {
                if let Err(e) = rt
                    .delete_events(&wrap.wrapper, &[wrap.id], KIND_GIFT_WRAP)
                    .await
                {
                    failed = Some(from_runtime(e));
                }
            }
            failed.map_or(Ok(()), Err)
        })
    }

    fn qr_svg<'a>(&'a self, text: &'a str) -> SeamFuture<'a, String> {
        Box::pin(async move { tempkey::link_qr_svg(text).map_err(|e| bad_request(e.to_string())) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Map};

    fn link_note(expires_at: Option<u64>) -> Note {
        let mut fields = Map::new();
        fields.insert("blob".into(), json!("AQID"));
        let mut note = Note::new(T_DEVICE_LINK, fields);
        note.expires_at = expires_at;
        note
    }

    #[test]
    fn a_link_expires_within_ten_minutes_and_an_answer_when_its_request_does() {
        let now = 1_791_000_000;
        assert_eq!(expiration_of(&link_note(None), now), Ok(now + 600));
        assert_eq!(expiration_of(&link_note(Some(now + 60)), now), Ok(now + 60));
        for late in [Some(now + 601), Some(now), Some(now - 1)] {
            assert_eq!(
                expiration_of(&link_note(late), now).map_err(|e| e.code),
                Err(code::BAD_REQUEST.into())
            );
        }
        let mut answer = Note::new("recovery.answer", Map::new());
        assert!(
            expiration_of(&answer, now).is_err(),
            "an answer names the end of its request"
        );
        answer.expires_at = Some(now + 1800);
        assert_eq!(expiration_of(&answer, now), Ok(now + 1800));
    }

    #[test]
    fn a_note_goes_as_an_envelope_and_comes_back_with_its_sealer() {
        let mut note = link_note(None);
        note.fields.insert("t".into(), json!("forged"));
        let envelope = envelope_of(&note);
        assert_eq!(
            envelope.encode(),
            r#"{"v":1,"t":"device.link","blob":"AQID"}"#
        );
        let from = PubKey::parse(&"ab".repeat(32)).expect("key");
        let back = note_of(Envelope::parse(&envelope.encode()).expect("parse"), &from)
            .expect("a note to T");
        assert_eq!(back.t, T_DEVICE_LINK);
        assert_eq!(back.fields.get("blob"), Some(&json!("AQID")));
        assert_eq!(back.from.as_deref(), Some("ab".repeat(32).as_str()));
        // Only the notes to a key T are given; anything else that came is dropped.
        assert!(note_of(Envelope::new("recovery.share"), &from).is_none());
        assert!(note_of(Envelope::new(T_DEVICE_LINK_DONE), &from).is_none());
    }

    #[test]
    fn the_errors_of_the_runtime_and_the_lock_speak_the_words_of_the_seams() {
        assert_eq!(
            from_runtime(MessengerError::Transport("no relay connected".into())).code,
            code::NO_RELAY
        );
        assert_eq!(
            from_runtime(MessengerError::Invalid(OWN_SERVERS.into())).code,
            code::NO_HOST
        );
        assert_eq!(
            from_runtime(MessengerError::NotLoggedIn).code,
            code::NO_IDENTITY
        );
        assert_eq!(
            from_runtime(MessengerError::SecretsLocked).code,
            code::LOCKED
        );
        assert_eq!(
            from_lock(veydan_lock::Error::Other("Wrong password".into())).code,
            code::WRONG_PASSWORD
        );
        assert_eq!(
            from_lock(veydan_lock::Error::VaultLocked).code,
            code::LOCKED
        );
        // A failure of the storage is not a wrong secret, and not crypto.
        let disk = from_lock(veydan_lock::Error::Other("disk".into()));
        assert_eq!(
            (disk.code.as_str(), disk.message.as_str()),
            (code::STORAGE, "disk")
        );
        assert_eq!(
            from_lock(veydan_lock::Error::Db("busy".into())).code,
            code::STORAGE
        );
        assert_eq!(
            from_lock(veydan_lock::Error::DecryptFailed).code,
            code::CRYPTO
        );
        assert_eq!(
            pubkey(&"AB".repeat(32)).err().map(|e| e.code).as_deref(),
            Some(code::BAD_REQUEST)
        );
        assert!(keys_of(&[0u8; 32]).is_err(), "zero is not a key");
    }

    /// Row 151 of internal/pq-plan.md: no error of the messenger is
    /// `crypto`, which the sync of the module `cloud` takes for a broken
    /// log of another device (`SyncError::Crypto`, the pause
    /// `log_broken`). A box whose key was replaced, a secret missing from
    /// it, a stored key that is not the identity's are failures of this
    /// device: `storage`.
    #[test]
    fn no_error_of_the_messenger_is_crypto() {
        let all = || {
            vec![
                MessengerError::Storage("the key of the box was replaced".into()),
                MessengerError::Io("disk".into()),
                MessengerError::SecretMissing("identity.nsec".into()),
                MessengerError::Crypto("stored secret does not match identity".into()),
                MessengerError::Other("anything".into()),
                MessengerError::Transport("no relay connected".into()),
                MessengerError::Invalid("pq: the generation is at its end".into()),
                MessengerError::Invalid(OWN_SERVERS.into()),
                MessengerError::NotLoggedIn,
                MessengerError::SecretsLocked,
            ]
        };
        for transport in [code::NO_RELAY, code::TRANSPORT] {
            let codes: Vec<String> = all()
                .into_iter()
                .map(|e| seam_error(e, transport).code)
                .collect();
            assert_eq!(
                codes,
                [
                    code::STORAGE,
                    code::STORAGE,
                    code::STORAGE,
                    code::STORAGE,
                    code::STORAGE,
                    transport,
                    code::BAD_REQUEST,
                    code::NO_HOST,
                    code::NO_IDENTITY,
                    code::LOCKED,
                ]
            );
        }
        for e in all() {
            assert_ne!(from_runtime(e).code, code::CRYPTO);
        }
        let replaced = from_runtime(MessengerError::Storage(
            "the key of the box was replaced".into(),
        ));
        assert_eq!(
            (replaced.code.as_str(), replaced.message.as_str()),
            (
                code::STORAGE,
                "storage error: the key of the box was replaced"
            )
        );
    }

    #[tokio::test]
    async fn without_a_messenger_nothing_goes_and_nothing_is_kept() {
        let wire = LinkWire::detached();
        let t = "ab".repeat(32);
        let stopped = wire
            .send_to_key(&link_note(None), &t)
            .await
            .err()
            .map(|e| e.code);
        assert_eq!(stopped.as_deref(), Some(code::MESSENGER_STOPPED));
        assert!(guard(&wire.sent).is_empty());
        let listen = wire
            .listen_as(TempKey::generate().expect("key"))
            .await
            .err()
            .map(|e| e.code);
        assert_eq!(listen.as_deref(), Some(code::MESSENGER_STOPPED));
        assert!(
            wire.withdraw(&t).await.is_ok(),
            "nothing was sent: nothing to delete"
        );
        // A cancel goes to the runtime, which is not there; one that names
        // no request, or a type that is not a note to my devices, goes
        // nowhere.
        let mut fields = Map::new();
        fields.insert("request_id".into(), json!("9c0f-req_1"));
        let cancel = wire
            .send_own(&Note::new(T_RECOVERY_CANCEL, fields))
            .await
            .err()
            .map(|e| e.code);
        assert_eq!(cancel.as_deref(), Some(code::MESSENGER_STOPPED));
        for fields in [
            Map::new(),
            json!({ "request_id": "" }).as_object().cloned().unwrap(),
            json!({ "request_id": "a b" }).as_object().cloned().unwrap(),
            json!({ "request_id": 7 }).as_object().cloned().unwrap(),
        ] {
            let bad = wire
                .send_own(&Note::new(T_RECOVERY_CANCEL, fields))
                .await
                .err()
                .map(|e| e.code);
            assert_eq!(bad.as_deref(), Some(code::BAD_REQUEST));
        }
        let other = wire
            .send_own(&Note::new("recovery.share", Map::new()))
            .await
            .err()
            .map(|e| e.code);
        assert_eq!(other.as_deref(), Some(code::BAD_REQUEST));
        let mut done = Map::new();
        done.insert("t_pub".into(), json!("nope"));
        let bad = wire
            .send_own(&Note::new(T_DEVICE_LINK_DONE, done))
            .await
            .err()
            .map(|e| e.code);
        assert_eq!(bad.as_deref(), Some(code::BAD_REQUEST));
        let svg = wire.qr_svg("veydan://link/ab/abandon").await.expect("svg");
        assert!(svg.contains("#ffffff"));
        assert!(wire.hand_over(None).await.is_err());
    }

    /// The box `messenger` of a lock as the store of a runtime, without the
    /// app: the very mapping of the app's store (`commands::lock_box`).
    struct LockBox(Arc<Lock>);

    #[async_trait::async_trait]
    impl messenger_core::SecretStore for LockBox {
        async fn get(&self, key: &str) -> messenger_core::Result<Option<Zeroizing<Vec<u8>>>> {
            crate::commands::lock_box::get(self.0.secret_box("messenger"), key).await
        }
        async fn put(&self, key: &str, value: &[u8]) -> messenger_core::Result<()> {
            crate::commands::lock_box::put(self.0.secret_box("messenger"), key, value).await
        }
        async fn delete(&self, key: &str) -> messenger_core::Result<()> {
            crate::commands::lock_box::delete(self.0.secret_box("messenger"), key).await
        }
        async fn is_unlocked(&self) -> bool {
            self.0.secret_box("messenger").is_unlocked()
        }
    }

    /// A device as the shell opens it: the data file with the tables of the
    /// core and of the lock, a lock with `secret`, the messenger on its box.
    async fn device(dir: &std::path::Path, secret: &str) -> (Arc<Lock>, Arc<MessengerRuntime>) {
        let lock_schema = veydan_core::Schema {
            module: "lock",
            steps: veydan_lock::SCHEMA_STEPS,
        };
        let db = veydan_core::db::open(
            &dir.join(veydan_core::db::DB_FILE),
            &[veydan_core::SCHEMA, lock_schema],
        )
        .await
        .expect("db");
        let lock = Arc::new(Lock::new(db));
        lock.open_default().await.expect("open");
        lock.set(Some(secret.into()), None, Some("pin".into()), None)
            .await
            .expect("set");
        let config = messenger_core::MessengerConfig::new(dir.join("messenger"));
        let rt = MessengerRuntime::start(config, Arc::new(LockBox(lock.clone())))
            .await
            .expect("start");
        (lock, Arc::new(rt))
    }

    /// The path the user hits on a real lock and a real messenger: A gives
    /// the nsec only for the secret of its lock (counted as an unlock), B
    /// opens its closed lock first, imports the identity, and refuses
    /// another one later.
    #[tokio::test]
    async fn the_lock_guards_the_nsec_on_both_devices() {
        let (dir_a, dir_b) = (
            tempfile::tempdir().expect("dir"),
            tempfile::tempdir().expect("dir"),
        );
        let (lock_a, rt_a) = device(dir_a.path(), "1357").await;
        rt_a.identity()
            .create("backup words")
            .await
            .expect("identity");
        let me = rt_a.identity().load_keys().await.expect("keys");
        lock_a.lock();
        let a = LinkWire::with_parts(rt_a.clone(), lock_a.clone());
        for wrong in [None, Some(""), Some("0000")] {
            let refused = a.hand_over(wrong).await.err().map(|e| e.code);
            assert_eq!(refused.as_deref(), Some(code::WRONG_PASSWORD), "{wrong:?}");
        }
        assert!(lock_a.is_locked().await, "a wrong secret opens nothing");
        let nsec = a.hand_over(Some("1357")).await.expect("hand over");
        assert_eq!(*nsec, me.secret_key().to_secret_bytes());

        let (lock_b, rt_b) = device(dir_b.path(), "2468").await;
        lock_b.lock();
        let b = LinkWire::with_parts(rt_b.clone(), lock_b.clone());
        let closed = b.take_over(nsec.clone(), None, None).await.err().map(|e| e.code);
        assert_eq!(closed.as_deref(), Some(code::LOCKED));
        let wrong = b
            .take_over(nsec.clone(), None, Some("0000"))
            .await
            .err()
            .map(|e| e.code);
        assert_eq!(wrong.as_deref(), Some(code::WRONG_PASSWORD));
        assert!(rt_b.identity().get().await.expect("get").is_none());
        let npub = b
            .take_over(nsec.clone(), None, Some("2468"))
            .await
            .expect("take over");
        assert_eq!(npub.pq, None, "no secret came, none was taken");
        let npub = npub.pubkey;
        assert_eq!(npub, me.public_key().to_hex());
        let held = rt_b.identity().get().await.expect("get").expect("identity");
        assert_eq!(held.pubkey.as_hex(), npub);
        // The same key again changes nothing; another one is refused.
        assert_eq!(b.take_over(nsec, None, None).await.expect("same").pubkey, npub);
        let other = b
            .take_over(Zeroizing::new([0x42; 32]), None, None)
            .await
            .err()
            .map(|e| e.code);
        assert_eq!(other.as_deref(), Some(code::IDENTITY_EXISTS));
        rt_a.shutdown().await;
        rt_b.shutdown().await;
    }

    /// Whether `event` matches the NIP-01 `filter`: ids, authors, kinds,
    /// tags, since, until (a limit cuts nothing here).
    fn matches(filter: &serde_json::Value, event: &serde_json::Value) -> bool {
        let Some(filter) = filter.as_object() else {
            return false;
        };
        let listed = |want: &serde_json::Value, v: &serde_json::Value| {
            want.as_array().is_some_and(|l| l.contains(v))
        };
        filter.iter().all(|(key, want)| match key.as_str() {
            "ids" => listed(want, &event["id"]),
            "authors" => listed(want, &event["pubkey"]),
            "kinds" => listed(want, &event["kind"]),
            "since" => event["created_at"].as_i64() >= want.as_i64(),
            "until" => event["created_at"].as_i64() <= want.as_i64(),
            key => match key.strip_prefix('#') {
                Some(name) => event["tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|t| t[0] == name && listed(want, &t[1])),
                None => true,
            },
        })
    }

    /// A relay of NIP-01 on a local socket, enough for two devices to
    /// talk: it keeps every event and answers `OK`, gives a `REQ` what it
    /// holds that matches, `EOSE`, then each new event that matches;
    /// negentropy it refuses, so a catch-up falls back to the `REQ`.
    async fn note_relay() -> String {
        use futures_util::{SinkExt, StreamExt};
        use serde_json::Value;
        use tokio_tungstenite::tungstenite::Message;
        type Sub = (usize, String, Vec<Value>, mpsc::UnboundedSender<String>);
        #[derive(Default)]
        struct Held {
            events: Vec<Value>,
            subs: Vec<Sub>,
        }
        let held = Arc::new(Mutex::new(Held::default()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url = format!(
            "ws://127.0.0.1:{}",
            listener.local_addr().expect("addr").port()
        );
        tokio::spawn(async move {
            let mut conns = 0;
            while let Ok((stream, _)) = listener.accept().await {
                conns += 1;
                let (conn, held) = (conns, held.clone());
                tokio::spawn(async move {
                    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    let (mut sink, mut frames) = ws.split();
                    let (tx, mut out) = mpsc::unbounded_channel::<String>();
                    tokio::spawn(async move {
                        while let Some(text) = out.recv().await {
                            if sink.send(Message::text(text)).await.is_err() {
                                break;
                            }
                        }
                    });
                    while let Some(Ok(frame)) = frames.next().await {
                        let Ok(Value::Array(m)) =
                            serde_json::from_str(frame.to_text().unwrap_or_default())
                        else {
                            continue;
                        };
                        let mut held = held.lock().unwrap();
                        match (m.first().and_then(Value::as_str), m.get(1)) {
                            (Some("EVENT"), Some(event)) => {
                                for (_, sub, filters, to) in &held.subs {
                                    if filters.iter().any(|f| matches(f, event)) {
                                        let _ = to.send(json!(["EVENT", sub, event]).to_string());
                                    }
                                }
                                held.events.push(event.clone());
                                let _ = tx.send(json!(["OK", event["id"], true, ""]).to_string());
                            }
                            (Some("REQ"), Some(Value::String(sub))) => {
                                let filters = m[2..].to_vec();
                                for event in held
                                    .events
                                    .iter()
                                    .filter(|e| filters.iter().any(|f| matches(f, e)))
                                {
                                    let _ = tx.send(json!(["EVENT", sub, event]).to_string());
                                }
                                let _ = tx.send(json!(["EOSE", sub]).to_string());
                                held.subs.retain(|(c, s, ..)| (*c, s) != (conn, sub));
                                held.subs.push((conn, sub.clone(), filters, tx.clone()));
                            }
                            (Some("CLOSE"), Some(Value::String(sub))) => {
                                held.subs.retain(|(c, s, ..)| (*c, s) != (conn, sub));
                            }
                            (Some("NEG-OPEN"), Some(sub)) => {
                                let _ = tx.send(
                                    json!(["NEG-ERR", sub, "error: no negentropy"]).to_string(),
                                );
                            }
                            _ => {}
                        }
                    }
                    held.lock().unwrap().subs.retain(|(c, ..)| *c != conn);
                });
            }
        });
        url
    }

    /// The servers of the project for `rt`, by a manifest that names the
    /// relay at `url` alone, signed by a project key of the test (as the
    /// runtime's own tests choose them, `servers::use_veydan_on`).
    async fn on_the_project_relay(rt: &MessengerRuntime, url: &str) {
        struct Serves(String);
        #[async_trait::async_trait]
        impl messenger_runtime::ManifestFetcher for Serves {
            async fn fetch(&self, _: &str) -> messenger_core::Result<String> {
                Ok(self.0.clone())
            }
        }
        let project = Keys::generate();
        let (mut m, _) = rt.relays().current_manifest().await.expect("manifest");
        m.serial += 1;
        let mut relay = m.relays[0].clone();
        relay.id = "test-0".into();
        relay.url = url.into();
        relay.regions = vec!["*".into()];
        relay.auth = None;
        m.relays = vec![relay];
        let body = m.sign(&project).expect("signed");
        rt.set_manifest_remote(messenger_runtime::ManifestRemote {
            fetcher: Arc::new(Serves(body)),
            urls: vec!["https://example.test/m.json".into()],
            pinned: project.public_key().to_hex(),
        });
        rt.servers_use_veydan().await.expect("servers");
    }

    /// `recovery.cancel` between two devices of one account on real
    /// runtimes and a relay (row 153 of internal/pq-plan.md): A sends it
    /// through the seam, the messenger of B hands it to the module as
    /// `cloud.note` with the id of the request, from the account itself.
    /// It runs where the messenger's test binaries run (the PR Gate).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancel_from_one_device_reaches_the_other_as_a_cloud_note() {
        use tokio::sync::broadcast::error::RecvError;
        let url = note_relay().await;
        let (dir_a, dir_b) = (
            tempfile::tempdir().expect("dir"),
            tempfile::tempdir().expect("dir"),
        );
        let (lock_a, rt_a) = device(dir_a.path(), "1357").await;
        let (_lock_b, rt_b) = device(dir_b.path(), "2468").await;
        on_the_project_relay(&rt_a, &url).await;
        on_the_project_relay(&rt_b, &url).await;
        rt_a.identity()
            .create("backup words")
            .await
            .expect("identity");
        let me = rt_a.identity().load_keys().await.expect("keys");
        let secret = Zeroizing::new(me.secret_key().to_secret_hex());
        rt_b.identity().import_nsec(&secret).await.expect("import");
        let mut events = rt_b.ui_events();
        rt_b.refresh_signer().await.expect("session");

        let a = LinkWire::with_parts(rt_a.clone(), lock_a.clone());
        let mut fields = Map::new();
        fields.insert("request_id".into(), json!("req-7f3a"));
        a.send_own(&Note::new(T_RECOVERY_CANCEL, fields))
            .await
            .expect("sent");
        let heard = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            loop {
                match events.recv().await {
                    Ok(e) if e.name == messenger_runtime::cloudnotes::UI_EVENT_CLOUD_NOTE => {
                        return e.payload
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => panic!("the events of B ended"),
                }
            }
        })
        .await
        .expect("B heard no cancel");
        assert_eq!(heard["t"], T_RECOVERY_CANCEL);
        assert_eq!(heard["fields"]["request_id"], "req-7f3a");
        assert_eq!(heard["from"], me.public_key().to_hex());
        rt_a.shutdown().await;
        rt_b.shutdown().await;
    }
}
