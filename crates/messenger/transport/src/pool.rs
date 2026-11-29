// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! `RelayPool`: `core::Transport` over `nostr_sdk::Client`.
//!
//! The pool owns the relay connections, forwards every event it sees as a
//! `RawEvent`, and executes `Outbound` requests. It does not interpret
//! events. Silent mode drops all connections and refuses every send.
//!
//! Every relay belongs to a server (`RelayConfig::server_id`, none for the
//! home set), and every request goes by its scope (internal/messenger-wire.md,
//! «Серверы»): `Scope::Own` reaches the relays of the home set,
//! `Scope::Server` exactly the relays of that server. A group's scope is
//! resolved to its server's by the runtime before it gets here; one that
//! was not means the home set, as every scope did before servers. So a
//! private server hears only what names it.
//!
//! A channel of a community (`Scope::Channel`) is on the relays its journal
//! names, which the module of the channels knows and the messenger does
//! not: that module registers [`ChannelRoutes`], and a channel's scope is
//! then the relays of the pool among them, of any server; the events of its
//! subscriptions (ids `channel:…`) and of its catch-up go to the module, not
//! to the stream the ingress reads.

use async_trait::async_trait;
use futures_util::StreamExt;
use messenger_core::traits::{RelayState, RelayStatus, RelayStatusSnapshot};
use messenger_core::{
    Ack, EventId, EventSource, MessengerError, Outbound, PubKey, RawEvent, RelayUrl, Result, Scope, Timestamp,
    Transport,
};
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

/// The prefix of the subscription ids of the channels of a community.
pub const CHANNEL_SUB_PREFIX: &str = "channel:";

/// The relays of a channel by its id.
pub type ChannelRelays = Arc<dyn Fn(&str) -> Vec<RelayUrl> + Send + Sync>;

/// Where the requests and the events of the channels go
/// (internal/communities-stage1.md §6).
#[derive(Clone)]
pub struct ChannelRoutes {
    /// The relays of a channel, as its journal names them: the relays of
    /// the pool among them are its scope. None reaches no relay.
    pub relays: ChannelRelays,
    /// The events of the subscriptions `channel:…` and of the catch-up and
    /// the pages of a channel's scope. Unbounded: the pool's one loop of
    /// notifications carries the messenger's events too, and the module's
    /// catch-up waits for the pool while the module drains this queue, so
    /// a bounded queue that filled would stall both for good.
    pub events: mpsc::UnboundedSender<RawEvent>,
}

/// One for the process: the host makes the pool anew whenever its signer
/// changes, and the module of the channels, another module of the app,
/// cannot see that. A process holds one messenger.
static CHANNEL_ROUTES: RwLock<Option<ChannelRoutes>> = RwLock::new(None);

/// Puts the routes of the channels in place, or takes them away (`None`:
/// a channel's scope is the home set again, its events go to the stream).
pub fn route_channels(routes: Option<ChannelRoutes>) {
    *CHANNEL_ROUTES.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = routes;
}

fn channel_routes() -> Option<ChannelRoutes> {
    CHANNEL_ROUTES.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

/// Where the events of a subscription go: the channels' own, when routed.
fn channel_sink_of_sub(sub_id: &str) -> Option<mpsc::UnboundedSender<RawEvent>> {
    if sub_id.starts_with(CHANNEL_SUB_PREFIX) {
        channel_routes().map(|r| r.events)
    } else {
        None
    }
}

/// Where what a request brings goes: the ingress's stream, or the
/// channels' own queue, which never makes the pool wait.
enum Sink {
    Stream(mpsc::Sender<RawEvent>),
    Channels(mpsc::UnboundedSender<RawEvent>),
}

impl Sink {
    /// Whether it was taken.
    async fn send(&self, raw: RawEvent) -> bool {
        match self {
            Sink::Stream(tx) => tx.send(raw).await.is_ok(),
            Sink::Channels(tx) => tx.send(raw).is_ok(),
        }
    }
}

/// The words a relay starts a refusal of this device with
/// (internal/messenger-wire.md, «Режимы доступа сервера»): not a member, or
/// not signed in. `rate-limited:` is no refusal: the device is let in,
/// only slower.
pub const DENIAL_PREFIXES: [&str; 2] = ["restricted:", "auth-required:"];

/// Whether what a relay said (`CLOSED`, `OK false`) refuses this device.
pub fn is_denial(message: &str) -> bool {
    let m = message.trim_start();
    DENIAL_PREFIXES.iter().any(|p| m.starts_with(p))
}

/// How many signals of access wait for a slow reader before the oldest go.
const ACCESS_SIGNALS: usize = 64;

/// What a relay of a private server said of this device's access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccessVerdict {
    /// A `CLOSED` or an `OK false` that refuses it (`is_denial`): the
    /// relay's words.
    Denied(String),
    /// An `OK true`: the relay took an event of mine.
    Written,
    /// An `EOSE`: the relay answered a request of mine.
    Read,
}

/// The access verdict of relay `relay_url` of private server `server_id`.
/// Told when it changes, not for every message: one refusal again, or
/// every `OK true` of a relay that took the last one too, is not told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayAccess {
    pub relay_url: RelayUrl,
    pub server_id: String,
    pub verdict: AccessVerdict,
}

/// What the forwarder told last of each relay, so that it tells changes.
#[derive(Default)]
struct AccessTold {
    last: HashMap<String, AccessVerdict>,
}

impl AccessTold {
    /// Whether `verdict` of `relay` is news: another refusal, a write after
    /// anything else, a read after a refusal or nothing.
    fn news(&self, relay: &str, verdict: &AccessVerdict) -> bool {
        match (self.last.get(relay), verdict) {
            (Some(last), v) if last == v => false,
            (Some(AccessVerdict::Written), AccessVerdict::Read) => false,
            _ => true,
        }
    }
}

/// One relay to keep in the pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayConfig {
    pub url: RelayUrl,
    pub read: bool,
    pub write: bool,
    /// Static gate key sent as `?key=` on the connect URL. Never logged.
    pub api_key: Option<String>,
    /// The server the relay belongs to; `None` is the home set.
    pub server_id: Option<String>,
}

/// The server a scope names: `None` for the home set. A group or channel
/// scope that reaches the pool unresolved goes to the home set.
fn server_of(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::Server { id } => Some(id.as_str()),
        Scope::Own | Scope::Group { .. } | Scope::Channel { .. } => None,
    }
}

/// What a request that found no relay of its scope says.
fn none_connected(scope: &Scope) -> MessengerError {
    match server_of(scope) {
        None => MessengerError::Transport("no relay connected".into()),
        Some(_) => MessengerError::Transport("no relay of this server connected".into()),
    }
}

/// One relay of the pool as a scope sees it.
struct Member {
    /// How the pool addresses it: the connect url, with its key.
    address: nostr_sdk::prelude::RelayUrl,
    relay: Relay,
    write: bool,
}

impl Member {
    fn connected(&self) -> bool {
        self.relay.status() == nostr_sdk::relay::RelayStatus::Connected
    }
}

impl RelayConfig {
    /// The URL handed to the WebSocket layer: base url plus the key query.
    pub fn connect_url(&self) -> String {
        match &self.api_key {
            Some(k) if !k.is_empty() => format!("{}/?key={}", self.url.as_str(), k),
            _ => self.url.as_str().to_string(),
        }
    }
}

pub struct RelayPool {
    client: Client,
    silent: AtomicBool,
    tx: mpsc::Sender<RawEvent>,
    rx: Mutex<Option<mpsc::Receiver<RawEvent>>>,
    /// Configured relays, each with its server; nostr-sdk keeps the live
    /// set. What a scope reaches is read from here (`members`).
    configured: Arc<Mutex<Vec<RelayConfig>>>,
    /// What the relays of private servers say of this device's access
    /// (`access_signals`).
    access: broadcast::Sender<RelayAccess>,
    /// The websockets open now, whichever way they went.
    sockets: Arc<crate::ws::Sockets>,
}

/// How long a relay that dropped waits before it is tried again. Fixed:
/// `nostr-sdk` would stretch it from failures counted over the whole life
/// of the pool, and a night of a sleeping phone holds every reconnect back a
/// minute for good.
const RETRY_INTERVAL: Duration = Duration::from_secs(3);

impl RelayPool {
    /// `signer` enables NIP-42 authentication and is required for relays
    /// that demand it. Without a signer the pool is read-only for such relays.
    pub fn new(signer: Option<Keys>) -> Self {
        crate::ensure_crypto_provider();
        // Every relay is connected by the transport that asks which way the
        // relay is reached: directly, or through a bridge.
        let transport = crate::ws::BridgedTransport::default();
        let sockets = transport.sockets();
        let builder = Client::builder().websocket_transport(transport);
        let client = match signer {
            Some(keys) => builder.authenticator(SignerAuthenticator::new(keys)).build(),
            None => builder.build(),
        };
        let (tx, rx) = mpsc::channel(1024);
        let pool = Self {
            client,
            silent: AtomicBool::new(false),
            tx,
            rx: Mutex::new(Some(rx)),
            configured: Arc::default(),
            access: broadcast::channel(ACCESS_SIGNALS).0,
            sockets,
        };
        pool.spawn_forwarder();
        pool
    }

    /// Every event a relay sends, each copy of each relay, goes to the
    /// stream: `nostr-sdk` tells an event once per client
    /// (`ClientNotification::Event`, its tracker of ids), so a copy that
    /// comes by a second relay, or again after the ingress forgot it, would
    /// never reach the ingress — the copy of a group's own server after
    /// one by a wrong relay was dropped, the history of a private server
    /// put in again. The ingress dedups (`msg_events_raw`).
    ///
    /// What a relay of a private server says of this device's access (a
    /// `CLOSED` or an `OK false` that refuses it, an `OK true`, an `EOSE`)
    /// goes to `access_signals`, when it changed: only relays of private
    /// servers, only these messages, so the home set costs nothing.
    fn spawn_forwarder(&self) {
        let mut stream = self.client.notifications();
        let tx = self.tx.clone();
        let configured = self.configured.clone();
        let access = self.access.clone();
        tokio::spawn(async move {
            let mut told = AccessTold::default();
            while let Some(n) = stream.next().await {
                match n {
                    ClientNotification::Message { relay_url, message } => {
                        let verdict = match &*message {
                            RelayMessage::Ok { status: true, .. } => Some(AccessVerdict::Written),
                            RelayMessage::Ok { status: false, message, .. } | RelayMessage::Closed { message, .. }
                                if is_denial(message) =>
                            {
                                Some(AccessVerdict::Denied(message.to_string()))
                            }
                            RelayMessage::EndOfStoredEvents(_) => Some(AccessVerdict::Read),
                            _ => None,
                        };
                        if let Some(verdict) = verdict {
                            let url = to_core_url(&relay_url);
                            let server = configured
                                .lock()
                                .unwrap()
                                .iter()
                                .find(|c| c.url == url)
                                .and_then(|c| c.server_id.clone());
                            if let Some(server_id) = server {
                                if told.news(url.as_str(), &verdict) {
                                    let key = url.as_str().to_string();
                                    let signal = RelayAccess { relay_url: url, server_id, verdict: verdict.clone() };
                                    // Nobody listens (no session): the
                                    // change is told to the next one.
                                    if access.send(signal).is_ok() {
                                        told.last.insert(key, verdict);
                                    }
                                }
                            }
                            continue;
                        }
                        let RelayMessage::Event { event, subscription_id } = *message else { continue };
                        let Some(raw) = to_raw(&event, EventSource::Relay { url: to_core_url(&relay_url) }) else {
                            continue;
                        };
                        if let Some(channels) = channel_sink_of_sub(subscription_id.as_str()) {
                            // A module that stopped listening loses its own
                            // events; the messenger's go on. Never awaited:
                            // this loop is the messenger's too.
                            let _ = channels.send(raw);
                            continue;
                        }
                        if tx.send(raw).await.is_err() {
                            break;
                        }
                    }
                    ClientNotification::Shutdown => break,
                    _ => {}
                }
            }
        });
    }

    /// Replace the relay set. Existing connections to relays that stay are
    /// kept; removed ones are dropped; new ones are added and connected
    /// unless silent mode is on.
    pub async fn set_relays(&self, relays: Vec<RelayConfig>) -> Result<()> {
        let wanted: HashSet<String> = relays.iter().map(|r| r.url.as_str().to_string()).collect();
        let current = self.client.relays().await;
        for (url, _) in current {
            if !wanted.contains(to_core_url(&url).as_str()) {
                let _ = self.client.remove_relay(url.clone()).await;
            }
        }
        for r in &relays {
            self.client
                .add_relay(r.connect_url())
                .retry_interval(RETRY_INTERVAL)
                .adjust_retry_interval(false)
                .await
                .map_err(|e| MessengerError::Transport(e.to_string()))?;
        }
        *self.configured.lock().unwrap() = relays;
        if !self.is_silent() {
            self.client.connect().await;
        }
        Ok(())
    }

    pub fn configured(&self) -> Vec<RelayConfig> {
        self.configured.lock().unwrap().clone()
    }

    /// The relays of the pool that `scope` reaches, connected or not: those
    /// configured for its server, by the address the pool knows them under.
    /// A relay the pool holds for a moment only (a peer's inbox relay,
    /// `publish_to_inbox`) belongs to no scope.
    async fn members(&self, scope: &Scope) -> Vec<Member> {
        let wanted: HashMap<String, bool> = match (scope, channel_routes()) {
            (Scope::Channel { id }, Some(routes)) => {
                let of_channel: HashSet<String> = (routes.relays)(id).iter().map(|u| u.as_str().to_string()).collect();
                self.configured()
                    .into_iter()
                    .filter(|c| of_channel.contains(c.url.as_str()))
                    .map(|c| (c.url.as_str().to_string(), c.write))
                    .collect()
            }
            _ => {
                let server = server_of(scope);
                self.configured()
                    .into_iter()
                    .filter(|c| c.server_id.as_deref() == server)
                    .map(|c| (c.url.as_str().to_string(), c.write))
                    .collect()
            }
        };
        self.client
            .relays()
            .await
            .into_iter()
            .filter_map(|(address, relay)| {
                let write = *wanted.get(to_core_url(&address).as_str())?;
                Some(Member { address, relay, write })
            })
            .collect()
    }

    /// Where what a request of `scope` brings goes: the channels' own
    /// events for a channel's scope when they are routed, else the stream.
    fn sink_of(&self, scope: &Scope) -> Sink {
        match (scope, channel_routes()) {
            (Scope::Channel { .. }, Some(routes)) => Sink::Channels(routes.events),
            _ => Sink::Stream(self.tx.clone()),
        }
    }

    /// How many relays of `scope` are connected right now.
    pub async fn connected_in(&self, scope: &Scope) -> usize {
        self.members(scope).await.iter().filter(|m| m.connected()).count()
    }

    pub async fn connect(&self) {
        if !self.is_silent() {
            self.client.connect().await;
        }
    }

    pub async fn disconnect(&self) {
        self.client.disconnect().await;
    }

    /// Asks every relay connection for a sign of life and closes the ones
    /// that give none within `patience`; `nostr-sdk` connects them anew.
    /// Called when the device wakes: a socket that slept may look open and
    /// carry nothing, and the pings of `nostr-sdk` notice it only after two
    /// rounds of 55 seconds. Returns how many were closed.
    pub async fn revive(&self, patience: Duration) -> usize {
        self.sockets.probe(patience).await
    }

    /// An event that came another way (a push), handed to whoever reads
    /// `events()` as if a relay had sent it: the same dedup, checks and
    /// handlers. Also in silent mode, since nothing goes out.
    pub async fn inject(&self, raw: RawEvent) -> Result<()> {
        self.tx.send(raw).await.map_err(|_| MessengerError::Transport("nobody reads the events".into()))
    }

    /// Closes every relay connection; `nostr-sdk` makes each anew, the way
    /// the rule of the bridges says now. Unlike `disconnect` and `connect`
    /// one after the other, this does not race the connection task of
    /// `nostr-sdk`, which a terminate it has not yet seen leaves stuck.
    pub fn reopen(&self) {
        self.sockets.close_all();
    }

    /// What the relays of private servers say of this device's access, as
    /// it changes (`RelayAccess`). Each call is a reader of its own.
    pub fn access_signals(&self) -> broadcast::Receiver<RelayAccess> {
        self.access.subscribe()
    }

    /// Closes the connections to the relays of private server `server_id`:
    /// `nostr-sdk` makes them anew and signs in again, so a connection
    /// signed in before this device was made a member there (a join)
    /// becomes a member's. The subscriptions it still holds are sent again
    /// on the new one. How many were closed.
    pub fn reopen_server(&self, server_id: &str) -> usize {
        self.configured()
            .iter()
            .filter(|c| c.server_id.as_deref() == Some(server_id))
            .map(|c| self.sockets.close_of(c.url.as_str()))
            .sum()
    }

    pub fn is_silent(&self) -> bool {
        self.silent.load(Ordering::Relaxed)
    }

    /// Silent mode: no connections, no sends. Turning it off reconnects.
    pub async fn set_silent(&self, on: bool) {
        self.silent.store(on, Ordering::Relaxed);
        if on {
            self.client.disconnect().await;
        } else {
            self.client.connect().await;
        }
    }

    pub async fn shutdown(&self) {
        self.client.shutdown().await;
    }

    fn guard_send(&self) -> Result<()> {
        if self.is_silent() {
            return Err(MessengerError::Transport("silent mode".into()));
        }
        Ok(())
    }

    fn parse_event(json: &serde_json::Value) -> Result<Event> {
        let event: Event = serde_json::from_value(json.clone())
            .map_err(|e| MessengerError::Invalid(format!("wire event: {e}")))?;
        event
            .verify()
            .map_err(|_| MessengerError::Invalid("wire event has an invalid signature".into()))?;
        Ok(event)
    }

    fn parse_filter(f: &messenger_core::outbound::Filter) -> Result<Filter> {
        serde_json::from_value(f.0.clone()).map_err(|e| MessengerError::Invalid(format!("filter: {e}")))
    }
}


/// How long a relay may take to answer the first Negentropy message
/// before we fall back to a plain REQ.
const NEGENTROPY_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
/// How long a plain-REQ history fetch may take per call.
const HISTORY_FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// How long to wait for a peer's inbox relay that is not in the pool.
const EPHEMERAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
/// At most this many foreign inbox relays are tried per message.
const MAX_EPHEMERAL_RELAYS: usize = 3;

impl RelayPool {
    /// History catch-up. Per connected relay of `scope`: Negentropy against
    /// `local`; when the relay does not speak NIP-77 (or the attempt
    /// fails), a plain REQ with the same filter. Everything found is pushed
    /// onto the event stream with `EventSource::Sync`. Returns the relays
    /// that answered: Negentropy carried through, or the REQ answered as
    /// `ask` judges it (events, EOSE or a clean CLOSED; not a timeout, not a
    /// link dropped under it).
    async fn reconcile(&self, scope: &Scope, filter: Filter, local: Vec<messenger_core::SyncItem>) -> Result<Vec<RelayUrl>> {
        let items: Vec<(nostr_sdk::prelude::EventId, nostr_sdk::prelude::Timestamp)> = local
            .iter()
            .filter_map(|i| {
                Some((
                    nostr_sdk::prelude::EventId::from_hex(i.id.as_hex()).ok()?,
                    nostr_sdk::prelude::Timestamp::from(i.created_at.secs().max(0) as u64),
                ))
            })
            .collect();
        let known: HashSet<String> = local.iter().map(|i| i.id.as_hex().to_string()).collect();
        let opts = SyncOptions::default()
            .direction(SyncDirection::Down)
            .initial_timeout(NEGENTROPY_PROBE_TIMEOUT);
        let mut answered = Vec::new();
        let mut any_relay = false;
        let sink = self.sink_of(scope);
        // Negentropy names what is missing and leaves the events to the
        // stream of the client, which the ingress reads: a channel's are
        // fetched instead, so they reach the channel's own stream.
        let routed = matches!(scope, Scope::Channel { .. }) && channel_routes().is_some();
        for Member { address: url, relay, .. } in self.members(scope).await {
            if relay.status() != nostr_sdk::relay::RelayStatus::Connected {
                continue;
            }
            any_relay = true;
            let source = EventSource::Sync { url: to_core_url(&url) };
            let fetch = || ask(&relay, filter.clone(), HISTORY_FETCH_TIMEOUT);
            let events: Vec<Event> = if routed {
                let Some(events) = fetch().await else { continue };
                events
            } else {
                match relay.sync(filter.clone()).items(items.clone()).opts(opts.clone()).await {
                    Ok(summary) => {
                        let mut found = Vec::with_capacity(summary.received.len());
                        for id in &summary.received {
                            if let Ok(Some(ev)) = self.client.database().event_by_id(id).await {
                                found.push(ev);
                            }
                        }
                        found
                    }
                    Err(_) => {
                        let Some(events) = fetch().await else { continue };
                        events
                    }
                }
            };
            answered.push(to_core_url(&url));
            for ev in events {
                if known.contains(&ev.id.to_hex()) {
                    continue;
                }
                if let Some(raw) = to_raw(&ev, source.clone()) {
                    sink.send(raw).await;
                }
            }
        }
        if !any_relay {
            return Err(none_connected(scope));
        }
        Ok(answered)
    }

    /// Connect urls of the relays of `scope` that are connected and accept
    /// writes.
    async fn connected_write_targets(&self, scope: &Scope) -> Result<Vec<String>> {
        let targets: Vec<String> = self
            .members(scope)
            .await
            .into_iter()
            .filter(|m| m.connected() && m.write)
            .map(|m| m.address.to_string())
            .collect();
        if targets.is_empty() {
            return Err(none_connected(scope));
        }
        Ok(targets)
    }

    /// Deliver to a peer: their inbox relays when we know them (relays of
    /// ours are used directly, foreign ones through a short-lived
    /// connection), otherwise every write relay of the home set.
    async fn publish_to_inbox(&self, ev: &Event, hints: &[RelayUrl]) -> Result<Ack> {
        // Pool relays by their core url: how to address them, and whether
        // they are connected right now.
        let pool: std::collections::HashMap<String, (String, bool)> = self
            .client
            .relays()
            .await
            .iter()
            .map(|(url, relay)| {
                let connected = relay.status() == nostr_sdk::relay::RelayStatus::Connected;
                (to_core_url(url).as_str().to_string(), (url.to_string(), connected))
            })
            .collect();
        let mut targets: Vec<String> = Vec::new();
        let mut ephemeral: Vec<String> = Vec::new();
        for h in hints {
            match pool.get(h.as_str()) {
                // Relays that are not connected right now are left out:
                // waiting for them would hold the message back for their
                // whole timeout. The outbox retries when nothing accepted.
                Some((address, true)) => targets.push(address.clone()),
                Some(_) => {}
                None if ephemeral.len() < MAX_EPHEMERAL_RELAYS => ephemeral.push(h.as_str().to_string()),
                None => {}
            }
        }
        for url in &ephemeral {
            if self.client.add_relay(url.as_str()).await.is_ok()
                && self.client.try_connect_relay(url.as_str(), EPHEMERAL_CONNECT_TIMEOUT).await.is_ok()
            {
                targets.push(url.clone());
            }
        }
        if targets.is_empty() {
            targets = self.connected_write_targets(&Scope::Own).await.unwrap_or_default();
        }
        if targets.is_empty() {
            for url in &ephemeral {
                let _ = self.client.remove_relay(url.as_str()).await;
            }
            return Err(MessengerError::Transport("no relay connected".into()));
        }
        // Not into the client's store either (see `send`): a wrap to me (a
        // note to self) must come back to ingress.
        let res = self.client.send_event(ev).to(targets).save_into_database(false).await;
        for url in &ephemeral {
            let _ = self.client.remove_relay(url.as_str()).await;
        }
        let res = res.map_err(|e| MessengerError::Transport(e.to_string()))?;
        Ok(ack_from(&res))
    }
}

impl RelayPool {
    /// How many relays of the pool are connected right now.
    pub async fn connected(&self) -> usize {
        self.client
            .relays()
            .await
            .values()
            .filter(|relay| relay.status() == nostr_sdk::relay::RelayStatus::Connected)
            .count()
    }

    /// One REQ to the relays of `scope`, answered until each says EOSE or
    /// `patience` runs out: the events found, each checked, as JSON. For a
    /// lookup that wants its answer here and not on the event stream (the
    /// code of a device link, messenger-wire.md §3).
    pub async fn fetch(
        &self,
        filter: &messenger_core::outbound::Filter,
        scope: &Scope,
        patience: Duration,
    ) -> Result<Vec<serde_json::Value>> {
        self.guard_send()?;
        let f = Self::parse_filter(filter)?;
        let members = self.members(scope).await;
        if !members.iter().any(Member::connected) {
            return Err(none_connected(scope));
        }
        let targets: Vec<(nostr_sdk::prelude::RelayUrl, Vec<Filter>)> =
            members.into_iter().map(|m| (m.address, vec![f.clone()])).collect();
        let events = self
            .client
            .fetch_events(ReqTarget::manual(targets))
            .timeout(patience)
            .await
            .map_err(|e| MessengerError::Transport(e.to_string()))?;
        Ok(events
            .iter()
            .filter(|ev| ev.verify().is_ok())
            .filter_map(|ev| serde_json::to_value(ev).ok())
            .collect())
    }
}

/// What one relay answered to a page of the past (`RelayPool::fetch_page`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayPage {
    pub relay: RelayUrl,
    /// The ids of the events it sent, checked, each once.
    pub ids: Vec<String>,
    /// The oldest `created_at` among them; `None` when it sent nothing.
    pub oldest: Option<i64>,
}

impl RelayPool {
    /// One page of the past: a plain REQ with `filter` (its `until` and
    /// `limit` are what make the page, so no Negentropy) to every connected
    /// relay of `scope`, each answered until EOSE or `patience`. Every
    /// event found goes onto the event stream as history
    /// (`EventSource::Sync` with the relay it came by), exactly as the
    /// catch-up's do, so the ingress takes it the same way. Per relay: what
    /// it sent. A relay that did not answer (`ask`) is left out; none
    /// answering is an error, never an empty page.
    pub async fn fetch_page(
        &self,
        filter: &messenger_core::outbound::Filter,
        scope: &Scope,
        patience: Duration,
    ) -> Result<Vec<RelayPage>> {
        self.guard_send()?;
        let f = Self::parse_filter(filter)?;
        let members: Vec<Member> = self.members(scope).await.into_iter().filter(Member::connected).collect();
        if members.is_empty() {
            return Err(none_connected(scope));
        }
        let asks = members.iter().map(|m| {
            let f = f.clone();
            async move { (to_core_url(&m.address), ask(&m.relay, f, patience).await) }
        });
        let mut pages = Vec::new();
        let mut forwarded: HashSet<String> = HashSet::new();
        let sink = self.sink_of(scope);
        for (url, answer) in futures_util::future::join_all(asks).await {
            let Some(events) = answer else { continue };
            let source = EventSource::Sync { url: url.clone() };
            let mut page = RelayPage { relay: url, ids: Vec::new(), oldest: None };
            for ev in events.into_iter().filter(|ev| ev.verify().is_ok()) {
                let id = ev.id.to_hex();
                let at = ev.created_at.as_secs() as i64;
                page.oldest = Some(page.oldest.map_or(at, |o| o.min(at)));
                // The copy of a second relay adds nothing the ingress has
                // not been given already.
                if forwarded.insert(id.clone()) {
                    if let Some(raw) = to_raw(&ev, source.clone()) {
                        let _ = sink.send(raw).await;
                    }
                }
                page.ids.push(id);
            }
            pages.push(page);
        }
        if pages.is_empty() {
            return Err(MessengerError::Transport("no relay answered".into()));
        }
        Ok(pages)
    }
}

/// A plain REQ with `filter` to one relay until EOSE or `patience`: the
/// events it sent, or `None` when it did not answer. nostr-sdk ends the REQ
/// as quietly at EOSE as when `patience` runs out or the link drops under
/// it, so an empty answer counts only when the relay said it was done: EOSE,
/// or a CLOSED with no error (a relay that refused, timed out or went away
/// said nothing of its past). A relay that sends more than `ASK_LIMIT`
/// events, whatever the filter's limit, is asked no further and counts as
/// no answer, as `fetch_events` it stood for did: the client's memory is not
/// the relay's to fill.
async fn ask(relay: &Relay, filter: Filter, patience: Duration) -> Option<Vec<Event>> {
    ask_at_most(relay, filter, patience, ASK_LIMIT).await
}

/// The most events one `ask` holds: nostr-sdk's own for `fetch_events`.
const ASK_LIMIT: usize = 10_000;

async fn ask_at_most(relay: &Relay, filter: Filter, patience: Duration, limit: usize) -> Option<Vec<Event>> {
    use futures_util::FutureExt;
    let id = SubscriptionId::generate();
    // Taken before the REQ goes, so its answer cannot pass unseen.
    let mut notes = relay.notifications();
    let done = async {
        while let Some(note) = notes.next().await {
            match note {
                RelayNotification::Message { message } => match *message {
                    RelayMessage::EndOfStoredEvents(sub) if sub.as_ref() == &id => return true,
                    RelayMessage::Closed { subscription_id, message } if subscription_id.as_ref() == &id => {
                        return MachineReadablePrefix::parse(&message).is_none();
                    }
                    _ => {}
                },
                RelayNotification::RelayStatus { status } if !status.is_connected() => return false,
                _ => {}
            }
        }
        false
    };
    let fetch = async {
        let mut stream = relay.stream_events(filter).with_id(id.clone()).timeout(patience).await.ok()?;
        let mut events = std::collections::BTreeSet::new();
        while let Some(ev) = stream.next().await {
            let ev = ev.ok()?;
            // Dropped here, the stream closes the REQ.
            if events.len() >= limit && !events.contains(&ev) {
                return None;
            }
            events.insert(ev);
        }
        Some(events)
    };
    futures_util::pin_mut!(done, fetch);
    let mut said = None;
    let events = loop {
        tokio::select! {
            ended = &mut done, if said.is_none() => said = Some(ended),
            events = &mut fetch => break events?,
        }
    };
    // The EOSE that ended the stream is already among the notifications.
    let said = said.or_else(|| done.now_or_never()).unwrap_or(false);
    (!events.is_empty() || said).then(|| events.into_iter().collect())
}

/// Core relay identity is the base url: the `?key=` query used for gated
/// relays is stripped so keys never travel into status, events or logs.
fn to_core_url(u: &nostr::types::url::RelayUrl) -> RelayUrl {
    let s = u.as_str_without_trailing_slash();
    let base = s.split('?').next().unwrap_or(s);
    RelayUrl::parse(base)
        .unwrap_or_else(|| RelayUrl::parse("wss://invalid.invalid").expect("static url"))
}

fn to_raw(event: &Event, source: EventSource) -> Option<RawEvent> {
    Some(RawEvent {
        id: EventId::parse(&event.id.to_hex())?,
        kind: event.kind.as_u16(),
        pubkey: PubKey::parse(&event.pubkey.to_hex())?,
        created_at: Timestamp(event.created_at.as_secs() as i64),
        json: serde_json::to_value(event).ok()?,
        source,
    })
}

fn ack_from<T, S>(out: &Output<T, S>) -> Ack {
    Ack {
        accepted_by: out.success.keys().map(to_core_url).collect(),
        rejected_by: out.failed.iter().map(|(u, e)| (to_core_url(u), e.clone())).collect(),
    }
}

fn map_state(s: nostr_sdk::relay::RelayStatus) -> RelayState {
    use nostr_sdk::relay::RelayStatus as S;
    match s {
        S::Connected => RelayState::Connected,
        S::Pending | S::Connecting => RelayState::Connecting,
        S::Banned | S::Sleeping => RelayState::Paused,
        _ => RelayState::Disconnected,
    }
}

#[async_trait]
impl Transport for RelayPool {
    async fn send(&self, out: Outbound) -> Result<Ack> {
        // Silent mode blocks anything that would reach a relay. Subscriptions
        // only record intent (nostr-sdk applies them on connect), so they pass.
        if !matches!(out, Outbound::Subscribe { .. } | Outbound::Unsubscribe { .. }) {
            self.guard_send()?;
        }
        match out {
            Outbound::PublishOwn { event } => self.publish(&Scope::Own, &event).await,
            Outbound::PublishScoped { scope, event } => self.publish(&scope, &event).await,
            Outbound::PublishToInbox { event, hint_relays, .. } => {
                let ev = Self::parse_event(&event.json)?;
                self.publish_to_inbox(&ev, &hint_relays).await
            }
            Outbound::Subscribe { id, filter, scope } => {
                let f = Self::parse_filter(&filter)?;
                let id = SubscriptionId::new(id.0);
                // A subscription is sent again to change its filter (a group
                // joined, a contact added). nostr-sdk keeps the first filter
                // of an ID and refuses the next one, reporting it only per
                // relay: without closing the old one first, nothing changes
                // until the app restarts.
                let _ = self.client.unsubscribe(&id).await;
                // Every relay of the scope, connected or not, as a REQ to
                // every relay of the pool went before servers.
                let targets: Vec<(nostr_sdk::prelude::RelayUrl, Vec<Filter>)> =
                    self.members(&scope).await.into_iter().map(|m| (m.address, vec![f.clone()])).collect();
                if targets.is_empty() {
                    return Err(none_connected(&scope));
                }
                let out = self
                    .client
                    .subscribe(ReqTarget::manual(targets))
                    .with_id(id)
                    .await
                    .map_err(|e| MessengerError::Transport(e.to_string()))?;
                Ok(ack_from(&out))
            }
            Outbound::Unsubscribe { id } => {
                // Unsubscribing from a relay that already dropped the
                // subscription is not an error worth surfacing.
                let _ = self.client.unsubscribe(&SubscriptionId::new(id.0)).await;
                Ok(Ack { accepted_by: vec![], rejected_by: vec![] })
            }
            Outbound::Sync { scope, filter, local } => {
                let f = Self::parse_filter(&filter)?;
                // Who answered: the caller tells a relay with nothing from
                // a link that died under a «connected» status.
                let answered = self.reconcile(&scope, f, local).await?;
                Ok(Ack { accepted_by: answered, rejected_by: vec![] })
            }
        }
    }

    fn events(&self) -> mpsc::Receiver<RawEvent> {
        self.rx.lock().unwrap().take().expect("events() may be called once")
    }

    async fn status(&self) -> RelayStatusSnapshot {
        let relays = self.client.relays().await;
        let mut list: Vec<RelayStatus> = relays
            .iter()
            .map(|(url, relay)| RelayStatus { url: to_core_url(url), state: map_state(relay.status()) })
            .collect();
        list.sort_by(|a, b| a.url.as_str().cmp(b.url.as_str()));
        RelayStatusSnapshot { relays: list }
    }
}

impl RelayPool {
    /// To the connected write relays of `scope`, and to no other.
    async fn publish(&self, scope: &Scope, event: &messenger_core::outbound::WireEvent) -> Result<Ack> {
        let ev = Self::parse_event(&event.json)?;
        let targets = self.connected_write_targets(scope).await?;
        // Not into the client's store: an event found there is not told
        // again, so our own copy coming back on our subscription would never
        // reach ingress and be fetched again by every new session.
        let res = self
            .client
            .send_event(&ev)
            .to(targets)
            .save_into_database(false)
            .await
            .map_err(|e| MessengerError::Transport(e.to_string()))?;
        Ok(ack_from(&res))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_core::outbound::{Filter as CoreFilter, WireEvent};
    use messenger_core::SubId;
    use nostr_sdk::local_relay::LocalRelay;
    use std::time::Duration;

    /// How long a test waits for what the pool and a local relay are sure
    /// to do: far beyond what it takes on a busy runner, so reaching it
    /// means the thing never came, and nothing when it comes.
    const WAIT: Duration = Duration::from_secs(30);

    async fn local_relay() -> (LocalRelay, RelayUrl) {
        let relay = messenger_testkit::local_relay().await;
        let url = relay.url().await;
        (relay, RelayUrl::parse(url.as_str_without_trailing_slash()).unwrap())
    }

    fn signed_note(keys: &Keys, text: &str) -> WireEvent {
        let ev = EventBuilder::new(Kind::from(1u16), text).finalize(keys).unwrap();
        WireEvent { id: EventId::parse(&ev.id.to_hex()).unwrap(), json: serde_json::to_value(&ev).unwrap() }
    }

    #[tokio::test]
    async fn publish_subscribe_roundtrip_through_local_relay() {
        let (_relay, url) = local_relay().await;

        let alice = Keys::generate();
        let sender = RelayPool::new(Some(alice.clone()));
        sender
            .set_relays(vec![RelayConfig { url: url.clone(), read: true, write: true, api_key: None, server_id: None }])
            .await
            .unwrap();

        let receiver = RelayPool::new(None);
        let mut inbox = receiver.events();
        receiver
            .set_relays(vec![RelayConfig { url: url.clone(), read: true, write: true, api_key: None, server_id: None }])
            .await
            .unwrap();

        // Wait for both to connect.
        for _ in 0..50 {
            let a = sender.status().await.relays.iter().all(|r| r.state == RelayState::Connected);
            let b = receiver.status().await.relays.iter().all(|r| r.state == RelayState::Connected);
            if a && b {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(sender.status().await.relays[0].state == RelayState::Connected);

        let filter = CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()] }));
        receiver
            .send(Outbound::Subscribe { id: SubId("t".into()), filter, scope: Scope::Own })
            .await
            .unwrap();

        let ack = sender.send(Outbound::PublishOwn { event: signed_note(&alice, "hello") }).await.unwrap();
        assert!(ack.is_delivered(), "relay must accept the note: {ack:?}");

        let got = tokio::time::timeout(WAIT, inbox.recv()).await.expect("event arrives").unwrap();
        assert_eq!(got.kind, 1);
        assert_eq!(got.pubkey.as_hex(), alice.public_key().to_hex());
        assert!(matches!(got.source, EventSource::Relay { .. }));

        sender.shutdown().await;
        receiver.shutdown().await;
    }

    /// What we publish comes back on our own subscription: the copy for my
    /// devices must reach ingress, or every new session fetches it again.
    #[tokio::test]
    async fn our_own_event_comes_back_on_our_subscription() {
        let (_relay, url) = local_relay().await;
        let alice = Keys::generate();
        let pool = RelayPool::new(Some(alice.clone()));
        let mut inbox = pool.events();
        pool.set_relays(vec![RelayConfig { url, read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        for _ in 0..50 {
            if pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let filter = CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()] }));
        pool.send(Outbound::Subscribe { id: SubId("own".into()), filter, scope: Scope::Own }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;

        let note = signed_note(&alice, "to myself");
        assert!(pool.send(Outbound::PublishOwn { event: note.clone() }).await.unwrap().is_delivered());
        let got = tokio::time::timeout(WAIT, inbox.recv()).await.expect("our copy comes back").unwrap();
        assert_eq!(got.id, note.id);
        pool.shutdown().await;
    }

    /// A group joined while the app runs is added to the subscription that
    /// already exists: the same ID with a new filter must replace the old one.
    #[tokio::test]
    async fn subscribing_again_under_the_same_id_replaces_the_filter() {
        let (_relay, url) = local_relay().await;
        let config = || vec![RelayConfig { url: url.clone(), read: true, write: true, api_key: None, server_id: None }];

        let alice = Keys::generate();
        let bob = Keys::generate();
        let alice_out = RelayPool::new(Some(alice.clone()));
        let bob_out = RelayPool::new(Some(bob.clone()));
        let receiver = RelayPool::new(None);
        let mut inbox = receiver.events();
        for pool in [&alice_out, &bob_out, &receiver] {
            pool.set_relays(config()).await.unwrap();
        }
        for _ in 0..50 {
            let mut all = true;
            for pool in [&alice_out, &bob_out, &receiver] {
                all &= pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected);
            }
            if all {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let by = |keys: &Keys| CoreFilter(serde_json::json!({ "kinds": [1], "authors": [keys.public_key().to_hex()] }));
        let id = || SubId("same".into());
        receiver.send(Outbound::Subscribe { id: id(), filter: by(&alice), scope: Scope::Own }).await.unwrap();
        receiver.send(Outbound::Subscribe { id: id(), filter: by(&bob), scope: Scope::Own }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;

        let ack = bob_out.send(Outbound::PublishOwn { event: signed_note(&bob, "from bob") }).await.unwrap();
        assert!(ack.is_delivered(), "{ack:?}");
        let got = tokio::time::timeout(WAIT, inbox.recv())
            .await
            .expect("the second filter is the one the relay has")
            .unwrap();
        assert_eq!(got.pubkey.as_hex(), bob.public_key().to_hex());

        for pool in [alice_out, bob_out, receiver] {
            pool.shutdown().await;
        }
    }

    #[tokio::test]
    async fn silent_mode_refuses_sends_and_disconnects() {
        let (_relay, url) = local_relay().await;
        let keys = Keys::generate();
        let pool = RelayPool::new(Some(keys.clone()));
        pool.set_relays(vec![RelayConfig { url, read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        pool.set_silent(true).await;
        let err = pool.send(Outbound::PublishOwn { event: signed_note(&keys, "x") }).await.unwrap_err();
        assert!(matches!(err, MessengerError::Transport(m) if m.contains("silent")));
        // The disconnect is the pool's own doing: waited for, not given a
        // fixed while to happen in.
        let until = std::time::Instant::now() + WAIT;
        while pool.status().await.relays.iter().any(|r| r.state == RelayState::Connected) {
            assert!(std::time::Instant::now() < until, "still connected: {:?}", pool.status().await);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        pool.shutdown().await;
    }

    fn home(url: &RelayUrl) -> RelayConfig {
        RelayConfig { url: url.clone(), read: true, write: true, api_key: None, server_id: None }
    }

    fn of_server(url: &RelayUrl, id: &str) -> RelayConfig {
        RelayConfig { server_id: Some(id.into()), ..home(url) }
    }

    fn server(id: &str) -> Scope {
        Scope::Server { id: id.into() }
    }

    /// A pool on `relays`, connected to all of them.
    async fn connected_pool(keys: Option<Keys>, relays: Vec<RelayConfig>) -> RelayPool {
        let pool = RelayPool::new(keys);
        pool.set_relays(relays).await.unwrap();
        assert!(wait_connected(&pool, WAIT.as_secs()).await);
        pool
    }

    /// What one relay holds of `author`'s notes, read by a pool of its own.
    async fn notes_on(url: &RelayUrl, author: &Keys) -> Vec<String> {
        let reader = connected_pool(None, vec![home(url)]).await;
        let filter = CoreFilter(serde_json::json!({ "kinds": [1], "authors": [author.public_key().to_hex()] }));
        let found = reader.fetch(&filter, &Scope::Own, Duration::from_secs(3)).await.unwrap();
        reader.shutdown().await;
        let mut texts: Vec<String> = found.iter().filter_map(|j| j["content"].as_str().map(String::from)).collect();
        texts.sort();
        texts
    }

    /// What `stream` brings before the note whose content is `marker`, as
    /// (content, source). A relay sends on one connection in order, and
    /// the pool hands on what each connection brings in that order, so a
    /// marker sent after something fences everything that connection
    /// carried before it: a check that nothing came is a wait for the
    /// marker, not for a quiet while.
    async fn until_marker(stream: &mut mpsc::Receiver<RawEvent>, marker: &str) -> Vec<(String, EventSource)> {
        let mut before = Vec::new();
        loop {
            let got = tokio::time::timeout(WAIT, stream.recv()).await.unwrap_or_else(|_| panic!("the marker {marker}: {before:?}")).unwrap();
            let text = got.json["content"].as_str().unwrap_or_default().to_string();
            if text == marker {
                return before;
            }
            before.push((text, got.source));
        }
    }

    /// The home set and a private server in one pool: what is scoped to the
    /// server lands on its relay only, what goes to the home set never
    /// reaches it, and a server the pool has no relay of refuses.
    #[tokio::test]
    async fn a_publish_reaches_the_relays_of_its_scope_and_no_other() {
        let (_a, home_url) = local_relay().await;
        let (_b, private_url) = local_relay().await;
        let alice = Keys::generate();
        let pool = connected_pool(Some(alice.clone()), vec![home(&home_url), of_server(&private_url, "b")]).await;

        let ack = pool.send(Outbound::PublishScoped { scope: server("b"), event: signed_note(&alice, "to b") }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![private_url.clone()], "{ack:?}");
        let ack = pool.send(Outbound::PublishOwn { event: signed_note(&alice, "home own") }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![home_url.clone()], "{ack:?}");
        let ack = pool.send(Outbound::PublishScoped { scope: Scope::Own, event: signed_note(&alice, "home scoped") }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![home_url.clone()], "{ack:?}");
        // A group the runtime did not resolve goes where it went before servers.
        let group = Scope::Group { id: "g".repeat(64) };
        let ack = pool.send(Outbound::PublishScoped { scope: group, event: signed_note(&alice, "home group") }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![home_url.clone()], "{ack:?}");
        let err = pool.send(Outbound::PublishScoped { scope: server("c"), event: signed_note(&alice, "to c") }).await.unwrap_err();
        assert!(matches!(err, MessengerError::Transport(_)), "{err:?}");

        assert_eq!(notes_on(&private_url, &alice).await, vec!["to b".to_string()]);
        assert_eq!(notes_on(&home_url, &alice).await, vec!["home group", "home own", "home scoped"]);
        assert_eq!(pool.connected_in(&Scope::Own).await, 1);
        assert_eq!(pool.connected_in(&server("b")).await, 1);
        assert_eq!(pool.connected_in(&server("c")).await, 0);
        pool.shutdown().await;
    }

    /// A subscription scoped to a server hears that server's relay alone,
    /// one of the home set the home relays alone; a fetch and a sync the same.
    #[tokio::test]
    async fn a_subscription_hears_the_relays_of_its_scope_only() {
        let (_a, home_url) = local_relay().await;
        let (_b, private_url) = local_relay().await;
        let alice = Keys::generate();
        let to_home = connected_pool(Some(alice.clone()), vec![home(&home_url)]).await;
        let to_private = connected_pool(Some(alice.clone()), vec![home(&private_url)]).await;
        let receiver = RelayPool::new(None);
        let mut inbox = receiver.events();
        receiver.set_relays(vec![home(&home_url), of_server(&private_url, "b")]).await.unwrap();
        assert!(wait_connected(&receiver, WAIT.as_secs()).await);

        // The REQ goes to b's relay alone. The filter has no `since`, so
        // the note is heard whether the relay has the subscription before
        // it comes, live, or after, as stored: no wait for the REQ.
        let by_alice = || CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()] }));
        let ack = receiver.send(Outbound::Subscribe { id: SubId("only-b".into()), filter: by_alice(), scope: server("b") }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![private_url.clone()], "{ack:?}");
        assert!(to_home.send(Outbound::PublishOwn { event: signed_note(&alice, "on home") }).await.unwrap().is_delivered());
        assert!(to_private.send(Outbound::PublishOwn { event: signed_note(&alice, "on b") }).await.unwrap().is_delivered());
        let got = tokio::time::timeout(WAIT, inbox.recv()).await.expect("b's note arrives").unwrap();
        assert_eq!(got.json["content"], "on b");
        assert_eq!(got.source, EventSource::Relay { url: private_url.clone() });

        // The home scope under its own id: the home relay's note, once, and
        // nothing of b. Had the REQ of b gone to the home relay as well, its
        // copy of the home note would have come on the same connection
        // before anything of the home scope: everything up to a marker sent
        // after it, on that connection, is what the home relay ever sent.
        receiver.send(Outbound::Unsubscribe { id: SubId("only-b".into()) }).await.unwrap();
        let ack = receiver.send(Outbound::Subscribe { id: SubId("home".into()), filter: by_alice(), scope: Scope::Own }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![home_url.clone()], "the home scope asks the home relay alone: {ack:?}");
        let got = tokio::time::timeout(WAIT, inbox.recv()).await.expect("the home note arrives").unwrap();
        assert_eq!(got.json["content"], "on home");
        assert_eq!(got.source, EventSource::Relay { url: home_url.clone() });
        assert!(to_home.send(Outbound::PublishOwn { event: signed_note(&alice, "marker") }).await.unwrap().is_delivered());
        assert_eq!(until_marker(&mut inbox, "marker").await, Vec::<(String, EventSource)>::new(), "nothing of the home relay, nor of b");

        let fetched = receiver.fetch(&by_alice(), &server("b"), Duration::from_secs(3)).await.unwrap();
        assert_eq!(fetched.iter().map(|j| j["content"].as_str().unwrap()).collect::<Vec<_>>(), vec!["on b"]);
        assert!(receiver.fetch(&by_alice(), &server("c"), Duration::from_secs(1)).await.is_err());

        // A sync, by a pool that has seen nothing yet.
        let fresh = RelayPool::new(None);
        let mut synced = fresh.events();
        fresh.set_relays(vec![home(&home_url), of_server(&private_url, "b")]).await.unwrap();
        assert!(wait_connected(&fresh, WAIT.as_secs()).await);
        let ack = fresh.send(Outbound::Sync { scope: server("b"), filter: by_alice(), local: vec![] }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![private_url.clone()], "b's relay alone was asked: {ack:?}");
        // What the reconciliation found is on the stream, as found by the
        // sync, before the call returns (the copies as the relay sent them
        // may follow later): all of it b's.
        let mut seen = Vec::new();
        while let Ok(got) = synced.try_recv() {
            seen.push((got.json["content"].as_str().unwrap_or_default().to_string(), got.source));
        }
        assert!(!seen.is_empty(), "the sync brings b's note");
        let from_b = |s: &EventSource| matches!(s, EventSource::Relay { url } | EventSource::Sync { url } if *url == private_url);
        assert!(seen.iter().all(|(text, s)| text == "on b" && from_b(s)), "nothing of the home relay: {seen:?}");

        for pool in [to_home, to_private, receiver, fresh] {
            pool.shutdown().await;
        }
    }

    /// A channel's scope is the relays its routes name, of whichever
    /// server, and what its subscriptions and its catch-up bring goes to
    /// the routes' stream, not to the ingress's; without routes it is the
    /// home set again. The routes are the process's: no other test names
    /// a channel.
    #[tokio::test]
    async fn a_channel_reaches_the_relays_of_its_routes_and_is_heard_on_their_stream() {
        let (_a, home_url) = local_relay().await;
        // The channel's relay takes the backlog below from one connection
        // in a second or two, past the sixty notes a minute a local relay
        // lets one connection write by default: the rest were refused once
        // the test no longer paused between its parts.
        let channel_relay = messenger_testkit::local_relay_with(|| {
            LocalRelay::builder().rate_limit(nostr_sdk::local_relay::RateLimit { max_reqs: 500, notes_per_minute: 10_000 })
        })
        .await;
        let channel_url = RelayUrl::parse(channel_relay.url().await.as_str_without_trailing_slash()).unwrap();
        let alice = Keys::generate();
        let pool = connected_pool(Some(alice.clone()), vec![home(&home_url), of_server(&channel_url, "b")]).await;
        let mut ingress = pool.events();
        let (tx, mut channels) = mpsc::unbounded_channel();
        let cid = "c".repeat(64);
        let (of_cid, url) = (cid.clone(), channel_url.clone());
        let relays = move |id: &str| if id == of_cid { vec![url.clone()] } else { Vec::new() };
        route_channels(Some(ChannelRoutes { relays: Arc::new(relays), events: tx }));
        let channel = Scope::Channel { id: cid.clone() };

        let ack = pool.send(Outbound::PublishScoped { scope: channel.clone(), event: signed_note(&alice, "in the channel") }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![channel_url.clone()], "{ack:?}");
        let unknown = Scope::Channel { id: "d".repeat(64) };
        let err = pool.send(Outbound::PublishScoped { scope: unknown, event: signed_note(&alice, "nowhere") }).await.unwrap_err();
        assert!(matches!(err, MessengerError::Transport(_)), "{err:?}");

        let by_alice = || CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()] }));
        let sub = SubId(format!("{CHANNEL_SUB_PREFIX}{cid}:feed"));
        pool.send(Outbound::Subscribe { id: sub, filter: by_alice(), scope: channel.clone() }).await.unwrap();
        let got = tokio::time::timeout(WAIT, channels.recv()).await.expect("the channel hears it").unwrap();
        assert_eq!(got.json["content"], "in the channel");
        assert_eq!(got.source, EventSource::Relay { url: channel_url.clone() });
        // Nothing of the channel reaches the ingress: a subscription of the
        // messenger's own on the same relay brings a marker, and what that
        // connection carried before it (the channel's note among it) is
        // all the ingress got.
        let bob = Keys::generate();
        pool.send(Outbound::PublishScoped { scope: server("b"), event: signed_note(&bob, "marker") }).await.unwrap();
        let by_bob = CoreFilter(serde_json::json!({ "kinds": [1], "authors": [bob.public_key().to_hex()] }));
        pool.send(Outbound::Subscribe { id: SubId("fence".into()), filter: by_bob, scope: server("b") }).await.unwrap();
        assert_eq!(until_marker(&mut ingress, "marker").await, Vec::<(String, EventSource)>::new(), "nothing of the channel reaches the ingress");
        pool.send(Outbound::Unsubscribe { id: SubId("fence".into()) }).await.unwrap();

        // A catch-up, by a pool that has seen nothing yet: the routes are
        // the process's, and every pool follows them.
        let fresh = connected_pool(None, vec![home(&home_url), of_server(&channel_url, "b")]).await;
        fresh.send(Outbound::Sync { scope: channel.clone(), filter: by_alice(), local: vec![] }).await.unwrap();
        fresh.shutdown().await;
        // The catch-up hands what it fetched to the stream before the call
        // returns: it is there to be read now, without a wait.
        let mut synced = false;
        while let Ok(got) = channels.try_recv() {
            assert_eq!(got.json["content"], "in the channel");
            synced |= got.source == (EventSource::Sync { url: channel_url.clone() });
        }
        assert!(synced, "the catch-up of the channel comes to its stream");

        // A backlog nobody reads yet: the live subscription and a catch-up
        // hand it over without waiting for the module (ревью модуля п. 1).
        const BACKLOG: usize = 120;
        for i in 0..BACKLOG {
            let ack = pool.send(Outbound::PublishScoped { scope: channel.clone(), event: signed_note(&alice, &format!("backlog {i}")) }).await.unwrap();
            assert_eq!(ack.accepted_by, vec![channel_url.clone()], "backlog {i}: {ack:?}");
        }
        let fresh = connected_pool(None, vec![home(&home_url), of_server(&channel_url, "b")]).await;
        let caught = tokio::time::timeout(WAIT, fresh.send(Outbound::Sync { scope: channel.clone(), filter: by_alice(), local: vec![] })).await;
        assert!(matches!(caught, Ok(Ok(_))), "the catch-up does not wait for the module: {caught:?}");
        fresh.shutdown().await;
        // The live copies and those of the catch-up together are more than
        // the backlog: read until they are, for as long as it takes.
        let mut held = 0;
        let until = std::time::Instant::now() + WAIT;
        while held <= BACKLOG {
            let left = until.saturating_duration_since(std::time::Instant::now());
            match tokio::time::timeout(left, channels.recv()).await {
                Ok(Some(_)) => held += 1,
                _ => break,
            }
        }
        assert!(held > BACKLOG, "the live copies and the catch-up are all held: {held}");

        route_channels(None);
        let ack = pool.send(Outbound::PublishScoped { scope: channel, event: signed_note(&alice, "home again") }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![home_url.clone()], "{ack:?}");
        pool.shutdown().await;
    }

    /// Each relay's copy of an event reaches the stream, and a copy sent
    /// again (a second subscription) too: `nostr-sdk` tells an event once
    /// per client, and the ingress, which dedups, must still see the copy
    /// of the right relay after one by a wrong one, and a history it forgot.
    #[tokio::test]
    async fn every_copy_of_every_relay_reaches_the_stream() {
        let (_a, url_a) = local_relay().await;
        let (_b, url_b) = local_relay().await;
        let alice = Keys::generate();
        let writer = connected_pool(Some(alice.clone()), vec![home(&url_a), home(&url_b)]).await;
        let note = signed_note(&alice, "on both");
        let ack = writer.send(Outbound::PublishOwn { event: note.clone() }).await.unwrap();
        assert_eq!(ack.accepted_by.len(), 2, "{ack:?}");

        let receiver = RelayPool::new(None);
        let mut inbox = receiver.events();
        receiver.set_relays(vec![home(&url_a), of_server(&url_b, "b")]).await.unwrap();
        assert!(wait_connected(&receiver, WAIT.as_secs()).await);
        let by_alice = || CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()] }));
        // The copy a subscription brings, waited for as long as it takes,
        // and then any other within a while: a second copy would come on
        // its heels.
        async fn copies(inbox: &mut mpsc::Receiver<RawEvent>) -> Vec<(String, EventSource)> {
            let first = tokio::time::timeout(WAIT, inbox.recv()).await.expect("a copy").unwrap();
            let mut got = vec![(first.id.as_hex().to_string(), first.source)];
            while let Ok(Some(raw)) = tokio::time::timeout(Duration::from_millis(1500), inbox.recv()).await {
                got.push((raw.id.as_hex().to_string(), raw.source));
            }
            got
        }
        receiver.send(Outbound::Subscribe { id: SubId("a".into()), filter: by_alice(), scope: Scope::Own }).await.unwrap();
        let first = copies(&mut inbox).await;
        assert_eq!(first, vec![(note.id.as_hex().to_string(), EventSource::Relay { url: url_a.clone() })]);
        // The same event by the second relay: told again, by that relay.
        receiver.send(Outbound::Subscribe { id: SubId("b".into()), filter: by_alice(), scope: server("b") }).await.unwrap();
        let second = copies(&mut inbox).await;
        assert_eq!(second, vec![(note.id.as_hex().to_string(), EventSource::Relay { url: url_b.clone() })]);
        // And asked again of the first one, again.
        receiver.send(Outbound::Unsubscribe { id: SubId("a".into()) }).await.unwrap();
        receiver.send(Outbound::Subscribe { id: SubId("a2".into()), filter: by_alice(), scope: Scope::Own }).await.unwrap();
        let third = copies(&mut inbox).await;
        assert_eq!(third, vec![(note.id.as_hex().to_string(), EventSource::Relay { url: url_a.clone() })]);
        for pool in [writer, receiver] {
            pool.shutdown().await;
        }
    }

    /// A page of the past: the newest `limit` at or before `until` of the
    /// relays of the scope alone, told per relay with its oldest time, and
    /// put on the stream as history of that relay.
    #[tokio::test]
    async fn a_page_of_the_past_comes_from_the_relays_of_its_scope() {
        let (_a, home_url) = local_relay().await;
        let (_b, private_url) = local_relay().await;
        let alice = Keys::generate();
        let note_at = |text: &str, at: u64| {
            let ev = EventBuilder::new(Kind::from(1u16), text).custom_created_at(nostr::types::Timestamp::from_secs(at)).finalize(&alice).unwrap();
            WireEvent { id: EventId::parse(&ev.id.to_hex()).unwrap(), json: serde_json::to_value(&ev).unwrap() }
        };
        let to_home = connected_pool(Some(alice.clone()), vec![home(&home_url)]).await;
        let to_private = connected_pool(Some(alice.clone()), vec![home(&private_url)]).await;
        to_home.send(Outbound::PublishOwn { event: note_at("home", 1_500) }).await.unwrap();
        let mut on_b = Vec::new();
        for at in [1_000u64, 1_100, 1_200, 1_300] {
            let note = note_at(&format!("b {at}"), at);
            on_b.push((at, note.id.as_hex().to_string()));
            to_private.send(Outbound::PublishOwn { event: note }).await.unwrap();
        }

        let receiver = RelayPool::new(None);
        let mut inbox = receiver.events();
        receiver.set_relays(vec![home(&home_url), of_server(&private_url, "b")]).await.unwrap();
        assert!(wait_connected(&receiver, WAIT.as_secs()).await);
        let window = |until: i64| {
            CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()], "until": until, "limit": 2 }))
        };
        let pages = receiver.fetch_page(&window(1_250), &server("b"), Duration::from_secs(3)).await.unwrap();
        assert_eq!(pages.len(), 1, "{pages:?}");
        assert_eq!(pages[0].relay, private_url);
        assert_eq!(pages[0].oldest, Some(1_100), "the newest two at or before 1250");
        let mut ids = pages[0].ids.clone();
        ids.sort();
        let mut want = vec![on_b[1].1.clone(), on_b[2].1.clone()];
        want.sort();
        assert_eq!(ids, want);
        // The page is on the stream before the call returns: read now,
        // without a wait.
        let mut synced = Vec::new();
        while let Ok(raw) = inbox.try_recv() {
            if raw.source == (EventSource::Sync { url: private_url.clone() }) {
                synced.push(raw.id.as_hex().to_string());
            }
        }
        synced.sort();
        assert_eq!(synced, want, "on the stream as history of b");

        let below = receiver.fetch_page(&window(999), &server("b"), Duration::from_secs(3)).await.unwrap();
        assert_eq!((below[0].ids.len(), below[0].oldest), (0, None), "nothing older: an empty page, not an error");
        assert!(receiver.fetch_page(&window(2_000), &server("c"), Duration::from_secs(1)).await.is_err());
        for pool in [to_home, to_private, receiver] {
            pool.shutdown().await;
        }
    }

    #[tokio::test]
    async fn set_relays_replaces_the_set() {
        let (_r1, u1) = local_relay().await;
        let (_r2, u2) = local_relay().await;
        let pool = RelayPool::new(None);
        pool.set_relays(vec![RelayConfig { url: u1.clone(), read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        assert_eq!(pool.status().await.relays.len(), 1);
        pool.set_relays(vec![RelayConfig { url: u2.clone(), read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        let st = pool.status().await;
        assert_eq!(st.relays.len(), 1);
        assert_eq!(st.relays[0].url, u2);
        pool.shutdown().await;
    }

    /// Real-network check against the project test relay. Run by hand:
    /// `source dev-server.env && cargo test -p messenger-transport -- --ignored e2e`
    #[tokio::test]
    #[ignore]
    async fn e2e_connects_to_gated_project_relay() {
        let url = std::env::var("MESSENGER_DEV_RELAY_URL").expect("MESSENGER_DEV_RELAY_URL");
        let key = std::env::var("MESSENGER_DEV_RELAY_API_KEY").expect("MESSENGER_DEV_RELAY_API_KEY");
        let keys = Keys::generate();
        let pool = RelayPool::new(Some(keys.clone()));
        pool.set_relays(vec![RelayConfig {
            url: RelayUrl::parse(&url).unwrap(),
            read: true,
            write: true,
            api_key: Some(key),
            server_id: None,
        }])
        .await
        .unwrap();
        let mut connected = false;
        for _ in 0..100 {
            if pool.status().await.relays.iter().any(|r| r.state == RelayState::Connected) {
                connected = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(connected, "relay never reached Connected: {:?}", pool.status().await);
        let ack = pool.send(Outbound::PublishOwn { event: signed_note(&keys, "veydan e2e ping") }).await.unwrap();
        assert!(ack.is_delivered(), "relay rejected the note: {ack:?}");
        pool.shutdown().await;
    }

    /// A way to the relay that can be made to swallow everything, both
    /// ways, with the sockets left open: what a phone finds after a sleep.
    /// It counts the connections it was given, each one made anew.
    async fn black_hole(to: &RelayUrl) -> (RelayUrl, Arc<AtomicBool>, Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let target = to.as_str().trim_start_matches("ws://").to_string();
        let swallow = Arc::new(AtomicBool::new(false));
        let on = swallow.clone();
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let made = accepted.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                made.fetch_add(1, Ordering::SeqCst);
                let Ok(server) = tokio::net::TcpStream::connect(&target).await else { continue };
                let (cr, cw) = client.into_split();
                let (sr, sw) = server.into_split();
                for (mut from, mut to) in [(cr, sw), (sr, cw)] {
                    let on = on.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 16 * 1024];
                        while let Ok(n) = from.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            if !on.load(Ordering::SeqCst) && to.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            }
        });
        (RelayUrl::parse(&format!("ws://127.0.0.1:{port}")).unwrap(), swallow, accepted)
    }

    /// A relay that takes the REQ and then does as `answer` says: `eose`
    /// says it has nothing, `flood` sends 5 notes and EOSE, `drop` closes
    /// the link without a word, `mute` keeps it open and says nothing. Negentropy it refuses, so a catch-up
    /// falls back to the REQ.
    async fn scripted_relay(answer: &'static str) -> RelayUrl {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as WsMessage;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else { return };
                    while let Some(Ok(frame)) = ws.next().await {
                        let WsMessage::Text(text) = frame else { continue };
                        let msg: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
                        let (verb, sub) = (msg[0].as_str().unwrap_or(""), msg[1].clone());
                        let replies = match (verb, answer) {
                            ("NEG-OPEN", _) => vec![serde_json::json!(["NEG-ERR", sub, "error: no negentropy"])],
                            ("REQ", "eose") => vec![serde_json::json!(["EOSE", sub])],
                            ("REQ", "flood") => {
                                let keys = Keys::generate();
                                let notes = (0..5).map(|i| serde_json::json!(["EVENT", sub, signed_note(&keys, &i.to_string()).json]));
                                notes.chain([serde_json::json!(["EOSE", sub])]).collect()
                            }
                            ("REQ", "drop") => return,
                            _ => continue,
                        };
                        for reply in replies {
                            if ws.send(WsMessage::Text(reply.to_string().into())).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        RelayUrl::parse(&format!("ws://127.0.0.1:{port}")).unwrap()
    }

    /// An empty answer is the relay's only when it said so: a REQ the link
    /// dropped under, or one that ran out of time, ends as quietly in
    /// nostr-sdk as one at EOSE, and neither is a relay that answered
    /// (ROO-1170: two such windows ended a group's past for good).
    #[tokio::test]
    async fn an_empty_answer_counts_only_at_eose() {
        let filter = CoreFilter(serde_json::json!({ "kinds": [1], "until": 1_000_000 }));
        for (answer, answered) in [("eose", true), ("drop", false), ("mute", false)] {
            let url = scripted_relay(answer).await;
            let pool = RelayPool::new(None);
            pool.set_relays(vec![RelayConfig { url: url.clone(), read: true, write: true, api_key: None, server_id: None }])
                .await
                .unwrap();
            assert!(wait_connected(&pool, WAIT.as_secs()).await, "{answer}: never connected {:?}", pool.status().await);
            let page = pool.fetch_page(&filter, &Scope::Own, Duration::from_secs(2)).await;
            assert_eq!(page.is_ok(), answered, "{answer}: fetch_page {page:?}");
            if answer != "mute" {
                assert!(wait_connected(&pool, RETRY_INTERVAL.as_secs() + 3).await, "{answer}: never connected again");
                let ack = pool.send(Outbound::Sync { scope: Scope::Own, filter: filter.clone(), local: vec![] }).await.unwrap();
                assert_eq!(ack.accepted_by.is_empty(), !answered, "{answer}: catch-up {ack:?}");
            }
            pool.shutdown().await;
        }
    }

    /// A relay that sends more events than an ask holds is asked no further
    /// and is no answer, as `fetch_events` had it; up to the limit it is.
    #[tokio::test]
    async fn an_answer_past_the_limit_is_no_answer() {
        let url = scripted_relay("flood").await;
        let relay = Relay::new(nostr::types::url::RelayUrl::parse(url.as_str()).unwrap());
        relay.connect();
        relay.wait_for_connection(WAIT).await;
        let filter = Filter::new().kind(Kind::TextNote);
        let held = ask_at_most(&relay, filter.clone(), Duration::from_secs(2), 5).await;
        assert_eq!(held.map(|evs| evs.len()), Some(5), "at the limit");
        assert!(ask_at_most(&relay, filter, Duration::from_secs(2), 4).await.is_none(), "past it");
        relay.disconnect();
    }

    async fn wait_connected(pool: &RelayPool, secs: u64) -> bool {
        for _ in 0..secs * 10 {
            if pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    /// After a sleep a socket may look open and carry nothing: `revive`
    /// leaves a live one alone, closes a silent one, and the relay is
    /// connected again in seconds, not after minutes of pings.
    #[tokio::test]
    async fn a_silent_connection_is_found_and_made_anew() {
        let (_relay, relay_url) = local_relay().await;
        let (url, swallow, _) = black_hole(&relay_url).await;
        let pool = RelayPool::new(None);
        pool.set_relays(vec![RelayConfig { url, read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        assert!(wait_connected(&pool, WAIT.as_secs()).await);

        assert_eq!(pool.revive(Duration::from_secs(2)).await, 0, "a live connection is left alone");
        assert_eq!(pool.status().await.relays[0].state, RelayState::Connected);

        swallow.store(true, Ordering::SeqCst);
        assert_eq!(pool.revive(Duration::from_secs(1)).await, 1, "a silent one is closed");
        swallow.store(false, Ordering::SeqCst);
        assert!(wait_connected(&pool, RETRY_INTERVAL.as_secs() + 3).await, "and connected again at once");
        assert_eq!(pool.sockets.count(), 1);
        pool.shutdown().await;
    }

    /// `reopen` makes every connection anew: what a change of the way to the
    /// servers needs, without the race of `disconnect` and `connect`.
    #[tokio::test]
    async fn reopen_connects_again() {
        // Through a way that counts the connections: a reopen is seen as
        // the next connection made, so the wait for «connected» that
        // follows cannot be met by the old one before its close was seen.
        let (_relay, relay_url) = local_relay().await;
        let (url, _, accepted) = black_hole(&relay_url).await;
        let pool = RelayPool::new(None);
        pool.set_relays(vec![RelayConfig { url, read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        assert!(wait_connected(&pool, WAIT.as_secs()).await);
        for round in 1..=3 {
            let before = accepted.load(Ordering::SeqCst);
            pool.reopen();
            let until = std::time::Instant::now() + WAIT;
            while accepted.load(Ordering::SeqCst) <= before {
                assert!(std::time::Instant::now() < until, "round {round}: no connection made anew");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(wait_connected(&pool, RETRY_INTERVAL.as_secs() + 3).await);
        }
        pool.shutdown().await;
    }

    #[test]
    fn connect_url_carries_key_and_core_url_strips_it() {
        let url = RelayUrl::parse("wss://gated.example").unwrap();
        let plain = RelayConfig { url: url.clone(), read: true, write: true, api_key: None, server_id: None };
        assert_eq!(plain.connect_url(), "wss://gated.example");
        let gated = RelayConfig { url, read: true, write: true, api_key: Some("abc123".into()), server_id: None };
        assert_eq!(gated.connect_url(), "wss://gated.example/?key=abc123");
        let parsed = nostr::types::url::RelayUrl::parse(&gated.connect_url()).unwrap();
        assert_eq!(to_core_url(&parsed).as_str(), "wss://gated.example");
    }

    #[test]
    fn tampered_wire_event_is_rejected() {
        let keys = Keys::generate();
        let mut ev = signed_note(&keys, "a");
        ev.json["content"] = serde_json::Value::String("b".into());
        assert!(RelayPool::parse_event(&ev.json).is_err());
    }

    /// A relay of a team server played by a local relay: while `member` is
    /// off it refuses my requests and my events as vguard does.
    #[derive(Debug)]
    struct Team {
        member: Arc<AtomicBool>,
    }

    const NOT_A_MEMBER: &str = "not a member of this server";

    impl nostr_sdk::local_relay::WritePolicy for Team {
        fn admit_event<'a>(
            &'a self,
            _: &'a Event,
            _: &'a std::net::SocketAddr,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::WritePolicyResult> + Send + 'a>> {
            use nostr_sdk::local_relay::WritePolicyResult;
            let member = self.member.load(Ordering::SeqCst);
            Box::pin(async move {
                if member {
                    WritePolicyResult::Accept
                } else {
                    WritePolicyResult::reject(nostr::message::MachineReadablePrefix::Restricted, NOT_A_MEMBER)
                }
            })
        }
    }

    impl nostr_sdk::local_relay::QueryPolicy for Team {
        fn admit_query<'a>(
            &'a self,
            _: &'a mut Filter,
            _: &'a std::net::SocketAddr,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
            use nostr_sdk::local_relay::QueryPolicyResult;
            let member = self.member.load(Ordering::SeqCst);
            Box::pin(async move {
                if member {
                    QueryPolicyResult::Accept
                } else {
                    QueryPolicyResult::reject(nostr::message::MachineReadablePrefix::Restricted, NOT_A_MEMBER)
                }
            })
        }
    }

    async fn next_access(rx: &mut broadcast::Receiver<RelayAccess>) -> RelayAccess {
        tokio::time::timeout(WAIT, rx.recv()).await.expect("a signal of access").unwrap()
    }

    /// A refusal of a relay of a private server is told once, with its
    /// words; an event it takes later is told too; a home relay that
    /// refuses tells nothing; and a reopen makes the server's connection
    /// anew.
    #[tokio::test]
    async fn the_refusal_of_a_relay_of_a_private_server_is_told() {
        assert!(is_denial("restricted: not a member of this server; ask its admin for an invite"));
        assert!(is_denial("auth-required: this server is for its members"));
        assert!(!is_denial("rate-limited: slow down"));
        assert!(!is_denial("blocked: spam") && !is_denial("duplicate: have it"));

        let member = Arc::new(AtomicBool::new(false));
        let team = messenger_testkit::local_relay_with(|| {
            LocalRelay::builder()
                .write_policy(Team { member: member.clone() })
                .query_policy(Team { member: member.clone() })
        })
        .await;
        let team_url = RelayUrl::parse(team.url().await.as_str_without_trailing_slash()).unwrap();
        let home_refuses = messenger_testkit::local_relay_with(|| {
            LocalRelay::builder().write_policy(Team { member: Arc::new(AtomicBool::new(false)) })
        })
        .await;
        let home_url = RelayUrl::parse(home_refuses.url().await.as_str_without_trailing_slash()).unwrap();

        let keys = Keys::generate();
        let pool = connected_pool(Some(keys.clone()), vec![home(&home_url), of_server(&team_url, "s1")]).await;
        let mut signals = pool.access_signals();

        let filter = CoreFilter(serde_json::json!({ "kinds": [1], "limit": 1 }));
        pool.send(Outbound::Subscribe { id: SubId("dm-live@s1".into()), filter, scope: server("s1") }).await.unwrap();
        let said = next_access(&mut signals).await;
        assert_eq!(said.server_id, "s1");
        assert_eq!(said.relay_url, team_url);
        assert_eq!(said.verdict, AccessVerdict::Denied(format!("restricted: {NOT_A_MEMBER}")));
        // The same refusal of an event is no news; the home relay's is none.
        // Nothing waits for the silence: the next signal is the one of the
        // event taken below, which the server's relay answers on the same
        // connection after the refusal of "x", and the home relay answered
        // before that event was sent; a signal of either would come first.
        let _ = pool.send(Outbound::PublishScoped { scope: server("s1"), event: signed_note(&keys, "x") }).await;
        let _ = pool.send(Outbound::PublishOwn { event: signed_note(&keys, "home") }).await;

        member.store(true, Ordering::SeqCst);
        let ack = pool.send(Outbound::PublishScoped { scope: server("s1"), event: signed_note(&keys, "y") }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![team_url.clone()]);
        let next = next_access(&mut signals).await;
        assert_eq!(next.verdict, AccessVerdict::Written, "nothing more told before it: {next:?}");

        assert_eq!(pool.reopen_server("s1"), 1, "the server's one connection");
        assert_eq!(pool.reopen_server("nobody"), 0);
        assert!(wait_connected(&pool, WAIT.as_secs()).await, "made anew");
        pool.shutdown().await;
    }
}
