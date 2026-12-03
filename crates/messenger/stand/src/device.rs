// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A device of a stand: a real `MessengerRuntime` in a folder of its own,
//! whose one relay is its proxy.
//!
//! Each device runs on a tokio runtime of its own, so that a kill
//! (`kill_and_restart`) takes the tasks the messenger started with it, as
//! the end of a process would: the session, the pool of relays, the outbox,
//! the beat of the host. What a probe calls through `rt()` runs on the
//! stand's runtime, and a task such a call spawns lives there: it is not
//! killed with the device (see the README, "Caveats").
//!
//! The host's part is done as the app does it: a beat every two seconds
//! (`net_beat`), which notices a relay that came back and pushes the
//! outbox. The rest of the app's watch (`net_watch`, the manifest) is for
//! the project's servers, which a device of the stand never uses.

use crate::probe::wait_until;
use crate::proxy::Proxy;
use messenger_core::traits::UiEvent;
use messenger_core::MessengerConfig;
use messenger_runtime::{MessageView, MessengerRuntime};
use messenger_store::Store;
use messenger_testkit::MemorySecretStore;
use nostr::key::Keys;
use nostr::nips::nip19::ToBech32;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;

/// The beat of the host, as `messenger-app` gives it.
const BEAT: Duration = Duration::from_secs(2);
/// How long a start may take to reach the relay.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a clean stop may take before the tasks are dropped.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Device {
    name: String,
    keys: Keys,
    dir: PathBuf,
    /// The vault of the device: the same one across restarts, so a restart
    /// is the same device; a new device of the same key gets a new one.
    secrets: Arc<MemorySecretStore>,
    proxy: Arc<Proxy>,
    tokio: Option<tokio::runtime::Runtime>,
    rt: Option<Arc<MessengerRuntime>>,
    ui_log: Arc<Mutex<Vec<UiEvent>>>,
    starts: u32,
}

impl Device {
    /// A new device in `dir` with the account `keys`, its relay `proxy`:
    /// the runtime is started, takes the proxy as its own relay (the
    /// project's servers are never chosen, so nothing leaves the loopback),
    /// takes the key in and is connected when this returns.
    pub(crate) async fn start(
        name: &str,
        keys: &Keys,
        dir: PathBuf,
        proxy: Arc<Proxy>,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("{name}: {} not made: {e}", dir.display()))?;
        let mut device = Self {
            name: name.to_string(),
            keys: keys.clone(),
            dir,
            secrets: Arc::new(MemorySecretStore::unlocked()),
            proxy,
            tokio: None,
            rt: None,
            ui_log: Arc::default(),
            starts: 0,
        };
        device.boot(true).await?;
        Ok(device)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }

    /// The account's key, hex: what another device writes to.
    pub fn pubkey_hex(&self) -> String {
        self.keys.public_key().to_hex()
    }

    pub fn proxy(&self) -> &Proxy {
        &self.proxy
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// How many times the runtime was started, the first time included.
    pub fn starts(&self) -> u32 {
        self.starts
    }

    /// The runtime. Panics between a kill and the start that follows it,
    /// which no probe sees: both happen inside one call.
    pub fn rt(&self) -> &MessengerRuntime {
        self.rt.as_deref().expect("the device is running")
    }

    pub fn store(&self) -> &Store {
        self.rt().store()
    }

    /// The events of the UI from now on.
    pub fn ui_events(&self) -> broadcast::Receiver<UiEvent> {
        self.rt().ui_events()
    }

    /// Every event of the UI since the device was made, across restarts.
    pub fn ui_log(&self) -> Vec<UiEvent> {
        self.ui_log.lock().unwrap().clone()
    }

    /// How many events of the UI named `name` came so far.
    pub fn ui_seen(&self, name: &str) -> usize {
        self.ui_log
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.name == name)
            .count()
    }

    /// The messages of the home chat with `peer` (hex), oldest first.
    pub async fn messages_with(&self, peer: &str) -> Vec<MessageView> {
        let chat = messenger_store::chats::dm_chat_id(peer, None);
        self.rt()
            .dm()
            .messages(&chat, None, 500)
            .await
            .unwrap_or_default()
    }

    /// The texts of the home chat with `peer`, oldest first.
    pub async fn texts_with(&self, peer: &str) -> Vec<String> {
        self.messages_with(peer)
            .await
            .into_iter()
            .filter(|m| m.content_type == "text")
            .filter_map(|m| m.text)
            .collect()
    }

    /// Polls `check` every 200 ms until it holds or `timeout` passed.
    pub async fn wait_until<F, Fut>(
        &self,
        what: &str,
        timeout: Duration,
        check: F,
    ) -> Result<(), String>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        wait_until(&format!("{}: {what}", self.name), timeout, check).await
    }

    /// Until the session runs and the relay is connected.
    pub async fn wait_connected(&self, timeout: Duration) -> Result<(), String> {
        self.wait_until("connected", timeout, || async {
            self.rt()
                .status()
                .await
                .is_ok_and(|s| s.session_active && s.relays_connected > 0)
        })
        .await
    }

    /// A clean stop and a start again on the same folder and vault: the
    /// app closed and opened.
    pub async fn restart(&mut self) -> Result<(), String> {
        self.stop().await;
        self.boot(false).await
    }

    /// The runtime is dropped without its shutdown, its tasks with it, and
    /// started again on the same folder and vault: the process killed and
    /// opened. A task a probe's call spawned on the stand's runtime may
    /// outlive it.
    pub async fn kill_and_restart(&mut self) -> Result<(), String> {
        self.kill().await;
        self.boot(false).await
    }

    /// The runtime shut down cleanly; the device is not running afterwards.
    pub async fn stop(&mut self) {
        if let (Some(rt), Some(tokio)) = (self.rt.clone(), self.tokio.as_ref()) {
            let done = tokio.handle().spawn(async move { rt.shutdown().await });
            if tokio::time::timeout(STOP_TIMEOUT, done).await.is_err() {
                eprintln!(
                    "stand {}: the shutdown took longer than {STOP_TIMEOUT:?}",
                    self.name
                );
            }
        }
        self.kill().await;
    }

    /// The tasks of the device dropped, then the runtime.
    async fn kill(&mut self) {
        let rt = self.rt.take();
        if let Some(tokio) = self.tokio.take() {
            // Dropping a runtime blocks: not on a thread of another one.
            let _ = tokio::task::spawn_blocking(move || tokio.shutdown_timeout(STOP_TIMEOUT)).await;
        }
        drop(rt);
    }

    /// Starts the runtime on a tokio runtime of its own; on the first start
    /// also gives it its relay and its key.
    async fn boot(&mut self, first: bool) -> Result<(), String> {
        let tokio = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name(format!("stand-{}", self.name))
            .build()
            .map_err(|e| format!("{}: no tokio runtime: {e}", self.name))?;
        let handle = tokio.handle().clone();
        self.tokio = Some(tokio);
        let config = MessengerConfig::new(self.dir.join("messenger")).without_resume();
        let secrets = self.secrets.clone();
        let url = self.proxy.url().to_string();
        let nsec = self
            .keys
            .secret_key()
            .to_bech32()
            .map_err(|e| e.to_string())?;
        let name = self.name.clone();
        let started = handle.spawn(async move {
            let rt = MessengerRuntime::start(config, secrets)
                .await
                .map_err(|e| format!("{name}: start: {e}"))?;
            if first {
                rt.relays()
                    .add_user(&url, None)
                    .await
                    .map_err(|e| format!("{name}: relay: {e}"))?;
                rt.servers_use_own()
                    .await
                    .map_err(|e| format!("{name}: own servers: {e}"))?;
                rt.identity()
                    .import_nsec(&nsec)
                    .await
                    .map_err(|e| format!("{name}: key: {e}"))?;
                if !rt
                    .refresh_signer()
                    .await
                    .map_err(|e| format!("{name}: signer: {e}"))?
                {
                    return Err(format!("{name}: no session after the key"));
                }
            }
            Ok::<_, String>(Arc::new(rt))
        });
        let rt = started
            .await
            .map_err(|e| format!("{}: start panicked: {e}", self.name))??;
        // The host's beat and a log of the UI, on the device's runtime: a
        // kill ends them with it.
        handle.spawn({
            let rt = rt.clone();
            async move {
                loop {
                    rt.net_beat(BEAT).await;
                    tokio::time::sleep(BEAT).await;
                }
            }
        });
        handle.spawn({
            let (mut rx, log) = (rt.ui_events(), self.ui_log.clone());
            async move {
                loop {
                    match rx.recv().await {
                        Ok(event) => log.lock().unwrap().push(event),
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    }
                }
            }
        });
        self.rt = Some(rt);
        self.starts += 1;
        self.wait_connected(CONNECT_TIMEOUT).await
    }
}

impl Drop for Device {
    /// A device the probe let go is killed: its tasks stop at once.
    fn drop(&mut self) {
        if let Some(tokio) = self.tokio.take() {
            tokio.shutdown_background();
        }
    }
}
