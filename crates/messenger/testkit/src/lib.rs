// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Test doubles shared by every messenger crate.
//!
//! - [`MemorySecretStore`]: `SecretStore` in a `Mutex<HashMap>` with a lock switch.
//! - [`FakeTransport`]: records every `Outbound`, lets tests inject `RawEvent`s.
//!
//! - [`FileSecretStore`]: plaintext JSON secrets for the CLI and standalone runs.
//! - [`FakeEngine`]: a media engine with no media, whose sessions connect
//!   to each other in the process (`messenger-calls`).
//! - [`FakeNode`] and [`FakeGroups`]: a call node with rooms and no
//!   network, and the groups a group call asks of (`messenger-calls`).
//! - [`local_relay`]: a relay of nostr-sdk listening in the process, on a port
//!   that was not taken meanwhile.
//! - [`test_relay`]: the same, or the relay `VEYDAN_TEST_RELAY_URL` names
//!   (and `VEYDAN_TEST_RELAY_KEY`), for a test that only needs a URL.
//! - [`open_dm`]: a gift wrap opened into the `DmInbound` ingress would
//!   make of it, for tests that pass wraps between parties.
//! - [`StalledPq`]: a source of post-quantum keys whose relays stay
//!   silent, for a service that must not wait for them.
//!
//! The `messenger-cli` binary (src/bin) drives `MessengerRuntime` headless.

pub mod fake_engine;
pub mod fake_node;
pub mod file_secrets;
pub mod relay;
pub use fake_engine::{FakeEngine, FakeHandle};
pub use fake_node::{FakeDevice, FakeGroups, FakeNode, FakeRegistry};
pub use file_secrets::FileSecretStore;
pub use relay::{external_relay_url, local_relay, local_relay_with, test_relay, TestRelay};

use async_trait::async_trait;
use messenger_core::inbound::Envelope as WireEnvelope;
use messenger_core::outbound::WireEvent;
use messenger_core::traits::RelayStatusSnapshot;
use messenger_core::{Ack, DmInbound, EventId, EventSource, MessengerError, Outbound, PubKey, RawEvent, RelayUrl, Result, SecretStore, Timestamp, Transport};
use nostr::key::Keys;
use nostr::prelude::Event;
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

/// In-memory `SecretStore`. `locked()` makes every access fail with
/// `SecretsLocked`, mirroring a host whose vault is closed;
/// [`Self::fail_next_get`] makes one read fail as the database of the
/// host's vault does when it is busy (`Storage`);
/// [`Self::spoil`] makes a value one no key of the vault decrypts
/// (`Crypto`, every read, until it is written again or [`Self::heal`]ed);
/// [`Self::fail_every_get`] makes every read fail with `Storage`;
/// [`Self::before_next_put`] runs something inside the next write, before
/// the value is stored — what else happens on the device meanwhile.
#[derive(Default)]
pub struct MemorySecretStore {
    unlocked: Mutex<bool>,
    map: Mutex<HashMap<String, Vec<u8>>>,
    /// Keys whose next read fails, once each.
    failing: Mutex<Vec<String>>,
    /// Keys whose value is there and does not decrypt.
    spoilt: Mutex<Vec<String>>,
    /// Every read fails with `Storage`.
    every_get_fails: Mutex<bool>,
    /// Runs inside the next write, before the value is stored.
    before_put: Mutex<Option<BeforePut>>,
}

type BeforePut = Box<dyn FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;

impl MemorySecretStore {
    pub fn unlocked() -> Self {
        Self { unlocked: Mutex::new(true), ..Self::default() }
    }

    pub fn locked() -> Self {
        Self::default()
    }

    pub fn set_unlocked(&self, on: bool) {
        *self.unlocked.lock().unwrap() = on;
    }

    /// The next read of `key` fails with `Storage`, as a read of the
    /// host's vault does when its database cannot answer
    /// (`HostSecretStore`: `veydan_lock::Error::Db`); the one after it
    /// reads again.
    pub fn fail_next_get(&self, key: &str) {
        self.failing.lock().unwrap().push(key.to_string());
    }

    /// The next write waits for `meanwhile` before it stores its value: a
    /// write of the host's vault takes its time, and other work of the
    /// device (a removal of the identity by the watcher of the lock) runs
    /// beside it.
    pub fn before_next_put<F>(&self, meanwhile: impl FnOnce() -> F + Send + 'static)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        *self.before_put.lock().unwrap() = Some(Box::new(move || Box::pin(meanwhile())));
    }

    /// The value under `key` is there and no longer decrypts, as an entry
    /// of the host's vault does whose ciphertext or key went bad
    /// (`HostSecretStore`: `veydan_lock::Error::DecryptFailed`, told as
    /// `Crypto`): every read fails so until the key is written again.
    pub fn spoil(&self, key: &str) {
        self.map.lock().unwrap().entry(key.to_string()).or_default();
        self.spoilt.lock().unwrap().push(key.to_string());
    }

    /// The spoilt value under `key` reads again, as it was, with no write
    /// of the messenger: what the host's vault does when it moves a value
    /// to its open key (`veydan_lock::Lock::open_replaced_keys`).
    pub fn heal(&self, key: &str) {
        self.spoilt.lock().unwrap().retain(|k| k != key);
    }

    /// While `on`, every read fails with `Storage`, as the database of the
    /// host's vault does when it cannot answer.
    pub fn fail_every_get(&self, on: bool) {
        *self.every_get_fails.lock().unwrap() = on;
    }

    fn guard(&self) -> Result<()> {
        if *self.unlocked.lock().unwrap() {
            Ok(())
        } else {
            Err(MessengerError::SecretsLocked)
        }
    }
}

#[async_trait]
impl SecretStore for MemorySecretStore {
    async fn get(&self, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        self.guard()?;
        if *self.every_get_fails.lock().unwrap() {
            return Err(MessengerError::Storage("database is locked".into()));
        }
        {
            let mut failing = self.failing.lock().unwrap();
            if let Some(at) = failing.iter().position(|k| k == key) {
                failing.remove(at);
                return Err(MessengerError::Storage("database is locked".into()));
            }
        }
        if self.spoilt.lock().unwrap().iter().any(|k| k == key) {
            return Err(MessengerError::Crypto("could not decrypt this entry".into()));
        }
        Ok(self.map.lock().unwrap().get(key).cloned().map(Zeroizing::new))
    }

    async fn put(&self, key: &str, value: &[u8]) -> Result<()> {
        self.guard()?;
        let meanwhile = self.before_put.lock().unwrap().take();
        if let Some(meanwhile) = meanwhile {
            meanwhile().await;
        }
        self.spoilt.lock().unwrap().retain(|k| k != key);
        self.map.lock().unwrap().insert(key.to_string(), value.to_vec());
        Ok(())
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.guard()?;
        self.spoilt.lock().unwrap().retain(|k| k != key);
        self.map.lock().unwrap().remove(key);
        Ok(())
    }

    async fn is_unlocked(&self) -> bool {
        *self.unlocked.lock().unwrap()
    }
}

/// The recipients a wrap is addressed to (its `p` tags), hex.
pub fn wrap_recipients(event: &WireEvent) -> Vec<PubKey> {
    let Ok(ev) = serde_json::from_value::<Event>(event.json.clone()) else { return vec![] };
    ev.tags.iter().filter(|t| t.kind() == "p").filter_map(|t| t.as_slice().get(1)).filter_map(|s| PubKey::parse(s)).collect()
}

/// Open a gift wrap with `keys` into what ingress would hand the DM
/// handlers. `None` when the wrap is not addressed to these keys.
pub fn open_dm(keys: &Keys, event: &WireEvent, via_sync: bool) -> Option<DmInbound> {
    open_dm_with(keys, None, event, via_sync)
}

/// [`open_dm`] on a device that holds the post-quantum secret `kem`: a
/// wrap under the hybrid seal opens too. By the opener ingress uses.
pub fn open_dm_with(keys: &Keys, kem: Option<&messenger_giftwrap::KemSecret>, event: &WireEvent, via_sync: bool) -> Option<DmInbound> {
    let ev: Event = serde_json::from_value(event.json.clone()).ok()?;
    let u = messenger_giftwrap::open(keys, kem, &ev).ok()?;
    let mut rumor = u.rumor.clone();
    rumor.ensure_id();
    let url = RelayUrl::parse("wss://r.example").unwrap();
    Some(DmInbound {
        envelope: WireEnvelope {
            wire_id: event.id.clone(),
            source: if via_sync { EventSource::Sync { url } } else { EventSource::Relay { url } },
            wire_created_at: Timestamp(ev.created_at.as_secs() as i64),
        },
        rumor_id: EventId::parse(&rumor.id?.to_hex())?,
        sender: PubKey::parse(&u.sender.to_hex())?,
        recipients: rumor
            .tags
            .iter()
            .filter(|t| t.kind() == "p")
            .filter_map(|t| t.as_slice().get(1))
            .filter_map(|s| PubKey::parse(s))
            .collect(),
        created_at: Timestamp(rumor.created_at.as_secs() as i64),
        content: rumor.content.clone(),
        reply_to: rumor.tags.iter().filter(|t| t.kind() == "e").filter_map(|t| t.as_slice().get(1)).filter_map(|s| EventId::parse(s)).next(),
        rumor_kind: rumor.kind.as_u16(),
        srv: rumor
            .tags
            .iter()
            .filter(|t| t.kind() == messenger_core::envelope::TAG_SERVER)
            .filter_map(|t| t.as_slice().get(1))
            .next()
            .cloned(),
        hybrid: u.hybrid,
    })
}

/// A source of post-quantum keys (`messenger_dm::PqDirectory`) of a
/// device that does not know the key record of its own account yet and
/// whose relays say nothing: whoever asks for that key and is ready to
/// wait (`Ask::Wait`) is kept until [`StalledPq::let_go`], and is then
/// told the account has none. It holds no key of anybody, and a question
/// that does not wait is answered at once.
#[derive(Default)]
pub struct StalledPq {
    waiting: std::sync::atomic::AtomicUsize,
    open: tokio::sync::Notify,
    let_go: std::sync::atomic::AtomicBool,
}

impl StalledPq {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    /// How many questions about the own key came ready to wait.
    pub fn waited(&self) -> usize {
        self.waiting.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The relays answered: everybody kept goes on, and nobody is kept
    /// from now on.
    pub fn let_go(&self) {
        self.let_go.store(true, std::sync::atomic::Ordering::SeqCst);
        self.open.notify_waiters();
    }
}

#[async_trait::async_trait]
impl messenger_dm::PqDirectory for StalledPq {
    async fn key_of(&self, me: &PubKey, whom: &PubKey, _server: Option<&str>, ask: messenger_dm::Ask) -> messenger_core::Result<Option<messenger_giftwrap::KemPublicKey>> {
        if whom != me || ask == messenger_dm::Ask::Held {
            return Ok(None);
        }
        self.waiting.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        loop {
            let opened = self.open.notified();
            if self.let_go.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(None);
            }
            opened.await;
        }
    }
}

/// Records outbound traffic and feeds inbound events on demand.
pub struct FakeTransport {
    sent: Mutex<Vec<Outbound>>,
    tx: mpsc::Sender<RawEvent>,
    rx: Mutex<Option<mpsc::Receiver<RawEvent>>>,
}

impl Default for FakeTransport {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel(256);
        Self { sent: Mutex::new(Vec::new()), tx, rx: Mutex::new(Some(rx)) }
    }
}

impl FakeTransport {
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything handlers asked the transport to do, in order.
    pub fn sent(&self) -> Vec<Outbound> {
        self.sent.lock().unwrap().clone()
    }

    /// Inject an event as if a relay delivered it.
    pub async fn inject(&self, event: RawEvent) {
        self.tx.send(event).await.expect("runtime dropped the inbound receiver");
    }
}

#[async_trait]
impl Transport for FakeTransport {
    async fn send(&self, out: Outbound) -> Result<Ack> {
        self.sent.lock().unwrap().push(out);
        Ok(Ack { accepted_by: vec![], rejected_by: vec![] })
    }

    fn events(&self) -> mpsc::Receiver<RawEvent> {
        self.rx.lock().unwrap().take().expect("events() may be called once")
    }

    async fn status(&self) -> RelayStatusSnapshot {
        RelayStatusSnapshot::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_core::{EventId, EventSource, PubKey, RelayUrl, Timestamp};

    #[tokio::test]
    async fn memory_secret_store_respects_lock() {
        let s = MemorySecretStore::locked();
        assert!(matches!(s.get("k").await, Err(MessengerError::SecretsLocked)));
        s.set_unlocked(true);
        s.put("k", b"v").await.unwrap();
        assert_eq!(s.get("k").await.unwrap().unwrap().as_slice(), b"v");
        s.delete("k").await.unwrap();
        assert!(s.get("k").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn fake_transport_records_and_delivers() {
        let t = FakeTransport::new();
        let mut rx = t.events();
        let hex = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
        t.inject(RawEvent {
            id: EventId::parse(hex).unwrap(),
            kind: 1,
            pubkey: PubKey::parse(hex).unwrap(),
            created_at: Timestamp(1),
            json: serde_json::Value::Null,
            source: EventSource::Relay { url: RelayUrl::parse("wss://x.example").unwrap() },
        })
        .await;
        assert_eq!(rx.recv().await.unwrap().kind, 1);

        let ack = t.send(Outbound::Unsubscribe { id: messenger_core::SubId("s".into()) }).await.unwrap();
        assert!(!ack.is_delivered());
        assert_eq!(t.sent().len(), 1);
    }
}
